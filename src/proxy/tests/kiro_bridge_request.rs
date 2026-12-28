//! Anthropic Messages request to Kiro chat call. The shape is checked against a captured
//! kiro-cli request (`req_tool_result.json`, identifiers replaced) by key path, not by value.

use super::*;
use kiro_bridge::request::{
    BridgeCtx, conversation_id_for, estimate_input_tokens, request_shape, to_kiro_request,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const CAPTURED: &str = include_str!("../../../tests/fixtures/kiro/req_tool_result.json");
const ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";

fn ctx() -> BridgeCtx<'static> {
    BridgeCtx {
        conversation_id: "00000000-0000-4000-8000-000000000001",
        model_id: "claude-sonnet-4.6",
        profile_arn: ARN,
    }
}

fn convert(body: Value) -> Value {
    let out = to_kiro_request(body.to_string().as_bytes(), &ctx()).expect("converts");
    serde_json::from_slice(&out).expect("json out")
}

/// Key paths, with array indexes folded to `[]` and each array's elements unioned.
fn paths(v: &Value, at: &str, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, c) in m {
                let p = format!("{at}/{k}");
                out.insert(p.clone());
                paths(c, &p, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|c| paths(c, &format!("{at}[]"), out)),
        _ => {}
    }
}

#[test]
fn simple_turn_matches_kiro_shape() {
    let v = convert(json!({"system": "S", "messages": [{"role": "user", "content": "hi"}]}));
    let st = &v["conversationState"];
    let cur = &st["currentMessage"]["userInputMessage"];
    let content = cur["content"].as_str().unwrap();
    assert!(
        content.starts_with('S') && content.contains("hi"),
        "{content}"
    );
    assert_eq!(cur["modelId"], "claude-sonnet-4.6");
    assert_eq!(cur["origin"], "KIRO_CLI");
    assert_eq!(st["history"], json!([]));
    assert_eq!(st["conversationId"], ctx().conversation_id);
    assert_eq!(v["profileArn"], ARN);
}

#[test]
fn anthropic_history_with_thinking_and_tools_alternates() {
    let input = json!({"path": "a.txt"});
    let v = convert(json!({"messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "SECRET-THOUGHT", "signature": "x"},
            {"type": "text", "text": "reading"},
            {"type": "tool_use", "id": "toolu_1", "name": "read", "input": input},
        ]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]},
        {"role": "user", "content": "thanks"},
    ]}));
    assert!(!v.to_string().contains("SECRET-THOUGHT"));
    let st = &v["conversationState"];
    let h = st["history"].as_array().unwrap();
    assert_eq!(h.len(), 2);
    assert!(h[0].get("userInputMessage").is_some());
    let a = &h[1]["assistantResponseMessage"];
    assert_eq!(a["content"], "reading");
    assert_eq!(a["toolUses"][0]["toolUseId"], "toolu_1");
    assert_eq!(a["toolUses"][0]["input"], input);
    let cur = &st["currentMessage"]["userInputMessage"];
    let r = &cur["userInputMessageContext"]["toolResults"][0];
    assert_eq!(r["toolUseId"], "toolu_1");
    assert_eq!(r["status"], "success");
    assert_eq!(r["content"][0]["text"], "ok");
    assert_eq!(cur["content"], "thanks");
}

#[test]
fn tools_become_tool_specifications() {
    let schema =
        json!({"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]});
    let v = convert(json!({
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [
            {"name": "find", "description": "Find.", "input_schema": schema},
            {"type": "web_search_20250305", "name": "web_search"},
        ],
    }));
    let tools = &v["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
        ["tools"];
    assert_eq!(tools.as_array().unwrap().len(), 1);
    assert_eq!(tools[0]["toolSpecification"]["name"], "find");
    assert_eq!(tools[0]["toolSpecification"]["inputSchema"]["json"], schema);
}

#[test]
fn round_trips_the_captured_tool_result_shape() {
    let cap: Value = serde_json::from_str(CAPTURED).unwrap();
    let schema = &cap["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
        ["tools"][0]["toolSpecification"]["inputSchema"]["json"];
    let v = convert(json!({
        "messages": [
            {"role": "user", "content": "Read ./hello.txt"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_test_01", "name": "read",
                "input": {"operations": [{"mode": "Line", "path": "./hello.txt"}]}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_test_01",
                "content": [{"type": "text", "text": "pineapple"}]}]},
        ],
        "tools": [{"name": "read", "description": "Read a file.", "input_schema": schema}],
    }));
    let keep = |p: &&String| !p.contains("envState") && !p.contains("reasoningContent");
    let (mut a, mut b) = (BTreeSet::new(), BTreeSet::new());
    paths(&cap, "", &mut a);
    paths(&v, "", &mut b);
    let a: BTreeSet<_> = a.iter().filter(keep).collect();
    let b: BTreeSet<_> = b.iter().filter(keep).collect();
    assert_eq!(a, b);
    assert_eq!(
        v["conversationState"]["currentMessage"]["userInputMessage"]["content"],
        ""
    );
}

#[test]
fn conversation_id_is_stable_and_uuid_shaped() {
    let id = conversation_id_for(7);
    assert_eq!(id, conversation_id_for(7));
    assert_ne!(id, conversation_id_for(8));
    let parts: Vec<_> = id.split('-').map(str::len).collect();
    assert_eq!(parts, [8, 4, 4, 4, 12]);
    assert!(
        id.chars()
            .all(|c| c == '-' || c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
}

#[test]
fn non_json_body_is_a_bridge_error() {
    assert!(to_kiro_request(b"not json", &ctx()).is_err());
    assert!(to_kiro_request(br#"{"model":"x"}"#, &ctx()).is_err());
}

/// `ToolSearch` answers with `tool_reference` blocks only; Kiro has to read which tools loaded.
#[test]
fn tool_reference_names_the_loaded_tool() {
    let v = convert(json!({"messages": [
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": [
            {"type": "tool_reference", "tool_name": "mcp__demo__lookup"},
        ]}]},
    ]}));
    let ctx =
        &v["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"];
    assert_eq!(
        ctx["toolResults"][0]["content"][0]["text"],
        "Tool loaded: mcp__demo__lookup"
    );
}

#[test]
fn leading_assistant_gets_a_user_turn_and_images_are_marked() {
    let v = convert(json!({"messages": [
        {"role": "assistant", "content": "hello"},
        {"role": "user", "content": [{"type": "image", "source": {}}, {"type": "tool_result",
            "tool_use_id": "t", "is_error": true, "content": "boom"}]},
    ]}));
    let h = v["conversationState"]["history"].as_array().unwrap();
    assert_eq!(h.len(), 2);
    assert_eq!(h[0]["userInputMessage"]["content"], "");
    assert_eq!(
        h[1]["assistantResponseMessage"]["messageId"]
            .as_str()
            .unwrap()
            .len(),
        36
    );
    let cur = &v["conversationState"]["currentMessage"]["userInputMessage"];
    assert_eq!(cur["content"], "[image omitted]");
    assert_eq!(
        cur["userInputMessageContext"]["toolResults"][0]["status"],
        "error"
    );
}

#[test]
fn input_token_estimate_errs_high() {
    assert_eq!(estimate_input_tokens(300), 100);
}

/// Kiro answers 400 "Improperly formed request." to a `toolUses` entry whose input is missing or
/// null, so every non-object input goes out as `{}`.
#[test]
fn tool_use_without_object_input_sends_empty_object() {
    let v = convert(json!({"messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "a"},
            {"type": "tool_use", "id": "toolu_2", "name": "b", "input": null},
            {"type": "tool_use", "id": "toolu_3", "name": "c", "input": "x"},
        ]},
        {"role": "user", "content": "next"},
    ]}));
    let uses = &v["conversationState"]["history"][1]["assistantResponseMessage"]["toolUses"];
    for i in 0..3 {
        assert_eq!(uses[i]["input"], json!({}), "{uses}");
    }
}

/// Kiro answers 400 "...toolSpec.inputSchema is empty." to a tool with no schema.
#[test]
fn tool_without_input_schema_sends_object_schema() {
    let v = convert(json!({
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"name": "bare", "description": "No schema."}],
    }));
    let tools = &v["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
        ["tools"];
    assert_eq!(
        tools[0]["toolSpecification"]["inputSchema"]["json"],
        json!({"type": "object"})
    );
}

/// The incident shape of a request reports its turns and tools but none of its content: every
/// text, tool input, tool result, the ARN and the conversation id carry a marker, and no marker
/// survives into the shape.
#[test]
fn request_shape_reports_shapes_and_no_content() {
    let kiro = convert(json!({
        "model": "claude-opus-4-5",
        "system": "MARK-SYSTEM",
        "tools": [
            { "name": "Read", "description": "MARK-DESC", "input_schema": { "type": "object", "properties": { "MARK-PROP": {} } } },
            { "name": "Bash" },
        ],
        "messages": [
            { "role": "user", "content": "MARK-USER-1" },
            { "role": "assistant", "content": [
                { "type": "text", "text": "MARK-ASSISTANT" },
                { "type": "tool_use", "id": "toolu_MARK-ID", "name": "Read", "input": { "path": "MARK-INPUT" } },
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_MARK-ID", "content": "MARK-RESULT" },
                { "type": "text", "text": "MARK-USER-2" },
            ] },
        ],
    }));
    let shape = request_shape(&kiro);
    let text = shape.to_string();
    for marker in [
        "MARK",
        ARN,
        "00000000-0000-4000-8000-000000000001",
        "TESTPROFILE",
    ] {
        assert!(!text.contains(marker), "{marker} leaked into {text}");
    }
    assert_eq!(shape["model_id"], "claude-sonnet-4.6");
    assert_eq!(shape["history_turns"], 2);
    let history = shape["history"].as_array().expect("history");
    assert_eq!(history[0]["role"], "user");
    assert_eq!(history[0]["text_len"], "MARK-SYSTEM\nMARK-USER-1".len());
    assert_eq!(history[1]["role"], "assistant");
    assert_eq!(
        history[1]["tool_uses"],
        json!([{ "has_object_input": true }])
    );
    let current = &shape["current"];
    assert_eq!(current["text_len"], "MARK-USER-2".len());
    assert_eq!(
        current["tool_results"],
        json!([{ "content_len": "MARK-RESULT".len() }])
    );
    assert_eq!(
        current["tools"],
        json!([{ "name": "Read", "has_schema": true }, { "name": "Bash", "has_schema": true }])
    );
}

fn convert_responses(body: Value) -> Value {
    let out = kiro_bridge::request::to_responses_request(body.to_string().as_bytes(), &ctx())
        .expect("converts");
    serde_json::from_slice(&out).expect("json out")
}

#[test]
fn responses_request_carries_the_captured_top_level_shape() {
    let v = convert_responses(json!({
        "system": "S",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"name": "bash", "description": "d", "input_schema": {"type": "object"}}],
    }));
    assert_eq!(v["model"], "claude-sonnet-4.6");
    assert_eq!(v["stream"], true);
    assert_eq!(v["origin"], "KIRO_CLI");
    assert_eq!(v["profileArn"], ARN);
    assert_eq!(v["metadata"]["kiro:conversation_id"], ctx().conversation_id);
    assert_eq!(v["input"][0]["role"], "user");
    assert!(v["input"][0]["content"].as_str().unwrap().starts_with('S'));
    assert_eq!(v["tools"][0]["type"], "function");
    assert_eq!(v["tools"][0]["name"], "bash");
    assert_eq!(v["tools"][0]["parameters"]["type"], "object");
    assert!(v.get("conversationState").is_none());
}

#[test]
fn responses_request_turns_tool_calls_and_results_into_items() {
    let v = convert_responses(json!({"messages": [
        {"role": "user", "content": "run it"},
        {"role": "assistant", "content": [
            {"type": "text", "text": "ok"},
            {"type": "tool_use", "id": "toolu_1", "name": "bash", "input": {"command": "ls"}},
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "out"},
        ]},
    ]}));
    let kinds: Vec<_> = v["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            i["type"]
                .as_str()
                .or_else(|| i["role"].as_str())
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        kinds,
        ["user", "assistant", "function_call", "function_call_output"]
    );
    let call = &v["input"][2];
    assert_eq!(call["call_id"], "toolu_1");
    assert_eq!(call["name"], "bash");
    // `arguments` is a JSON string, as the captured kiro-cli request sends it.
    assert_eq!(
        serde_json::from_str::<Value>(call["arguments"].as_str().unwrap()).unwrap(),
        json!({"command": "ls"})
    );
    assert_eq!(v["input"][3]["call_id"], "toolu_1");
    assert_eq!(v["input"][3]["output"], "out");
}

#[test]
fn responses_request_rejects_a_body_without_messages() {
    assert!(kiro_bridge::request::to_responses_request(b"{}", &ctx()).is_err());
}

#[test]
fn responses_request_drops_server_tools_and_omits_images() {
    let v = convert_responses(json!({
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "look"},
            {"type": "image", "source": {"type": "base64", "data": "AAAA"}},
        ]}],
        "tools": [
            {"name": "bash", "input_schema": {"type": "object"}},
            {"type": "web_search_20250305", "name": "web_search"},
        ],
    }));
    assert_eq!(v["tools"].as_array().unwrap().len(), 1);
    assert_eq!(v["input"][0]["content"], "look\n[image omitted]");
}

#[test]
fn responses_request_shape_reports_shapes_and_no_content() {
    let v = convert_responses(json!({
        "system": "secret system",
        "messages": [
            {"role": "user", "content": "secret prompt"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "bash", "input": {"command": "secret"}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "secret out"},
            ]},
        ],
        "tools": [{"name": "bash", "input_schema": {"type": "object"}}],
    }));
    let shape = request_shape(&v).to_string();
    assert!(!shape.contains("secret"), "{shape}");
    assert!(!shape.contains(ARN), "{shape}");
    assert!(shape.contains("function_call_output"), "{shape}");
    assert!(shape.contains("bash"), "{shape}");
}
