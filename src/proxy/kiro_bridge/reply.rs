//! Kiro's reply, rewritten as an Anthropic Messages reply. Kiro answers in AWS event-stream
//! frames (binary, length-prefixed); Claude Code expects `event:`/`data:` SSE. `FrameDecoder`
//! cuts frames out of arbitrary chunk boundaries, `SseTranslator` maps each frame to the SSE
//! events it implies, and `sse_to_message` folds that SSE into one JSON message for callers
//! that did not ask to stream. Reasoning frames are dropped on purpose: Claude Code only sees
//! the answer, never a `thinking` block it did not request.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use futures::{FutureExt, Stream, StreamExt, stream};
use hyper::StatusCode;
use serde_json::{Value, json};
use tokio::time::Instant;

/// One decoded event-stream frame: the headers the translator reads, and the raw payload.
pub(crate) struct Frame {
    /// `:event-type`, or `None` on a frame without one.
    pub event_type: Option<String>,
    /// `:exception-type`, set only on an exception frame (`:message-type` = `exception`).
    pub exception_type: Option<String>,
    pub payload: Bytes,
}

#[derive(Debug)]
pub(crate) struct FrameError(pub &'static str);

/// Reassembles frames from a byte stream whose chunks do not line up with frame boundaries.
pub(crate) struct FrameDecoder {
    buf: Vec<u8>,
}

/// Prelude: total length, headers length, prelude CRC. A message CRC trails the payload.
const PRELUDE: usize = 12;
const TRAILER: usize = 4;
/// Far above any real frame; a length past it is a corrupt stream, not a big reply.
const MAX_FRAME: usize = 16 * 1024 * 1024;

impl FrameDecoder {
    pub(crate) const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Bytes of an unfinished frame are buffered.
    pub(crate) const fn pending(&self) -> bool {
        !self.buf.is_empty()
    }

    // shortcut: CRC fields are not verified (TLS covers integrity); verify if frames ever arrive over plain HTTP.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<Frame>, FrameError> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut at = 0;
        while let Some(head) = self.buf.get(at..at + PRELUDE) {
            let total = be32(&head[0..4]);
            let headers_len = be32(&head[4..8]);
            if !(PRELUDE + TRAILER..=MAX_FRAME).contains(&total)
                || headers_len > total - PRELUDE - TRAILER
            {
                return Err(FrameError("implausible frame length"));
            }
            let Some(frame) = self.buf.get(at..at + total) else {
                break;
            };
            let headers = &frame[PRELUDE..PRELUDE + headers_len];
            let payload = &frame[PRELUDE + headers_len..total - TRAILER];
            frames.push(parse_frame(headers, payload)?);
            at += total;
        }
        self.buf.drain(..at);
        Ok(frames)
    }
}

const fn be32(b: &[u8]) -> usize {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
}

fn parse_frame(mut h: &[u8], payload: &[u8]) -> Result<Frame, FrameError> {
    let (mut event_type, mut exception_type, mut message_type) = (None, None, None);
    while let Some((&name_len, rest)) = h.split_first() {
        let name_len = usize::from(name_len);
        let name = rest.get(..name_len).ok_or(FrameError("truncated header"))?;
        let rest = &rest[name_len..];
        let (&kind, rest) = rest.split_first().ok_or(FrameError("truncated header"))?;
        // Types 0/1 (bool) carry no value; the rest are fixed-width or u16-length-prefixed.
        let (value, rest) = match kind {
            0 | 1 => (&rest[..0], rest),
            2 => split(rest, 1)?,
            3 => split(rest, 2)?,
            4 => split(rest, 4)?,
            5 | 8 => split(rest, 8)?,
            9 => split(rest, 16)?,
            6 | 7 => {
                let len = usize::from(u16::from_be_bytes([
                    *rest.first().ok_or(FrameError("truncated header"))?,
                    *rest.get(1).ok_or(FrameError("truncated header"))?,
                ]));
                split(&rest[2..], len)?
            }
            _ => return Err(FrameError("unknown header type")),
        };
        h = rest;
        if kind == 7 {
            let text = String::from_utf8_lossy(value).into_owned();
            match name {
                b":event-type" => event_type = Some(text),
                b":exception-type" => exception_type = Some(text),
                b":message-type" => message_type = Some(text),
                _ => {}
            }
        }
    }
    // Only an exception frame keeps its `:exception-type`; a stray one elsewhere is noise.
    if message_type.as_deref() != Some("exception") {
        exception_type = None;
    } else if exception_type.is_none() {
        exception_type = Some(String::new());
    }
    Ok(Frame {
        event_type,
        exception_type,
        payload: Bytes::copy_from_slice(payload),
    })
}

fn split(b: &[u8], n: usize) -> Result<(&[u8], &[u8]), FrameError> {
    (b.len() >= n)
        .then(|| b.split_at(n))
        .ok_or(FrameError("truncated header"))
}

static NEXT_MESSAGE: AtomicU64 = AtomicU64::new(1);

/// A bridged reply's message id. Never `msg_...`: Claude Code continues a thread from such an id,
/// sending only the new messages, and Kiro keeps no thread. From any other id it sends the whole
/// conversation (measured on Claude Code 2.1.357, 2026-12-23).
pub(super) fn next_message_id() -> String {
    format!("kiro_{}", NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed))
}

/// Maps Kiro frames to the Anthropic SSE events they imply, one `Bytes` per complete event.
pub(crate) struct SseTranslator {
    model: String,
    max_input_tokens: u64,
    id: String,
    started: bool,
    failed: bool,
    next_index: u32,
    text_open: Option<u32>,
    tool_open: Option<(String, u32)>,
    saw_tool: bool,
    stop_reason: Option<String>,
    context_pct: f64,
    out_chars: u64,
}

pub(super) fn sse(event: &str, data: &Value) -> Bytes {
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

impl SseTranslator {
    pub(crate) fn new(model: &str, max_input_tokens: u64) -> Self {
        Self {
            model: model.to_owned(),
            max_input_tokens,
            id: next_message_id(),
            started: false,
            failed: false,
            next_index: 0,
            text_open: None,
            tool_open: None,
            saw_tool: false,
            stop_reason: None,
            context_pct: 0.0,
            out_chars: 0,
        }
    }

    pub(crate) fn on_frame(&mut self, frame: &Frame) -> Vec<Bytes> {
        let mut out = Vec::new();
        if self.failed {
            return out;
        }
        if let Some(kind) = &frame.exception_type {
            let status = match kind.as_str() {
                k if k.contains("Throttling") => StatusCode::TOO_MANY_REQUESTS,
                k if k.contains("AccessDenied") => StatusCode::FORBIDDEN,
                k if k.contains("Validation") => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            self.failed = true;
            let body = anthropic_error_body(status, &frame.payload);
            out.push(Bytes::from(format!(
                "event: error\ndata: {}\n\n",
                String::from_utf8_lossy(&body)
            )));
            return out;
        }
        self.start(&mut out);
        let body: Value = serde_json::from_slice(&frame.payload).unwrap_or(Value::Null);
        match frame.event_type.as_deref() {
            Some("assistantResponseEvent") => {
                if let Some(text) = body["content"].as_str().filter(|t| !t.is_empty()) {
                    self.close_tool(&mut out);
                    let index = *self.text_open.get_or_insert_with(|| {
                        let i = self.next_index;
                        self.next_index += 1;
                        out.push(sse(
                            "content_block_start",
                            &json!({"type":"content_block_start","index":i,"content_block":{"type":"text","text":""}}),
                        ));
                        i
                    });
                    self.out_chars += text.chars().count() as u64;
                    out.push(sse(
                        "content_block_delta",
                        &json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":text}}),
                    ));
                }
            }
            Some("toolUseEvent") => self.on_tool_use(&body, &mut out),
            Some("metadataEvent") => {
                if let Some(r) = body["stopReason"].as_str() {
                    self.stop_reason = Some(r.to_owned());
                }
            }
            Some("contextUsageEvent") => {
                self.context_pct = body["contextUsagePercentage"].as_f64().unwrap_or(0.0);
            }
            _ => {}
        }
        out
    }

    fn on_tool_use(&mut self, body: &Value, out: &mut Vec<Bytes>) {
        self.close_text(out);
        if let Some(id) = body["toolUseId"].as_str()
            && self.tool_open.as_ref().is_none_or(|(open, _)| open != id)
        {
            self.close_tool(out);
            let index = self.next_index;
            self.next_index += 1;
            self.saw_tool = true;
            self.tool_open = Some((id.to_owned(), index));
            out.push(sse(
                "content_block_start",
                &json!({"type":"content_block_start","index":index,"content_block":{
                    "type":"tool_use","id":id,"name":body["name"].as_str().unwrap_or(""),"input":{}}}),
            ));
        }
        let Some((_, index)) = self.tool_open else {
            return;
        };
        if let Some(input) = body["input"].as_str().filter(|s| !s.is_empty()) {
            self.out_chars += input.chars().count() as u64;
            out.push(sse(
                "content_block_delta",
                &json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":input}}),
            ));
        }
        if body["stop"].as_bool() == Some(true) {
            self.close_tool(out);
        }
    }

    fn start(&mut self, out: &mut Vec<Bytes>) {
        if !self.started {
            self.started = true;
            out.push(sse(
                "message_start",
                &json!({"type":"message_start","message":{
                    "id":self.id,"type":"message","role":"assistant","model":self.model,
                    "content":[],"stop_reason":null,"stop_sequence":null,
                    "usage":{"input_tokens":0,"output_tokens":0}}}),
            ));
        }
    }

    fn close_text(&mut self, out: &mut Vec<Bytes>) {
        if let Some(index) = self.text_open.take() {
            out.push(sse(
                "content_block_stop",
                &json!({"type":"content_block_stop","index":index}),
            ));
        }
    }

    fn close_tool(&mut self, out: &mut Vec<Bytes>) {
        if let Some((_, index)) = self.tool_open.take() {
            out.push(sse(
                "content_block_stop",
                &json!({"type":"content_block_stop","index":index}),
            ));
        }
    }

    /// `finish` for an upstream that has closed. A reply that never sent `metadataEvent`, left a
    /// tool block open, or stopped mid-frame was cut short: it ends in an `error` event, never in
    /// a `message_stop` that would pass the truncation off as a complete reply.
    pub(crate) fn finish_eof(&mut self, partial_frame: bool) -> Vec<Bytes> {
        if self.failed || !(partial_frame || self.tool_open.is_some() || self.stop_reason.is_none())
        {
            return self.finish();
        }
        self.fail("upstream ended mid-reply")
    }

    /// The reply broke (`message` says how): one `error` event, and nothing after it.
    pub(crate) fn fail(&mut self, message: &str) -> Vec<Bytes> {
        if self.failed {
            return Vec::new();
        }
        self.failed = true;
        let body = anthropic_error_body(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "message": message }).to_string().as_bytes(),
        );
        vec![Bytes::from(format!(
            "event: error\ndata: {}\n\n",
            String::from_utf8_lossy(&body)
        ))]
    }

    pub(crate) fn finish(&mut self) -> Vec<Bytes> {
        let mut out = Vec::new();
        if self.failed {
            return out;
        }
        self.start(&mut out);
        self.close_text(&mut out);
        self.close_tool(&mut out);
        let stop = if self.saw_tool {
            "tool_use"
        } else {
            match self.stop_reason.as_deref() {
                Some("TOOL_USE") => "tool_use",
                Some("MAX_TOKENS" | "LENGTH") => "max_tokens",
                _ => "end_turn",
            }
        };
        let input = (self.context_pct / 100.0 * self.max_input_tokens as f64).round() as u64;
        out.push(sse(
            "message_delta",
            &json!({"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":null},
                "usage":{"input_tokens":input,"output_tokens":self.out_chars / 4}}),
        ));
        out.push(sse("message_stop", &json!({"type":"message_stop"})));
        out
    }
}

/// The gap between paced events: 15ms feels smooth without being sluggish.
const PACE_GAP: Duration = Duration::from_millis(15);

/// One upstream reply format's bytes-to-Anthropic-SSE conversion, as [`translate_with`] drives
/// it: the legacy event-stream frames ([`LegacyReply`]) or the `CreateResponse` SSE
/// ([`super::responses_reply::ResponsesTranslator`]).
pub(crate) trait Translate {
    /// The events a chunk completes, and whether the reply cannot continue (a broken stream).
    fn push(&mut self, chunk: &[u8]) -> (Vec<Bytes>, bool);
    /// The reply broke (`message` says how): one `error` event, and nothing after it.
    fn fail(&mut self, message: &str) -> Vec<Bytes>;
    /// The upstream closed: the closing events, or an `error` if the reply was cut short.
    fn finish_eof(&mut self) -> Vec<Bytes>;
}

/// The legacy `GenerateAssistantResponse` reply: [`FrameDecoder`] then [`SseTranslator`].
pub(crate) struct LegacyReply {
    dec: FrameDecoder,
    t: SseTranslator,
}

impl Translate for LegacyReply {
    fn push(&mut self, chunk: &[u8]) -> (Vec<Bytes>, bool) {
        match self.dec.push(chunk) {
            Ok(frames) => {
                let t = &mut self.t;
                (frames.iter().flat_map(|f| t.on_frame(f)).collect(), false)
            }
            Err(e) => (self.t.fail(e.0), true),
        }
    }

    fn fail(&mut self, message: &str) -> Vec<Bytes> {
        self.t.fail(message)
    }

    fn finish_eof(&mut self) -> Vec<Bytes> {
        self.t.finish_eof(self.dec.pending())
    }
}

struct Upstream<S, T> {
    up: Pin<Box<S>>,
    t: T,
    queue: VecDeque<Bytes>,
    ended: bool,
    /// When the last event went out, if the stream is paced.
    last: Option<Instant>,
}

impl<S: Stream<Item = Result<Bytes, reqwest::Error>>, T: Translate> Upstream<S, T> {
    fn absorb(&mut self, item: Option<Result<Bytes, reqwest::Error>>) {
        match item {
            Some(Ok(chunk)) => {
                let (events, broken) = self.t.push(&chunk);
                self.queue.extend(events);
                if broken {
                    self.ended = true;
                }
            }
            Some(Err(e)) => {
                self.ended = true;
                self.queue
                    .extend(self.t.fail(&format!("upstream transport failed: {e}")));
            }
            None => {
                self.ended = true;
                self.queue.extend(self.t.finish_eof());
            }
        }
    }
}

/// Drives `upstream` through the decoder and translator. A transport or framing failure ends
/// the stream in an Anthropic `error` event, so the client reads why the reply stopped; the
/// stream itself never yields an `Err`. `paced` spaces events out (`MAX_GAP`, `MAX_LAG`) for a
/// client that watches the reply arrive; one that waits for the whole message is not slowed.
pub(crate) fn translate_stream<S>(
    upstream: S,
    t: SseTranslator,
    paced: bool,
) -> impl Stream<Item = Result<Bytes, std::io::Error>>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>>,
{
    translate_with(
        upstream,
        LegacyReply {
            dec: FrameDecoder::new(),
            t,
        },
        paced,
    )
}

/// [`translate_stream`] for any reply format.
pub(crate) fn translate_with<S, T>(
    upstream: S,
    t: T,
    paced: bool,
) -> impl Stream<Item = Result<Bytes, std::io::Error>>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>>,
    T: Translate,
{
    let init = Upstream {
        up: Box::pin(upstream),
        t,
        queue: VecDeque::new(),
        ended: false,
        last: None,
    };
    stream::unfold(init, move |mut s| async move {
        loop {
            if paced && !s.queue.is_empty() {
                // Absorb everything already read, without waiting: a wait here runs before every
                // event, not once per burst.
                while !s.ended {
                    match s.up.next().now_or_never() {
                        Some(item) => s.absorb(item),
                        None => break,
                    }
                }
            }
            if let Some(b) = s.queue.pop_front() {
                if paced && s.last.is_some() {
                    // Fixed 15ms gap between events — smooths Kiro's line-by-line delivery.
                    tokio::time::sleep(PACE_GAP).await;
                }
                if paced {
                    s.last = Some(Instant::now());
                }
                return Some((Ok(b), s));
            }
            if s.ended {
                return None;
            }
            let item = s.up.next().await;
            s.absorb(item);
        }
    })
}

/// Folds translated SSE into the single JSON message a non-streaming call returns. An `error`
/// event wins: the whole call failed, so its body is returned instead of a partial message.
pub(crate) fn sse_to_message(sse: &[u8]) -> Value {
    let mut msg = json!({"type":"message","role":"assistant","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":0,"output_tokens":0}});
    let mut blocks: Vec<Value> = Vec::new();
    let mut partial: Vec<String> = Vec::new();
    for ev in String::from_utf8_lossy(sse).split("\n\n") {
        let Some(data) = ev.lines().find_map(|l| l.strip_prefix("data: ")) else {
            continue;
        };
        let Ok(d) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        match d["type"].as_str() {
            Some("error") => return d,
            Some("message_start") => {
                for k in ["id", "model"] {
                    msg[k] = d["message"][k].clone();
                }
            }
            Some("content_block_start") => {
                blocks.push(d["content_block"].clone());
                partial.push(String::new());
            }
            Some("content_block_delta") => {
                let i = d["index"].as_u64().unwrap_or(0) as usize;
                let (Some(block), Some(buf)) = (blocks.get_mut(i), partial.get_mut(i)) else {
                    continue;
                };
                if let Some(t) = d["delta"]["text"].as_str() {
                    let cur = block["text"].as_str().unwrap_or("");
                    block["text"] = Value::from(format!("{cur}{t}"));
                } else if let Some(p) = d["delta"]["partial_json"].as_str() {
                    buf.push_str(p);
                }
            }
            Some("message_delta") => {
                msg["stop_reason"] = d["delta"]["stop_reason"].clone();
                msg["usage"] = d["usage"].clone();
            }
            _ => {}
        }
    }
    for (block, buf) in blocks.iter_mut().zip(&partial) {
        if block["type"] == "tool_use" {
            block["input"] = serde_json::from_str(buf).unwrap_or_else(|_| json!({}));
        }
    }
    msg["content"] = Value::Array(blocks);
    msg
}

/// Anthropic's own answer to a thread it does not hold. Claude Code recovers by sending the whole
/// conversation as a new thread; without the `error_code` it fails the turn instead.
pub(crate) fn thread_not_found_body() -> Bytes {
    Bytes::from(
        json!({"type":"error","error":{
            "type":"not_found_error",
            "message":"No thread state was found for the requested previous_message_id",
            "details":{"error_code":"thread_not_found"}}})
        .to_string(),
    )
}

/// Kiro's error body in Anthropic's error envelope, status mapped to the nearest error type.
pub(crate) fn anthropic_error_body(status: StatusCode, kiro_body: &[u8]) -> Bytes {
    let kind = match status.as_u16() {
        429 => "rate_limit_error",
        402 | 403 => "permission_error",
        400 => "invalid_request_error",
        _ => "api_error",
    };
    let message = serde_json::from_slice::<Value>(kiro_body)
        .ok()
        .and_then(|v| {
            ["message", "Message"]
                .iter()
                .find_map(|k| v[k].as_str().map(str::to_owned))
                .or_else(|| v["error"]["message"].as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| String::from_utf8_lossy(kiro_body).into_owned());
    Bytes::from(json!({"type":"error","error":{"type":kind,"message":message}}).to_string())
}
