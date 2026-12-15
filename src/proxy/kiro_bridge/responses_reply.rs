//! Kiro's `CreateResponse` reply, rewritten as an Anthropic Messages reply. `CreateResponse`
//! (`POST /v1/responses`) answers in OpenAI-Responses SSE (`event: response.*` / `data: {json}`,
//! ending in `data: [DONE]`); the event names and order this reads were captured from kiro-cli
//! 3.8. The output is the same Anthropic SSE [`super::reply::SseTranslator`] emits, so
//! `sse_to_message`, the pacing driver and the usage parser read both formats alike.
//!
//! A tool-call turn ends `response.completed` with `status: "requires_action"`, not
//! `"completed"`. Reasoning items carry only `"..."` and are dropped, as the legacy path drops
//! reasoning frames. Kiro's `usage` names no token counts, only `kiro:credits` and
//! `kiro:context_usage_percentage`, so input tokens come from the percentage (as the legacy
//! `contextUsageEvent` does) and output tokens from the characters streamed.

use std::sync::atomic::Ordering;

use axum::body::Bytes;
use hyper::StatusCode;
use serde_json::{Value, json};

use super::reply::{NEXT_MESSAGE, Translate, anthropic_error_body, sse};

/// Far above any real event; a buffer past it with no event boundary is a broken stream.
const MAX_EVENT: usize = 16 * 1024 * 1024;

pub(crate) struct ResponsesTranslator {
    buf: Vec<u8>,
    model: String,
    max_input_tokens: u64,
    id: String,
    started: bool,
    failed: bool,
    /// A terminal event (`response.completed` or `response.incomplete`) was translated.
    done: bool,
    next_index: u32,
    text_open: Option<u32>,
    /// The open tool block's index, and whether any of its arguments went out yet.
    tool_open: Option<(u32, bool)>,
    saw_tool: bool,
    out_chars: u64,
}

impl ResponsesTranslator {
    pub(crate) fn new(model: &str, max_input_tokens: u64) -> Self {
        Self {
            buf: Vec::new(),
            model: model.to_owned(),
            max_input_tokens,
            id: format!("msg_kiro_{}", NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed)),
            started: false,
            failed: false,
            done: false,
            next_index: 0,
            text_open: None,
            tool_open: None,
            saw_tool: false,
            out_chars: 0,
        }
    }

    /// One complete SSE event (the text between blank lines): its `data:` lines, joined.
    fn on_event(&mut self, raw: &str, out: &mut Vec<Bytes>) {
        let data: String = raw
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(|d| d.strip_prefix(' ').unwrap_or(d))
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        let Ok(d) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        let kind = d["type"].as_str().map_or_else(
            || {
                raw.lines()
                    .find_map(|l| l.strip_prefix("event:"))
                    .map_or_else(String::new, |e| e.trim().to_owned())
            },
            str::to_owned,
        );
        self.on_data(&kind, &d, out);
    }

    fn on_data(&mut self, kind: &str, d: &Value, out: &mut Vec<Bytes>) {
        if self.failed || self.done {
            return;
        }
        match kind {
            "error" => {
                let status = error_status(d["code"].as_str().unwrap_or(""));
                out.extend(self.error(status, d));
                return;
            }
            "response.failed" => {
                let e = &d["response"]["error"];
                let status = error_status(e["code"].as_str().unwrap_or(""));
                out.extend(self.error(status, e));
                return;
            }
            _ => {}
        }
        self.start(out);
        match kind {
            "response.output_item.added" if d["item"]["type"] == "function_call" => {
                self.open_tool(&d["item"], out);
            }
            // A refusal is shown as text, so the client reads Kiro's reason instead of nothing.
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(text) = d["delta"].as_str().filter(|t| !t.is_empty()) {
                    self.close_tool(out);
                    let index = self.open_text(out);
                    self.out_chars += text.chars().count() as u64;
                    out.push(sse(
                        "content_block_delta",
                        &json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":text}}),
                    ));
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(args) = d["delta"].as_str() {
                    self.tool_args(args, out);
                }
            }
            "response.function_call_arguments.done" => {
                // Some servers send the arguments only here; never twice.
                if let (Some((_, false)), Some(args)) = (self.tool_open, d["arguments"].as_str()) {
                    self.tool_args(args, out);
                }
            }
            "response.output_item.done" => match d["item"]["type"].as_str() {
                Some("message") => self.close_text(out),
                Some("function_call") => {
                    if self.tool_open.is_none() {
                        self.open_tool(&d["item"], out);
                    }
                    if let (Some((_, false)), Some(args)) =
                        (self.tool_open, d["item"]["arguments"].as_str())
                    {
                        self.tool_args(args, out);
                    }
                    self.close_tool(out);
                }
                _ => {}
            },
            "response.completed" | "response.incomplete" => {
                let r = &d["response"];
                let stop = if self.saw_tool || r["status"] == "requires_action" {
                    "tool_use"
                } else if r["incomplete_details"]["reason"] == "content_filter" {
                    // Not `max_tokens`: Claude Code would retry a refusal as an output overflow.
                    "refusal"
                } else if kind == "response.incomplete" {
                    "max_tokens"
                } else {
                    "end_turn"
                };
                self.close_text(out);
                self.close_tool(out);
                let usage = &r["usage"];
                let input = usage["input_tokens"].as_u64().unwrap_or_else(|| {
                    let pct = usage["kiro:context_usage_percentage"]
                        .as_f64()
                        .unwrap_or(0.0);
                    (pct / 100.0 * self.max_input_tokens as f64).round() as u64
                });
                let output = usage["output_tokens"]
                    .as_u64()
                    .unwrap_or(self.out_chars / 4);
                out.push(sse(
                    "message_delta",
                    &json!({"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":null},
                        "usage":{"input_tokens":input,"output_tokens":output,
                            "kiro_credits":usage["kiro:credits"]["value"]}}),
                ));
                out.push(sse("message_stop", &json!({"type":"message_stop"})));
                self.done = true;
            }
            _ => {} // created, in_progress, content parts, reasoning, anything new
        }
    }

    fn error(&mut self, status: StatusCode, e: &Value) -> Vec<Bytes> {
        self.failed = true;
        let body = anthropic_error_body(status, e.to_string().as_bytes());
        vec![Bytes::from(format!(
            "event: error\ndata: {}\n\n",
            String::from_utf8_lossy(&body)
        ))]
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

    fn open_text(&mut self, out: &mut Vec<Bytes>) -> u32 {
        if let Some(i) = self.text_open {
            return i;
        }
        let i = self.next_index;
        self.next_index += 1;
        out.push(sse(
            "content_block_start",
            &json!({"type":"content_block_start","index":i,"content_block":{"type":"text","text":""}}),
        ));
        self.text_open = Some(i);
        i
    }

    fn open_tool(&mut self, item: &Value, out: &mut Vec<Bytes>) {
        self.close_text(out);
        self.close_tool(out);
        let index = self.next_index;
        self.next_index += 1;
        self.saw_tool = true;
        self.tool_open = Some((index, false));
        let id = item["call_id"]
            .as_str()
            .or_else(|| item["id"].as_str())
            .unwrap_or("");
        out.push(sse(
            "content_block_start",
            &json!({"type":"content_block_start","index":index,"content_block":{
                "type":"tool_use","id":id,"name":item["name"].as_str().unwrap_or(""),"input":{}}}),
        ));
    }

    fn tool_args(&mut self, args: &str, out: &mut Vec<Bytes>) {
        let Some((index, sent)) = self.tool_open.as_mut() else {
            return;
        };
        if args.is_empty() {
            return;
        }
        *sent = true;
        self.out_chars += args.chars().count() as u64;
        out.push(sse(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":*index,"delta":{"type":"input_json_delta","partial_json":args}}),
        ));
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
        if let Some((index, _)) = self.tool_open.take() {
            out.push(sse(
                "content_block_stop",
                &json!({"type":"content_block_stop","index":index}),
            ));
        }
    }
}

/// The status an OpenAI-style error `code` names.
fn error_status(code: &str) -> StatusCode {
    match code {
        c if c.contains("rate_limit") || c.contains("Throttling") => StatusCode::TOO_MANY_REQUESTS,
        c if c.contains("AccessDenied") || c.contains("permission") => StatusCode::FORBIDDEN,
        c if c.contains("invalid") || c.contains("Validation") => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

impl Translate for ResponsesTranslator {
    fn push(&mut self, chunk: &[u8]) -> (Vec<Bytes>, bool) {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        // An event ends at a blank line; tolerate CRLF framing too.
        while let Some((at, sep)) = find_boundary(&self.buf) {
            let raw = String::from_utf8_lossy(&self.buf[..at]).into_owned();
            self.buf.drain(..at + sep);
            self.on_event(&raw, &mut out);
        }
        if self.buf.len() > MAX_EVENT {
            self.buf.clear();
            return (self.fail("implausible event length"), true);
        }
        (out, false)
    }

    fn fail(&mut self, message: &str) -> Vec<Bytes> {
        if self.failed || self.done {
            return Vec::new();
        }
        self.error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "message": message }),
        )
    }

    /// A reply that ended without a terminal event was cut short: an `error`, never a
    /// `message_stop` that would pass the truncation off as a complete reply. A final event
    /// without its blank line is still read.
    fn finish_eof(&mut self) -> Vec<Bytes> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let raw = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
            self.on_event(&raw, &mut out);
        }
        if !self.failed && !self.done {
            out.extend(self.fail("upstream ended mid-reply"));
        }
        out
    }
}

fn find_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2));
    let crlf = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}
