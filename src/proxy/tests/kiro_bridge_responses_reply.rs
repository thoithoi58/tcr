//! Kiro `CreateResponse` SSE to Anthropic SSE. The event sequences mirror a kiro-cli 3.8 capture
//! (event names, field names and order), with every identifier and text replaced.

use super::*;
use kiro_bridge::reply::{Translate as _, sse_to_message};
use kiro_bridge::responses_reply::ResponsesTranslator;
use serde_json::{Value, json};

fn ev(kind: &str, mut data: Value) -> String {
    data["type"] = kind.into();
    format!("event: {kind}\ndata: {data}\n\n")
}

fn created() -> String {
    ev(
        "response.created",
        json!({"sequence_number":0,"response":{"id":"resp_1","status":"in_progress","output":[],"usage":null}}),
    )
}

fn completed(status: &str) -> String {
    ev(
        "response.completed",
        json!({"response":{"id":"resp_1","status":status,"usage":{
            "kiro:credits":{"value":0.01,"unit":"credit","unit_plural":"credits"},
            "kiro:context_usage_percentage":2.5}}}),
    )
}

fn reasoning() -> String {
    [
        ev(
            "response.output_item.added",
            json!({"output_index":1,"item":{"type":"reasoning","id":"rs_1","summary":[]}}),
        ),
        ev(
            "response.reasoning_part.added",
            json!({"item_id":"rs_1","part":{"type":"reasoning_text","text":""}}),
        ),
        ev(
            "response.reasoning_text.delta",
            json!({"item_id":"rs_1","delta":"..."}),
        ),
        ev(
            "response.reasoning_text.done",
            json!({"item_id":"rs_1","text":"..."}),
        ),
        ev(
            "response.output_item.done",
            json!({"output_index":1,"item":{"type":"reasoning","id":"rs_1"}}),
        ),
    ]
    .concat()
}

fn text_turn() -> String {
    [
        created(),
        ev("response.in_progress", json!({"response":{"status":"in_progress"}})),
        ev(
            "response.output_item.added",
            json!({"output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","status":"in_progress","content":[]}}),
        ),
        ev(
            "response.content_part.added",
            json!({"item_id":"msg_1","output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
        ),
        ev(
            "response.output_text.delta",
            json!({"item_id":"msg_1","output_index":0,"content_index":0,"delta":"Hel"}),
        ),
        ev(
            "response.output_text.delta",
            json!({"item_id":"msg_1","output_index":0,"content_index":0,"delta":"lo"}),
        ),
        ev(
            "response.output_text.done",
            json!({"item_id":"msg_1","output_index":0,"content_index":0,"text":"Hello"}),
        ),
        ev(
            "response.content_part.done",
            json!({"item_id":"msg_1","part":{"type":"output_text","text":"Hello"}}),
        ),
        ev(
            "response.output_item.done",
            json!({"output_index":0,"item":{"type":"message","id":"msg_1","status":"completed"}}),
        ),
        reasoning(),
        completed("completed"),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat()
}

fn tool_turn() -> String {
    [
        created(),
        ev(
            "response.output_item.added",
            json!({"output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","content":[]}}),
        ),
        ev(
            "response.output_text.delta",
            json!({"item_id":"msg_1","delta":"Running it."}),
        ),
        ev(
            "response.output_item.done",
            json!({"output_index":0,"item":{"type":"message","id":"msg_1"}}),
        ),
        ev(
            "response.output_item.added",
            json!({"output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"tooluse_1","name":"bash","arguments":""}}),
        ),
        ev(
            "response.function_call_arguments.delta",
            json!({"item_id":"fc_1","output_index":1,"delta":"{\"command\":"}),
        ),
        ev(
            "response.function_call_arguments.delta",
            json!({"item_id":"fc_1","output_index":1,"delta":"\"ls\"}"}),
        ),
        ev(
            "response.function_call_arguments.done",
            json!({"item_id":"fc_1","output_index":1,"arguments":"{\"command\":\"ls\"}"}),
        ),
        ev(
            "response.output_item.done",
            json!({"output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"tooluse_1","name":"bash","arguments":"{\"command\":\"ls\"}"}}),
        ),
        reasoning(),
        completed("requires_action"),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat()
}

/// Every chunking of `wire` is fed through one translator, ending at EOF.
fn run_chunked(wire: &[u8], chunk: usize) -> Vec<u8> {
    let mut t = ResponsesTranslator::new("claude-sonnet-4.6", 200_000);
    let mut out = Vec::new();
    for piece in wire.chunks(chunk) {
        let (events, broken) = t.push(piece);
        for b in &events {
            out.extend(b);
        }
        assert!(!broken);
    }
    t.finish_eof().iter().for_each(|b| out.extend(b));
    out
}

fn parse(sse: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(sse)
        .split("\n\n")
        .filter_map(|ev| ev.lines().find_map(|l| l.strip_prefix("data: ")))
        .map(|d| serde_json::from_str(d).expect("json data"))
        .collect()
}

fn types(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| e["type"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn a_text_turn_becomes_one_text_block_ending_the_turn() {
    let events = parse(&run_chunked(text_turn().as_bytes(), usize::MAX));
    assert_eq!(
        types(&events),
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
    assert_eq!(events[0]["message"]["model"], "claude-sonnet-4.6");
    assert_eq!(events[1]["content_block"]["type"], "text");
    let delta = &events[5];
    assert_eq!(delta["delta"]["stop_reason"], "end_turn");
    // 2.5% of a 200k context.
    assert_eq!(delta["usage"]["input_tokens"], 5000);
}

/// Kiro sends no token counts, only `kiro:credits`: the one real cost figure, so it rides the
/// closing delta for the proxy to record on the session.
#[test]
fn kiro_credits_reach_the_closing_delta() {
    let events = parse(&run_chunked(text_turn().as_bytes(), usize::MAX));
    let delta = events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .unwrap();
    assert_eq!(delta["usage"]["kiro_credits"], 0.01);
}

#[test]
fn a_tool_turn_becomes_a_tool_use_block_and_stops_for_the_tool() {
    let msg = sse_to_message(&run_chunked(tool_turn().as_bytes(), usize::MAX));
    assert_eq!(msg["stop_reason"], "tool_use");
    assert_eq!(msg["content"][0]["type"], "text");
    assert_eq!(msg["content"][0]["text"], "Running it.");
    assert_eq!(msg["content"][1]["type"], "tool_use");
    assert_eq!(msg["content"][1]["id"], "tooluse_1");
    assert_eq!(msg["content"][1]["name"], "bash");
    assert_eq!(msg["content"][1]["input"], json!({"command": "ls"}));
    assert_eq!(msg["content"].as_array().unwrap().len(), 2, "{msg}");
}

#[test]
fn chunk_boundaries_do_not_change_the_reply() {
    // The message id is a process-wide counter, so it is the one field that may differ.
    let message = |chunk: usize| {
        let mut m = sse_to_message(&run_chunked(tool_turn().as_bytes(), chunk));
        m["id"] = Value::Null;
        m
    };
    let whole = message(usize::MAX);
    for size in [1, 3, 7, 64] {
        assert_eq!(message(size), whole, "chunk size {size}");
    }
}

#[test]
fn arguments_sent_only_on_done_still_reach_the_tool_block() {
    let wire = [
        created(),
        ev(
            "response.output_item.added",
            json!({"item":{"type":"function_call","call_id":"tooluse_2","name":"read","arguments":""}}),
        ),
        ev(
            "response.function_call_arguments.done",
            json!({"arguments":"{\"path\":\"a\"}"}),
        ),
        ev(
            "response.output_item.done",
            json!({"item":{"type":"function_call","call_id":"tooluse_2","name":"read","arguments":"{\"path\":\"a\"}"}}),
        ),
        completed("requires_action"),
    ]
    .concat();
    let msg = sse_to_message(&run_chunked(wire.as_bytes(), usize::MAX));
    assert_eq!(msg["content"][0]["input"], json!({"path": "a"}));
}

#[test]
fn a_stream_cut_before_completed_ends_in_an_error_not_a_stop() {
    let wire = text_turn();
    let cut = &wire[..wire.find("event: response.completed").unwrap()];
    let events = parse(&run_chunked(cut.as_bytes(), usize::MAX));
    let kinds = types(&events);
    assert_eq!(kinds.last().map(String::as_str), Some("error"));
    assert!(!kinds.iter().any(|k| k == "message_stop"), "{kinds:?}");
}

#[test]
fn response_failed_becomes_an_anthropic_error() {
    let wire = [
        created(),
        ev(
            "response.failed",
            json!({"response":{"status":"failed","error":{"code":"server_error","message":"boom"}}}),
        ),
    ]
    .concat();
    let msg = sse_to_message(&run_chunked(wire.as_bytes(), usize::MAX));
    assert_eq!(msg["type"], "error");
    assert_eq!(msg["error"]["message"], "boom");
}

#[test]
fn an_error_event_becomes_an_anthropic_error() {
    let wire = ev(
        "error",
        json!({"code":"rate_limit_exceeded","message":"slow down"}),
    );
    let msg = sse_to_message(&run_chunked(wire.as_bytes(), usize::MAX));
    assert_eq!(msg["error"]["type"], "rate_limit_error");
    assert_eq!(msg["error"]["message"], "slow down");
}

#[test]
fn an_incomplete_reply_stops_on_max_tokens() {
    let wire = [
        created(),
        ev("response.output_text.delta", json!({"delta":"partial"})),
        ev(
            "response.incomplete",
            json!({"response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}}),
        ),
    ]
    .concat();
    let msg = sse_to_message(&run_chunked(wire.as_bytes(), usize::MAX));
    assert_eq!(msg["stop_reason"], "max_tokens");
    assert_eq!(msg["content"][0]["text"], "partial");
}

/// Event names and fields from a captured Kiro refusal; the text is replaced.
#[test]
fn a_content_filter_refusal_stops_on_refusal_with_its_text() {
    let wire = [
        created(),
        ev(
            "response.content_part.added",
            json!({"part":{"type":"refusal","refusal":""}}),
        ),
        ev("response.refusal.delta", json!({"delta":"cannot continue"})),
        ev("response.refusal.done", json!({"refusal":"cannot continue"})),
        ev(
            "response.incomplete",
            json!({"response":{"status":"incomplete","incomplete_details":{"reason":"content_filter"}}}),
        ),
    ]
    .concat();
    let msg = sse_to_message(&run_chunked(wire.as_bytes(), usize::MAX));
    assert_eq!(msg["stop_reason"], "refusal");
    assert_eq!(msg["content"][0]["text"], "cannot continue");
}

#[tokio::test]
async fn translate_with_drives_the_responses_translator_to_the_end() {
    use futures::StreamExt as _;
    let chunks: Vec<Result<Bytes, reqwest::Error>> = text_turn()
        .into_bytes()
        .chunks(5)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    let out: Vec<u8> = kiro_bridge::reply::translate_with(
        futures::stream::iter(chunks),
        ResponsesTranslator::new("m", 1000),
        false,
    )
    .map(|b| b.unwrap().to_vec())
    .concat()
    .await;
    let kinds = types(&parse(&out));
    assert_eq!(kinds.last().map(String::as_str), Some("message_stop"));
}
