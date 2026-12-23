//! Anthropic `/v1/messages` request to Kiro chat call, for either of Kiro's two chat APIs. Pure
//! JSON in, JSON out.
//!
//! [`to_kiro_request`] builds the legacy `GenerateAssistantResponse` body; its turn shapes mirror
//! a captured kiro-cli request (`tests/fixtures/kiro/req_tool_result.json`). `envState` is
//! omitted, and an empty user `content` stays empty because Kiro accepts it on tool-result turns.
//!
//! [`to_responses_request`] builds the `CreateResponse` (`POST /v1/responses`) body kiro-cli 3.8
//! sends: OpenAI-Responses `input` items, with Kiro's `origin`, `profileArn` and `metadata` keys.

use axum::body::Bytes;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

/// Stands in for content Kiro has no attachment shape for (kiro-cli cannot send images).
const OMITTED: &str = "[image omitted]";

/// What the caller already knows about the serving account and conversation.
pub(crate) struct BridgeCtx<'a> {
    pub conversation_id: &'a str,
    pub model_id: &'a str,
    pub profile_arn: &'a str,
}

/// The body was not a JSON object with a `messages` array; the caller answers a 400.
#[derive(Debug)]
pub(crate) struct BridgeError;

/// A UUID-shaped id from a hash, the way kiro-cli's ids look.
fn uuid_from(seed: &str) -> String {
    let d = Sha256::digest(seed.as_bytes());
    let h: String = d[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

pub(crate) fn conversation_id_for(session_key: u64) -> String {
    uuid_from(&format!("kiro-bridge:{session_key}"))
}

/// Errs high so a client budgeting on it never under-counts.
pub(crate) const fn estimate_input_tokens(body_len: usize) -> u64 {
    body_len as u64 / 3
}

/// Plain text of a string-or-blocks field; non-text blocks become the omitted marker.
fn flatten_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(bs) => bs
            .iter()
            .map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().unwrap_or("").to_string(),
                // `ToolSearch`'s whole answer; the schema itself arrives in `tools`.
                Some("tool_reference") => {
                    format!("Tool loaded: {}", b["tool_name"].as_str().unwrap_or(""))
                }
                _ => OMITTED.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[derive(Default)]
struct Turn {
    assistant: bool,
    text: Vec<String>,
    tool_results: Vec<Value>,
    tool_uses: Vec<Value>,
}

impl Turn {
    fn content(&self) -> String {
        self.text.join("\n")
    }
}

fn absorb(turn: &mut Turn, content: &Value) {
    let blocks = match content {
        Value::String(s) => {
            turn.text.push(s.clone());
            return;
        }
        Value::Array(bs) => bs,
        _ => return,
    };
    for b in blocks {
        match b["type"].as_str() {
            Some("text") => turn.text.push(b["text"].as_str().unwrap_or("").to_string()),
            Some("image") => turn.text.push(OMITTED.to_string()),
            Some("tool_use") if turn.assistant => turn.tool_uses.push(json!({
                "toolUseId": b["id"],
                "name": b["name"],
                // Kiro 400s a missing or null input ("Improperly formed request.").
                "input": if b["input"].is_object() { b["input"].clone() } else { json!({}) },
            })),
            Some("tool_result") if !turn.assistant => turn.tool_results.push(json!({
                "toolUseId": b["tool_use_id"],
                "content": [{ "text": flatten_text(&b["content"]) }],
                "status": if b["is_error"].as_bool() == Some(true) { "error" } else { "success" },
            })),
            _ => {} // thinking, redacted_thinking and anything unknown
        }
    }
}

/// Alternating turns: same-role neighbours merge, and the conversation starts and ends on a user.
fn turns(messages: &[Value], system: &str) -> Vec<Turn> {
    let mut out: Vec<Turn> = Vec::new();
    for m in messages {
        let assistant = m["role"].as_str() == Some("assistant");
        if out.last().is_none_or(|t| t.assistant != assistant) {
            if out.is_empty() && assistant {
                out.push(Turn::default());
            }
            out.push(Turn {
                assistant,
                ..Turn::default()
            });
        }
        if let Some(t) = out.last_mut() {
            absorb(t, &m["content"]);
        }
    }
    if out.last().is_none_or(|t| t.assistant) {
        out.push(Turn::default());
    }
    if !system.is_empty() {
        out[0].text.insert(0, system.to_string());
    }
    out
}

/// A client tool. Any other `type` is a server tool (web search, the advisor and kin), which runs
/// on Anthropic's side and which Kiro cannot honour.
fn is_custom(tool: &Value) -> bool {
    tool["type"].is_null() || tool["type"] == "custom"
}

/// Whether the body asks for a server tool, so Kiro must not be picked to serve it.
pub(crate) fn has_server_tool(body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Tools {
        #[serde(default)]
        tools: Vec<Value>,
    }
    serde_json::from_slice::<Tools>(body).is_ok_and(|b| !b.tools.iter().all(is_custom))
}

/// Whether the body carries auto mode's `safeguards` request. Only Anthropic answers it: the
/// bridge drops the field and its reply has no `safeguard_results`, so one bridged turn makes
/// Claude Code fall back to its own billed classifier calls for the rest of the session
/// (code.claude.com/docs/en/auto-mode-classifier-billing). Such a turn goes to Kiro only once
/// no Anthropic account is left.
pub(crate) fn has_safeguards(body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Safeguards {
        #[serde(default)]
        safeguards: Option<Value>,
    }
    serde_json::from_slice::<Safeguards>(body).is_ok_and(|b| b.safeguards.is_some())
}

/// Whether the body continues a thread kept on Anthropic's side. It then holds only the new
/// messages, and may leave out `system` and `tools`, so Kiro would answer without the context.
pub(crate) fn continues_thread(body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Threaded {
        #[serde(default)]
        thread: Value,
        #[serde(default)]
        previous_message_id: Value,
    }
    serde_json::from_slice::<Threaded>(body).is_ok_and(|b| {
        b.previous_message_id.is_string() || b.thread["previous_message_id"].is_string()
    })
}

fn tool_specs(tools: &Value) -> Vec<Value> {
    let Some(tools) = tools.as_array() else {
        return Vec::new();
    };
    tools
        .iter()
        .filter(|t| is_custom(t))
        .map(|t| {
            json!({ "toolSpecification": {
                "name": t["name"],
                "description": t["description"].as_str().unwrap_or(""),
                // Kiro 400s a missing schema ("...inputSchema is empty.").
                "inputSchema": { "json": if t["input_schema"].is_object() { t["input_schema"].clone() } else { json!({"type": "object"}) } },
            }})
        })
        .collect()
}

pub(crate) fn to_kiro_request(body: &[u8], ctx: &BridgeCtx<'_>) -> Result<Bytes, BridgeError> {
    let req: Value = serde_json::from_slice(body).map_err(|_| BridgeError)?;
    let messages = req["messages"].as_array().ok_or(BridgeError)?;
    let system = flatten_text(&req["system"]);
    let mut turns = turns(messages, &system);
    let Some(current) = turns.pop() else {
        return Err(BridgeError);
    };

    let user = |t: &Turn, tools: Vec<Value>| {
        let mut ctx_map = Map::new();
        if !t.tool_results.is_empty() {
            ctx_map.insert("toolResults".into(), t.tool_results.clone().into());
        }
        if !tools.is_empty() {
            ctx_map.insert("tools".into(), tools.into());
        }
        let mut m = Map::new();
        m.insert("content".into(), t.content().into());
        if !ctx_map.is_empty() {
            m.insert("userInputMessageContext".into(), ctx_map.into());
        }
        m.insert("origin".into(), "KIRO_CLI".into());
        m.insert("modelId".into(), ctx.model_id.into());
        Value::Object(m)
    };

    let history: Vec<Value> = turns
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if t.assistant {
                let mut m = json!({
                    "messageId": uuid_from(&format!("{}:{i}", ctx.conversation_id)),
                    "content": t.content(),
                });
                if !t.tool_uses.is_empty() {
                    m["toolUses"] = t.tool_uses.clone().into();
                }
                json!({ "assistantResponseMessage": m })
            } else {
                json!({ "userInputMessage": user(t, Vec::new()) })
            }
        })
        .collect();

    let out = json!({
        "conversationState": {
            "conversationId": ctx.conversation_id,
            "history": history,
            "currentMessage": { "userInputMessage": user(&current, tool_specs(&req["tools"])) },
            "chatTriggerType": "MANUAL",
            "agentTaskType": "vibe",
        },
        "profileArn": ctx.profile_arn,
    });
    Ok(Bytes::from(out.to_string()))
}

/// The `metadata` mode kiro-cli 3.8 names on every `CreateResponse` turn.
const AGENT_MODE: &str = "default-v2";

fn responses_tools(tools: &Value) -> Vec<Value> {
    let Some(tools) = tools.as_array() else {
        return Vec::new();
    };
    tools
        .iter()
        .filter(|t| is_custom(t))
        .map(|t| {
            json!({
                "type": "function",
                "name": t["name"],
                "description": t["description"].as_str().unwrap_or(""),
                "parameters": if t["input_schema"].is_object() { t["input_schema"].clone() } else { json!({"type": "object"}) },
            })
        })
        .collect()
}

/// The `input` items of one message, in order: text runs become a `{role, content}` item, a
/// `tool_use` a `function_call` and a `tool_result` a `function_call_output`. Thinking blocks
/// are dropped, as the legacy path drops them.
fn responses_items(message: &Value, out: &mut Vec<Value>) {
    let role = if message["role"].as_str() == Some("assistant") {
        "assistant"
    } else {
        "user"
    };
    let mut text: Vec<String> = Vec::new();
    let flush = |text: &mut Vec<String>, out: &mut Vec<Value>| {
        if !text.is_empty() {
            out.push(json!({ "role": role, "content": text.join("\n") }));
            text.clear();
        }
    };
    let blocks = match &message["content"] {
        Value::String(s) => {
            if !s.is_empty() {
                out.push(json!({ "role": role, "content": s }));
            }
            return;
        }
        Value::Array(bs) => bs,
        _ => return,
    };
    for b in blocks {
        match b["type"].as_str() {
            Some("text") => text.push(b["text"].as_str().unwrap_or("").to_string()),
            Some("image") => text.push(OMITTED.to_string()),
            Some("tool_use") if role == "assistant" => {
                flush(&mut text, out);
                let input = if b["input"].is_object() {
                    b["input"].clone()
                } else {
                    json!({})
                };
                out.push(json!({
                    "type": "function_call",
                    "call_id": b["id"],
                    "name": b["name"],
                    "arguments": input.to_string(),
                }));
            }
            Some("tool_result") if role == "user" => {
                flush(&mut text, out);
                out.push(json!({
                    "type": "function_call_output",
                    "call_id": b["tool_use_id"],
                    "output": flatten_text(&b["content"]),
                }));
            }
            _ => {}
        }
    }
    flush(&mut text, out);
}

/// The `CreateResponse` body for `body`. The system prompt is folded into the first user item,
/// as [`to_kiro_request`] folds it into the first user turn.
pub(crate) fn to_responses_request(body: &[u8], ctx: &BridgeCtx<'_>) -> Result<Bytes, BridgeError> {
    let req: Value = serde_json::from_slice(body).map_err(|_| BridgeError)?;
    let messages = req["messages"].as_array().ok_or(BridgeError)?;
    let mut input: Vec<Value> = Vec::new();
    for m in messages {
        responses_items(m, &mut input);
    }
    let system = flatten_text(&req["system"]);
    if !system.is_empty() {
        match input.first_mut() {
            Some(first) if first["role"] == "user" => {
                let rest = first["content"].as_str().unwrap_or("");
                first["content"] = format!("{system}\n{rest}").into();
            }
            _ => input.insert(0, json!({ "role": "user", "content": system })),
        }
    }
    let mut out = json!({
        "model": ctx.model_id,
        "input": input,
        "stream": true,
        "origin": "KIRO_CLI",
        "profileArn": ctx.profile_arn,
        "metadata": {
            "kiro:agent_mode": AGENT_MODE,
            "kiro:mode_identifier": AGENT_MODE,
            "kiro:conversation_id": ctx.conversation_id,
            "kiro:root_conversation_id": ctx.conversation_id,
            "kiro:agent_continuation_id": uuid_from(&format!("{}:{}", ctx.conversation_id, messages.len())),
        },
    });
    let tools = responses_tools(&req["tools"]);
    if !tools.is_empty() {
        out["tools"] = tools.into();
    }
    Ok(Bytes::from(out.to_string()))
}

/// [`request_shape`] for a `CreateResponse` body: each `input` item's kind and length.
fn responses_shape(body: &Value) -> Value {
    let len = |v: &Value| v.as_str().map_or(0, str::len);
    let items = |v: &Value| v.as_array().cloned().unwrap_or_default();
    json!({
        "api": "responses",
        "model_id": body["model"],
        "input": items(&body["input"]).iter().map(|i| match i["type"].as_str() {
            Some("function_call") => json!({"type": "function_call", "arguments_len": len(&i["arguments"])}),
            Some("function_call_output") => json!({"type": "function_call_output", "output_len": len(&i["output"])}),
            _ => json!({"role": i["role"], "text_len": len(&i["content"])}),
        }).collect::<Vec<_>>(),
        "tools": items(&body["tools"]).iter().map(|t| json!({
            "name": t["name"], "has_schema": t["parameters"].is_object(),
        })).collect::<Vec<_>>(),
    })
}

/// A content-free summary of a converted Kiro request, for the incident log: how many turns,
/// what each holds and how long, never what. No prompt text, tool input or result text, profile
/// ARN or conversation id; tool names are the client's own tool definitions.
pub(crate) fn request_shape(kiro: &Value) -> Value {
    if kiro["input"].is_array() {
        return responses_shape(kiro);
    }
    let len = |v: &Value| v.as_str().map_or(0, str::len);
    let items = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let user = |m: &Value| {
        let ctx = &m["userInputMessageContext"];
        json!({
            "role": "user",
            "text_len": len(&m["content"]),
            "tool_results": items(&ctx["toolResults"]).iter().map(|r| json!({
                "content_len": items(&r["content"]).iter().map(|c| len(&c["text"])).sum::<usize>(),
            })).collect::<Vec<_>>(),
        })
    };
    let state = &kiro["conversationState"];
    let history: Vec<Value> = items(&state["history"])
        .iter()
        .map(|turn| {
            let a = &turn["assistantResponseMessage"];
            if a.is_object() {
                json!({
                    "role": "assistant",
                    "text_len": len(&a["content"]),
                    "tool_uses": items(&a["toolUses"]).iter()
                        .map(|u| json!({ "has_object_input": u["input"].is_object() }))
                        .collect::<Vec<_>>(),
                })
            } else {
                user(&turn["userInputMessage"])
            }
        })
        .collect();
    let message = &state["currentMessage"]["userInputMessage"];
    let mut current = user(message);
    current["tools"] = items(&message["userInputMessageContext"]["tools"])
        .iter()
        .map(|t| {
            let spec = &t["toolSpecification"];
            json!({ "name": spec["name"], "has_schema": spec["inputSchema"]["json"].is_object() })
        })
        .collect::<Vec<_>>()
        .into();
    json!({
        "model_id": message["modelId"],
        "history_turns": history.len(),
        "history": history,
        "current": current,
    })
}
