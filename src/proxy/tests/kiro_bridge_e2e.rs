//! A Claude `/v1/messages` request served by a Kiro row under `kiroServesClaude`: what the
//! Kiro stub receives, and what the client gets back. Every value is a fixture; no ARN,
//! account, token or prompt is real.

use super::*;
use crate::base::provider::KIRO_CHAT_TARGET;
use crate::records::kiro_probe::KiroModel;
use crate::stores::bound_tokens::BoundTokenKind;
use serde_json::Value;
use std::collections::VecDeque;

const SERVING_ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";
const TEXT: &[u8] = include_bytes!("../../../tests/fixtures/kiro/chat_text.bin");

/// One request as the Kiro stub received it.
#[derive(Clone, Debug)]
struct Seen {
    headers: HeaderMap,
    body: Bytes,
}

/// A Kiro origin that answers its script in order, then 200 with the text fixture.
#[derive(Clone, Default)]
struct KiroStub {
    script: Arc<std::sync::Mutex<VecDeque<(u16, &'static str)>>>,
    seen: Arc<std::sync::Mutex<Vec<Seen>>>,
}

impl KiroStub {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn serve(&self) -> StubAddr {
        let this = self.clone();
        stub::http(
            Router::new().fallback(axum::routing::any(move |req: Request| {
                let this = this.clone();
                async move {
                    let headers = req.headers().clone();
                    let body = to_bytes(req.into_body(), MAX_BODY_BYTES).await.unwrap();
                    this.seen.lock().unwrap().push(Seen { headers, body });
                    let next = this.script.lock().unwrap().pop_front();
                    let mut response = match next {
                        Some((status, body)) => {
                            let mut r = Response::new(Body::from(body));
                            *r.status_mut() = StatusCode::from_u16(status).unwrap();
                            r
                        }
                        None => Response::new(Body::from(TEXT)),
                    };
                    response.headers_mut().insert(
                        "content-type",
                        HeaderValue::from_static("application/vnd.amazon.eventstream"),
                    );
                    response
                }
            })),
        )
    }
}

/// A fleet over `rows` (`true` = Kiro, `false` = Anthropic), in priority order, the key `on`.
/// Every Kiro row offers Opus with an input limit of `max_input`.
fn bridge_fleet(
    anthropic: &StubAddr,
    kiro: &StubAddr,
    rows: &[bool],
    on: bool,
    max_input: u64,
) -> Arc<Manager> {
    bridge_fleet_with(anthropic, kiro, rows, on, max_input, |_| {})
}

/// [`bridge_fleet`] with a hook to edit the config after the rows are set up.
fn bridge_fleet_with(
    anthropic: &StubAddr,
    kiro: &StubAddr,
    rows: &[bool],
    on: bool,
    max_input: u64,
    configure: impl FnOnce(&mut Config),
) -> Arc<Manager> {
    let names: Vec<String> = (0..rows.len())
        .map(|i| format!("user{i}@example.com"))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let manager = fleet_configured(anthropic, &names, |config| {
        for (i, &is_kiro) in rows.iter().enumerate() {
            let row = &mut config.accounts[i];
            row.priority = Some(i as i64);
            if is_kiro {
                row.provider = Provider::Kiro;
                row.access_token = format!("kiro-access-{}", i + 1);
                row.account_uuid = Some(SERVING_ARN.to_string());
                row.kiro_profile_arn = Some(SERVING_ARN.to_string());
                // These tests exercise the legacy `GenerateAssistantResponse` wire, so the rows
                // start out knowing it; `kiro_bridge_api.rs` covers the `CreateResponse` default.
                row.kiro_api = Some(config::KiroApi::Legacy);
            }
        }
        config.kiro_upstream = Some(kiro.url());
        config.kiro_serves_claude = on;
        configure(config);
    });
    for (i, &is_kiro) in rows.iter().enumerate() {
        if is_kiro {
            manager.set_kiro_models_for_test(
                i,
                vec![KiroModel {
                    id: "claude-opus-4.5".to_string(),
                    max_input_tokens: max_input,
                }],
            );
        }
    }
    manager
}

fn claude_body(stream: bool) -> String {
    serde_json::json!({
        "model": "claude-opus-4-5-20251101",
        "max_tokens": 64,
        "stream": stream,
        "messages": [{"role": "user", "content": "hello"}],
    })
    .to_string()
}

/// [`claude_body`] carrying a session id, so affinity pins the conversation.
fn session_body(stream: bool) -> String {
    let mut body: Value = serde_json::from_str(&claude_body(stream)).unwrap();
    body["metadata"] = serde_json::json!({"user_id": "sess-kiro-400"});
    body.to_string()
}

async fn post(manager: Arc<Manager>, path: &str, body: &str) -> Response {
    drive_full(
        manager,
        Method::POST,
        path,
        Some(loopback_peer()),
        &[
            ("content-type", "application/json"),
            ("anthropic-version", "2023-06-01"),
        ],
        body,
    )
    .await
}

fn events(sse: &str) -> Vec<Value> {
    sse.split("\n\n")
        .filter_map(|e| e.lines().find_map(|l| l.strip_prefix("data: ")))
        .map(|d| serde_json::from_str(d).unwrap())
        .collect()
}

#[tokio::test]
async fn claude_request_on_kiro_row_gets_anthropic_sse() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = post(manager, "/v1/messages", &claude_body(true)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let ev = events(&body_text(response).await);
    let types: Vec<&str> = ev.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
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
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);
    let seen = stub.seen();
    assert_eq!(seen.len(), 1);
    let got = &seen[0];
    assert_eq!(got.headers["x-amz-target"], KIRO_CHAT_TARGET);
    assert_eq!(got.headers["authorization"], "Bearer kiro-access-1");
    assert!(!got.headers.contains_key("anthropic-version"));
    let sent: Value = serde_json::from_slice(&got.body).unwrap();
    assert_eq!(sent["profileArn"], SERVING_ARN);
    assert_eq!(
        sent["conversationState"]["currentMessage"]["userInputMessage"]["modelId"],
        "claude-opus-4.5"
    );
}

#[tokio::test]
async fn non_streaming_claude_request_gets_json_message() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = post(manager, "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/json");
    let msg: Value = serde_json::from_str(&body_text(response).await).unwrap();
    assert_eq!(msg["type"], "message");
    assert_eq!(msg["model"], "claude-opus-4.5");
    assert_eq!(msg["content"][0]["text"], "Hello world");
    assert_eq!(msg["stop_reason"], "end_turn");
}

#[tokio::test]
async fn kiro_402_rotates_to_anthropic() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    stub.script
        .lock()
        .unwrap()
        .push_back((402, r#"{"message":"out of credits"}"#));
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 200_000);
    let response = post(Arc::clone(&manager), "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 1, "Kiro was tried first");
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
    assert!(
        manager.snapshot(OffsetDateTime::now_utc()).accounts[0]
            .rate_limited_until
            .is_some(),
        "the Kiro row is held for its credits"
    );
}

#[tokio::test]
async fn kiro_429_becomes_anthropic_rate_limit_error() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    stub.script
        .lock()
        .unwrap()
        .push_back((429, r#"{"message":"slow down"}"#));
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = post(manager, "/v1/messages", &claude_body(true)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(stub.seen().len(), 1, "the Kiro row answered the 429");
    let body: Value = serde_json::from_str(&body_text(response).await).unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "rate_limit_error");
}

#[tokio::test]
async fn kiro_capacity_429_is_forwarded_in_anthropic_shape() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    stub.script.lock().unwrap().push_back((
        429,
        r#"{"message":"busy","reason":"INSUFFICIENT_MODEL_CAPACITY"}"#,
    ));
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = post(manager, "/v1/messages", &claude_body(true)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body: Value = serde_json::from_str(&body_text(response).await).unwrap();
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert_eq!(body["error"]["message"], "busy");
}

/// With no other account to rotate to, a bridged 400 still reaches the client in Anthropic's
/// shape, and the session is no longer pinned to the row that refused it.
#[tokio::test]
async fn kiro_400_is_forwarded_as_anthropic_error() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    stub.script.lock().unwrap().push_back((
        400,
        r#"{"message":"bad input","__type":"ValidationException"}"#,
    ));
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = drive_conversation_full(Arc::clone(&manager), &session_body(true)).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_str(&body_text(response).await).unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["message"], "bad input");
    assert_eq!(stub.seen().len(), 1);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);
    assert!(
        manager.affinity_pin_snapshot().is_empty(),
        "the refusing row keeps no pin"
    );
}

/// A bridged 400 leaves one `kiro_bridge_400` record in the incident log: Kiro's body and the
/// shape of what tcr sent, with none of the request's text.
#[tokio::test]
async fn kiro_400_is_recorded_in_the_incident_log() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    stub.script.lock().unwrap().push_back((
        400,
        r#"{"message":"bad input","__type":"ValidationException"}"#,
    ));
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incidents.jsonl");
    manager.set_incident_log(path.clone());
    let response = drive_conversation_full(Arc::clone(&manager), &session_body(true)).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = std::fs::read_to_string(&path).expect("an incident log");
    let records: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "one record, got {text:?}");
    let record = &records[0];
    assert_eq!(record["kind"], "kiro_bridge_400");
    assert_eq!(record["account_index"], 0);
    assert_eq!(record["account"], "user0@example.com");
    assert_eq!(record["status"], 400);
    assert!(
        record["body"]
            .as_str()
            .unwrap()
            .contains("ValidationException")
    );
    assert_eq!(record["shape"]["model_id"], "claude-opus-4.5");
    assert!(record["shape"]["current"]["text_len"].as_u64().unwrap() > 0);
    assert!(
        !text.contains(SERVING_ARN),
        "the profile ARN leaked: {text}"
    );
}

/// A bridged 400 is most likely a shape tcr's conversion got wrong, so the turn moves to
/// Anthropic, and the session's next turn does not go back to the Kiro row.
#[tokio::test]
async fn kiro_400_rotates_to_anthropic_and_unpins() {
    let (anthropic, anthropic_hits) =
        spawn_counted_upstream(vec![Some(raw_200()), Some(raw_200())]).await;
    let stub = KiroStub::default();
    stub.script.lock().unwrap().push_back((
        400,
        r#"{"message":"bad input","__type":"ValidationException"}"#,
    ));
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 200_000);
    let first = drive_conversation_full(Arc::clone(&manager), &session_body(false)).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 1, "Kiro was tried first");
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
    let second = drive_conversation_full(Arc::clone(&manager), &session_body(false)).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(
        stub.seen().len(),
        1,
        "the next turn does not go back to Kiro"
    );
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn oversize_request_skips_kiro() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 10);
    let response = post(manager, "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 0);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
}

/// A server tool (here web search) runs on Anthropic's side; Kiro would answer without it.
#[tokio::test]
async fn server_tool_request_never_bridged() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 200_000);
    let mut body: Value = serde_json::from_str(&claude_body(false)).unwrap();
    body["tools"] = serde_json::json!([
        {"name": "Read", "input_schema": {"type": "object"}},
        {"type": "web_search_20250305", "name": "web_search", "max_uses": 8},
    ]);
    let response = post(manager, "/v1/messages", &body.to_string()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 0);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
}

/// A thread continuation carries only the new messages, and often no tools: the rest is state on
/// Anthropic's side. Kiro must never see it; the client gets the 404 that makes it resend the
/// whole conversation, which Kiro then serves.
#[tokio::test]
async fn thread_continuation_is_refused_so_the_client_replays() {
    let (anthropic, _) = spawn_counted_upstream(vec![]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let mut body: Value = serde_json::from_str(&claude_body(false)).unwrap();
    body["thread"] = serde_json::json!({"type": "continue", "previous_message_id": "msg_fake_1"});
    let response = post(Arc::clone(&manager), "/v1/messages", &body.to_string()).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let error: Value = serde_json::from_str(&body_text(response).await).unwrap();
    assert_eq!(error["error"]["type"], "not_found_error");
    assert_eq!(error["error"]["details"]["error_code"], "thread_not_found");
    assert_eq!(stub.seen().len(), 0);

    body["thread"] = serde_json::json!({"type": "create"});
    let response = post(manager, "/v1/messages", &body.to_string()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 1);
    // Claude Code continues a thread only from a `msg_` id, and Kiro keeps no thread.
    let message: Value = serde_json::from_str(&body_text(response).await).unwrap();
    assert!(!message["id"].as_str().unwrap().starts_with("msg_"));
}

/// A Claude account at its daily spending limit hands new conversations to a Kiro row that can
/// bridge them. While a held Kiro row can still come back, the answer is a 429 to wait on, not the
/// limit's final 402.
#[tokio::test]
async fn a_kiro_row_serves_when_the_claude_account_is_at_its_spending_limit() {
    let priced = stub::reply(
        "200 OK",
        "application/json",
        r#"{"usage":{"input_tokens":1000000,"output_tokens":0}}"#,
    );
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(priced)]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet_with(&anthropic, &kiro, &[false, true], true, 200_000, |config| {
        config.spend_limits = config::SpendLimits {
            account_daily_usd: Some(config::DailyUsd::try_from(1.0).expect("a valid limit")),
            ..config::SpendLimits::default()
        }
        .into();
    });
    // A model tcr has a price for: an unpriced turn never counts toward a limit.
    let body = claude_body(false).replace("claude-opus-4-5-20251101", "claude-opus-4-8");
    let turn = || post(Arc::clone(&manager), "/v1/messages", &body);

    assert_eq!(turn().await.status(), StatusCode::OK);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1, "the control");
    assert_eq!(turn().await.status(), StatusCode::OK);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
    assert_eq!(stub.seen().len(), 1);

    manager.mark_rate_limited(1, 3_600);
    assert_eq!(turn().await.status(), StatusCode::TOO_MANY_REQUESTS);
}

fn safeguards_body() -> String {
    let mut body: Value = serde_json::from_str(&claude_body(false)).unwrap();
    body["safeguards"] = serde_json::json!({});
    body.to_string()
}

/// Auto mode's `safeguards` request is answered only by Anthropic, so a turn carrying it goes
/// there while an Anthropic account is left, even though the Kiro row is ahead in priority.
#[tokio::test]
async fn safeguards_request_prefers_anthropic() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 200_000);
    let response = post(manager, "/v1/messages", &safeguards_body()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 0);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
}

/// With every Anthropic account out, the same turn is bridged to Kiro rather than refused.
#[tokio::test]
async fn safeguards_request_falls_back_to_kiro_when_anthropic_is_exhausted() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 200_000);
    manager.mark_rate_limited(1, 600);
    let response = post(Arc::clone(&manager), "/v1/messages", &safeguards_body()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 1);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);

    // A fleet with no Anthropic row at all bridges it too, never the "cannot bridge" 400.
    let only_kiro = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = post(only_kiro, "/v1/messages", &safeguards_body()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 2);
}

#[tokio::test]
async fn count_tokens_never_bridged() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 200_000);
    let response = post(manager, "/v1/messages/count_tokens", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 0);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn key_off_is_byte_identical() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], false, 200_000);
    let (status, body) = drive(
        manager,
        Method::POST,
        "/v1/messages",
        Some(loopback_peer()),
        &[("content-type", "application/json")],
        &claude_body(false),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        &body[..],
        br#"{"usage":{"input_tokens":1,"output_tokens":1}}"#
    );
    assert_eq!(stub.seen().len(), 0);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
}

/// A bridged 2xx leaves the history's binding where it was: a Kiro row mints nothing and cannot
/// read signed thinking, so re-binding to it would lose the steer back to the signer.
#[tokio::test]
async fn bridged_reply_leaves_bound_owner_unchanged() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true, false], true, 200_000);
    // Cold, so the signer does not hold the turn and the pick (Kiro first) serves it.
    let two_hours_ago = crate::now_ms() - 2 * 60 * 60 * 1000;
    manager.record_bound_tokens(
        &[(BoundTokenKind::ThinkingSignature, "sig_bridge".to_string())],
        1,
        two_hours_ago,
    );
    let body = thinking_turn_body_for("claude-opus-5-5", "sess-bridge", &["sig_bridge"]);
    let response = post(Arc::clone(&manager), "/v1/messages", &body).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 1, "the Kiro row served the turn");
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        manager
            .bound_token_account(&["sig_bridge".to_string()])
            .map(|(idx, _)| idx),
        Some(1),
        "the history stays bound to the account that signed it"
    );
}

/// A Kiro row with no profile ARN cannot be sent a chat call; the turn goes to Anthropic.
#[tokio::test]
async fn kiro_row_without_arn_is_skipped() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet_with(&anthropic, &kiro, &[true, false], true, 200_000, |config| {
        config.accounts[0].kiro_profile_arn = None;
    });
    let response = post(manager, "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.seen().len(), 0);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
}

/// A streamed bridged turn books the input Kiro reports at the end (`contextUsageEvent`, 1.5% of
/// 200,000 in the fixture), not the 0 its `message_start` carries.
#[tokio::test]
async fn streamed_bridged_turn_books_context_usage_input() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = post(Arc::clone(&manager), "/v1/messages", &claude_body(true)).await;
    assert_eq!(response.status(), StatusCode::OK);
    body_text(response).await;
    // Booked by the tee's detached task, which can finish after the client reads EOF.
    let last_hour = || {
        manager.snapshot(OffsetDateTime::now_utc()).accounts[0]
            .usage
            .as_ref()
            .map_or_default(|usage| usage.last_hour)
    };
    let mut polls = 0u32;
    while last_hour().requests == 0 && polls < 200 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        polls += 1;
    }
    assert_eq!(last_hour().input_tokens, 3000, "polls: {polls}");
}

/// A bridged turn's `request usage` line names the Kiro model that answered beside the requested
/// one, so one line shows which turns Kiro served; nothing else is logged at INFO for it.
#[tokio::test]
async fn bridged_usage_line_names_served_model() {
    let (sink, _guard) = debug_sink();
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    for stream in [true, false] {
        let response = post(Arc::clone(&manager), "/v1/messages", &claude_body(stream)).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_text(response).await;
    }
    let mut log = wait_for_line(&sink, "request usage").await;
    for _ in 0..300 {
        if lines_with(&log, "request usage").len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        log = sink.contents();
    }
    let usage = lines_with(&log, "request usage");
    assert_eq!(usage.len(), 2, "{log}");
    for line in usage {
        assert_eq!(
            field(line, "served_model"),
            Some("\"claude-opus-4.5\""),
            "{line}"
        );
        assert_eq!(
            field(line, "model"),
            Some("\"claude-opus-4-5-20251101\""),
            "{line}"
        );
    }
    let info: Vec<_> = log.lines().filter(|l| l.contains(" INFO ")).collect();
    assert_eq!(info.len(), 2, "one INFO line per turn: {info:#?}");
}

/// The routing document files what a bridged turn observed under the wire that carried it: the
/// Kiro model that answered, and a Kiro error, never under Anthropic.
#[tokio::test]
async fn bridged_observations_are_filed_under_kiro() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    stub.script
        .lock()
        .unwrap()
        .push_back((429, r#"{"message":"slow down"}"#));
    let kiro = stub.serve();
    let manager = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    let response = post(Arc::clone(&manager), "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    manager.clear_rate_limited(0);
    for stream in [true, false] {
        let response = post(Arc::clone(&manager), "/v1/messages", &claude_body(stream)).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_text(response).await;
    }
    let now = crate::now_ms();
    let mut polls = 0u32;
    while manager.routing_observed(Provider::Kiro, now).1.is_empty() && polls < 200 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        polls += 1;
    }
    let (kiro_error, kiro_models) = manager.routing_observed(Provider::Kiro, now);
    let (anthropic_error, anthropic_models) = manager.routing_observed(Provider::Anthropic, now);
    assert!(kiro_error.is_some(), "the Kiro 429");
    assert!(kiro_models.contains("claude-opus-4.5"), "{kiro_models:?}");
    assert_eq!((anthropic_error, anthropic_models.len()), (None, 0));
}

/// A bridged attempt that cannot connect to Kiro never spends the request's one blind carry:
/// the mesh carries only Anthropic's origin, and an Anthropic row is still untried.
#[tokio::test]
async fn kiro_connect_failure_never_offers_a_carry() {
    let (sink, _guard) = debug_sink();
    // The Kiro origin is a refused port, which only a TCP client can dial.
    crate::test_support::stub_upstream::tcp_clients();
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let manager = bridge_fleet_with(&anthropic, &kiro, &[true, false], true, 200_000, |config| {
        config.kiro_upstream = Some("http://127.0.0.1:1".to_string());
    });
    let response = post(manager, "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 1);
    let log = sink.contents();
    assert!(lines_with(&log, "no peer was asked").is_empty(), "{log}");
}

/// A fleet with Kiro rows and no Claude row answers a request no Kiro row can bridge with a 400
/// that says so, never "All 0 accounts exhausted" as a 429 Claude Code would retry. Key off keeps
/// the 429.
#[tokio::test]
async fn kiro_only_fleet_refuses_what_it_cannot_bridge() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    let tiny = bridge_fleet(&anthropic, &kiro, &[true], true, 10);
    let roomy = bridge_fleet(&anthropic, &kiro, &[true], true, 200_000);
    for (manager, path) in [(tiny, "/v1/messages"), (roomy, "/v1/messages/count_tokens")] {
        let response = post(manager, path, &claude_body(false)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        assert!(response.headers().get("retry-after").is_none(), "{path}");
        let body: Value = serde_json::from_str(&body_text(response).await).unwrap();
        assert_eq!(body["error"]["type"], "invalid_request_error", "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("No Claude account is configured in tcr; Kiro accounts serve only"),
            "{body}"
        );
    }
    let off = bridge_fleet(&anthropic, &kiro, &[true], false, 200_000);
    let response = post(off, "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS, "key off");
    assert_eq!(stub.seen().len(), 0);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);
}

/// An exhausted 429 for a Claude request counts Anthropic accounts AND any Kiro accounts that
/// could have bridged it, so the message tells the operator how many accounts were actually tried.
/// Without this, a fleet of 2 Claude + 1 Kiro (with `kiroServesClaude` on) would say
/// "All 2 accounts exhausted" when all 3 were attempted.
#[tokio::test]
async fn exhausted_counts_bridging_kiro_accounts() {
    let anthropic = spawn_scripted_upstream(vec![]).await;
    let stub = KiroStub::default();
    let kiro = stub.serve();
    // 2 Anthropic rows + 1 Kiro row, key on, big enough input limit to bridge.
    let manager = bridge_fleet_with(
        &anthropic,
        &kiro,
        &[false, false, true],
        true,
        200_000,
        |c| {
            c.extra
                .insert("revalidationServe".to_string(), serde_json::json!(false));
        },
    );
    // Hold all three out.
    manager.mark_rate_limited(0, 600);
    manager.mark_rate_limited(1, 600);
    manager.mark_rate_limited(2, 600);
    let response = post(manager, "/v1/messages", &claude_body(false)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = body_text(response).await;
    assert!(
        body.contains("All 3 accounts exhausted"),
        "expected 3 (2 Anthropic + 1 bridging Kiro), got: {body}"
    );
}
