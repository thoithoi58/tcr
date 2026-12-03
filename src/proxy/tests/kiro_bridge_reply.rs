//! Kiro event-stream frames to Anthropic SSE. The `.bin` fixtures are captured replies with
//! every identifier replaced; the hand-built frames carry zero CRCs, which the decoder ignores.

use super::*;
use kiro_bridge::reply::{
    Frame, FrameDecoder, SseTranslator, anthropic_error_body, sse_to_message,
};
use serde_json::{Value, json};

const TEXT: &[u8] = include_bytes!("../../../tests/fixtures/kiro/chat_text.bin");
const TOOL: &[u8] = include_bytes!("../../../tests/fixtures/kiro/chat_tool_use.bin");

fn header(name: &str, value: &str) -> Vec<u8> {
    let mut h = vec![name.len() as u8];
    h.extend(name.as_bytes());
    h.push(7);
    h.extend((value.len() as u16).to_be_bytes());
    h.extend(value.as_bytes());
    h
}

fn frame(headers: &[(&str, &str)], payload: &Value) -> Vec<u8> {
    let h: Vec<u8> = headers.iter().flat_map(|(n, v)| header(n, v)).collect();
    let p = payload.to_string();
    let total = 12 + h.len() + p.len() + 4;
    let mut f = Vec::new();
    f.extend((total as u32).to_be_bytes());
    f.extend((h.len() as u32).to_be_bytes());
    f.extend([0; 4]);
    f.extend(h);
    f.extend(p.as_bytes());
    f.extend([0; 4]);
    f
}

fn event(kind: &str, payload: Value) -> Vec<u8> {
    frame(
        &[(":event-type", kind), (":message-type", "event")],
        &payload,
    )
}

fn exception(kind: &str, payload: Value) -> Vec<u8> {
    frame(
        &[(":exception-type", kind), (":message-type", "exception")],
        &payload,
    )
}

fn translate(bytes: &[u8]) -> Vec<Value> {
    let mut dec = FrameDecoder::new();
    let mut t = SseTranslator::new("claude-opus-4.5", 200_000);
    let mut out: Vec<u8> = Vec::new();
    for f in dec.push(bytes).unwrap() {
        t.on_frame(&f).iter().for_each(|b| out.extend(b));
    }
    t.finish().iter().for_each(|b| out.extend(b));
    parse(&out)
}

fn parse(sse: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(sse)
        .split("\n\n")
        .filter_map(|e| e.lines().find_map(|l| l.strip_prefix("data: ")))
        .map(|d| serde_json::from_str(d).unwrap())
        .collect()
}

fn types(events: &[Value]) -> Vec<&str> {
    events.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

#[test]
fn decoder_reads_frames_split_across_chunks() {
    let mut dec = FrameDecoder::new();
    let mut frames: Vec<Frame> = Vec::new();
    for b in TEXT {
        frames.extend(dec.push(&[*b]).unwrap());
    }
    // The fixture has two text frames; the doubled "assistantResponseEvent" is the point.
    let kinds: Vec<_> = frames
        .iter()
        .map(|f| f.event_type.clone().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "initial-response",
            "assistantResponseEvent",
            "assistantResponseEvent",
            "reasoningContentEvent",
            "metadataEvent",
            "contextUsageEvent"
        ]
    );
}

#[test]
fn text_reply_becomes_anthropic_sse() {
    let ev = translate(TEXT);
    assert_eq!(
        types(&ev),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert_eq!(ev[0]["message"]["model"], "claude-opus-4.5");
    let text: String = ev
        .iter()
        .filter_map(|e| e["delta"]["text"].as_str())
        .collect();
    assert_eq!(text, "Hello world");
    assert_eq!(ev[5]["delta"]["stop_reason"], "end_turn");
    assert!(!serde_json::to_string(&ev).unwrap().contains("thinking"));
}

#[test]
fn tool_use_split_across_frames() {
    let mut bytes = event("toolUseEvent", json!({"name":"read","toolUseId":"toolu_a"}));
    bytes.extend(event(
        "toolUseEvent",
        json!({"name":"read","toolUseId":"toolu_a","input":"{\"pa"}),
    ));
    bytes.extend(event(
        "toolUseEvent",
        json!({"name":"read","toolUseId":"toolu_a","input":"th\":\"a.txt\"}"}),
    ));
    bytes.extend(event(
        "toolUseEvent",
        json!({"name":"read","toolUseId":"toolu_a","stop":true}),
    ));
    bytes.extend(event("metadataEvent", json!({"stopReason":"TOOL_USE"})));
    for ev in [translate(&bytes), translate(TOOL)] {
        let starts: Vec<_> = ev
            .iter()
            .filter(|e| e["type"] == "content_block_start")
            .collect();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0]["content_block"]["type"], "tool_use");
        let json: String = ev
            .iter()
            .filter_map(|e| e["delta"]["partial_json"].as_str())
            .collect();
        assert!(serde_json::from_str::<Value>(&json).unwrap().is_object());
        assert_eq!(ev[ev.len() - 2]["delta"]["stop_reason"], "tool_use");
    }
    let json: String = translate(&bytes)
        .iter()
        .filter_map(|e| e["delta"]["partial_json"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(json, r#"{"path":"a.txt"}"#);
}

#[test]
fn exception_midstream_becomes_error_event() {
    let mut bytes = event("assistantResponseEvent", json!({"content":"Hi"}));
    bytes.extend(exception(
        "ThrottlingException",
        json!({"message":"slow down"}),
    ));
    let mut dec = FrameDecoder::new();
    let mut t = SseTranslator::new("m", 1000);
    let mut out = Vec::new();
    for f in dec.push(&bytes).unwrap() {
        t.on_frame(&f).iter().for_each(|b| out.extend(b));
    }
    t.finish().iter().for_each(|b| out.extend(b));
    let ev = parse(&out);
    let last = ev.last().unwrap();
    assert_eq!(last["type"], "error");
    assert_eq!(last["error"]["type"], "rate_limit_error");
    assert_eq!(last["error"]["message"], "slow down");
    assert!(!types(&ev).contains(&"message_stop"));
}

#[test]
fn usage_estimated_from_context_percentage() {
    let ev = translate(TEXT);
    assert_eq!(ev[5]["usage"]["input_tokens"], 3000);
}

#[test]
fn sse_to_message_assembles_text_and_tool_use() {
    let mut bytes = event("assistantResponseEvent", json!({"content":"Let me look."}));
    bytes.extend(event(
        "toolUseEvent",
        json!({"name":"read","toolUseId":"toolu_a"}),
    ));
    bytes.extend(event(
        "toolUseEvent",
        json!({"toolUseId":"toolu_a","input":"{\"path\":\"a.txt\"}"}),
    ));
    bytes.extend(event(
        "toolUseEvent",
        json!({"toolUseId":"toolu_a","stop":true}),
    ));
    let mut dec = FrameDecoder::new();
    let mut t = SseTranslator::new("claude-opus-4.5", 200_000);
    let mut out = Vec::new();
    for f in dec.push(&bytes).unwrap() {
        t.on_frame(&f).iter().for_each(|b| out.extend(b));
    }
    t.finish().iter().for_each(|b| out.extend(b));
    let msg = sse_to_message(&out);
    assert_eq!(msg["model"], "claude-opus-4.5");
    assert_eq!(msg["stop_reason"], "tool_use");
    assert_eq!(
        msg["content"],
        json!([
            {"type":"text","text":"Let me look."},
            {"type":"tool_use","id":"toolu_a","name":"read","input":{"path":"a.txt"}}
        ])
    );
}

#[test]
fn error_body_maps_status_and_message() {
    let body = anthropic_error_body(
        StatusCode::PAYMENT_REQUIRED,
        br#"{"message":"out of credit"}"#,
    );
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"]["type"], "permission_error");
    assert_eq!(v["error"]["message"], "out of credit");
}

#[tokio::test]
async fn translate_stream_flushes_finish_after_upstream_ends() {
    use futures::StreamExt;
    let chunks = TEXT
        .chunks(7)
        .map(|c| Ok::<_, reqwest::Error>(Bytes::copy_from_slice(c)));
    let t = SseTranslator::new("claude-opus-4.5", 200_000);
    let out: Vec<u8> =
        kiro_bridge::reply::translate_stream(futures::stream::iter(chunks), t, false)
            .map(|r| r.unwrap().to_vec())
            .concat()
            .await;
    assert_eq!(types(&parse(&out)).last(), Some(&"message_stop"));
}

/// A framing failure after `message_start` ends the stream in an Anthropic `error` event the
/// client can read, never a bare transport error that drops the connection.
#[tokio::test]
async fn translate_stream_framing_error_becomes_error_event() {
    use futures::StreamExt;
    let chunks = [
        event("assistantResponseEvent", json!({"content":"Hi"})),
        vec![0xff; 16],
    ]
    .map(|c| Ok::<_, reqwest::Error>(Bytes::from(c)));
    let t = SseTranslator::new("claude-opus-4.5", 200_000);
    let items: Vec<_> =
        kiro_bridge::reply::translate_stream(futures::stream::iter(chunks), t, false)
            .collect()
            .await;
    let out: Vec<u8> = items
        .into_iter()
        .flat_map(|r| r.expect("no transport error reaches the client").to_vec())
        .collect();
    let ev = parse(&out);
    assert_eq!(types(&ev).first(), Some(&"message_start"));
    assert_eq!(types(&ev).last(), Some(&"error"));
    assert!(!types(&ev).contains(&"message_stop"));
}

fn run_to_eof(bytes: &[u8]) -> Vec<Value> {
    let mut dec = FrameDecoder::new();
    let mut t = SseTranslator::new("m", 1000);
    let mut out = Vec::new();
    for f in dec.push(bytes).unwrap() {
        t.on_frame(&f).iter().for_each(|b| out.extend(b));
    }
    t.finish_eof(dec.pending())
        .iter()
        .for_each(|b| out.extend(b));
    parse(&out)
}

#[test]
fn truncated_upstream_ends_in_error_not_message_stop() {
    for bytes in [&TEXT[..TEXT.len() - 5], &TOOL[..TOOL.len() / 2], &[][..]] {
        let ev = run_to_eof(bytes);
        let last = ev.last().unwrap();
        assert_eq!(last["type"], "error");
        assert_eq!(last["error"]["type"], "api_error");
        assert!(!types(&ev).contains(&"message_stop"));
    }
    // An open tool block with whole frames only is still truncation.
    let open = event(
        "toolUseEvent",
        json!({"name":"read","toolUseId":"toolu_a","input":"{\"pa"}),
    );
    assert_eq!(run_to_eof(&open).last().unwrap()["type"], "error");
}

#[test]
fn metadata_stop_reason_maps_without_tool_events() {
    for (reason, want) in [("TOOL_USE", "tool_use"), ("MAX_TOKENS", "max_tokens")] {
        let mut bytes = event("assistantResponseEvent", json!({"content":"x"}));
        bytes.extend(event("metadataEvent", json!({"stopReason":reason})));
        let ev = run_to_eof(&bytes);
        assert_eq!(ev[ev.len() - 2]["delta"]["stop_reason"], want);
    }
}

/// A burst of text that arrives in one read is cut into pieces and spread out, never handed
/// to the client in one lump; unpaced, the same burst goes out at once.
#[tokio::test]
async fn paced_stream_spreads_a_burst() {
    use futures::StreamExt;
    let text = "x".repeat(160);
    let mut burst = event("assistantResponseEvent", json!({ "content": text }));
    burst.extend(event("metadataEvent", json!({"stopReason":"END_TURN"})));
    for paced in [true, false] {
        let chunks = [Ok::<_, reqwest::Error>(Bytes::from(burst.clone()))];
        let t = SseTranslator::new("m", 1000);
        let start = Instant::now();
        let out: Vec<u8> =
            kiro_bridge::reply::translate_stream(futures::stream::iter(chunks), t, paced)
                .map(|r| r.unwrap().to_vec())
                .concat()
                .await;
        let took = start.elapsed();
        let ev = parse(&out);
        let deltas: Vec<&str> = ev
            .iter()
            .filter_map(|e| e["delta"]["text"].as_str())
            .collect();
        assert_eq!(deltas.concat(), text);
        assert_eq!(deltas.len(), 20, "160 chars in pieces of 8");
        assert_eq!(types(&ev).last(), Some(&"message_stop"));
        if paced {
            // 25 events in the backlog: 24 gaps of 500/25 = 20 ms.
            assert!(
                took >= Duration::from_millis(400),
                "paced took {took:?}"
            );
            assert!(
                took < Duration::from_millis(1500),
                "paced took {took:?}"
            );
        } else {
            assert!(
                took < Duration::from_millis(100),
                "unpaced took {took:?}"
            );
        }
    }
}
