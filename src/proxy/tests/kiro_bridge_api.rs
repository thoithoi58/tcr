//! Which Kiro chat API a bridged Claude turn calls: `CreateResponse` (`POST /v1/responses`) by
//! default, `GenerateAssistantResponse` (`POST /`) for a row that answers only that, and the one
//! extra call it costs to learn which. Every value is a fixture; no ARN, account or token is real.

use super::*;
use crate::base::config::KiroApi;
use crate::base::provider::KIRO_CHAT_TARGET;
use crate::records::kiro_probe::KiroModel;
use serde_json::Value;
use std::collections::VecDeque;

const SERVING_ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";
const LEGACY_TEXT: &[u8] = include_bytes!("../../../tests/fixtures/kiro/chat_text.bin");
const DENIED: &str = r#"{"__type":"com.amazon.kiro.runtimeservice#AccessDeniedException","message":"User is not authorized to make this call."}"#;
/// The same refusal as `/v1/responses` words it (captured 2026-12-04).
const DENIED_RESPONSES: &str = r#"{"error":{"message":"User is not authorized to make this call.","type":"invalid_request","param":null,"code":"access_denied"}}"#;

fn responses_text() -> String {
    let ev = |kind: &str, data: Value| {
        let mut data = data;
        data["type"] = kind.into();
        format!("event: {kind}\ndata: {data}\n\n")
    };
    [
        ev(
            "response.created",
            serde_json::json!({"response":{"id":"resp_1","status":"in_progress"}}),
        ),
        ev(
            "response.output_item.added",
            serde_json::json!({"item":{"type":"message","id":"msg_1","role":"assistant"}}),
        ),
        ev(
            "response.output_text.delta",
            serde_json::json!({"delta":"Hello from responses"}),
        ),
        ev(
            "response.output_item.done",
            serde_json::json!({"item":{"type":"message","id":"msg_1"}}),
        ),
        ev(
            "response.completed",
            serde_json::json!({"response":{"status":"completed","usage":{
                "kiro:credits":{"value":0.105,"unit":"credit","unit_plural":"credits"},
                "kiro:context_usage_percentage":1.0}}}),
        ),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat()
}

/// One request as the stub received it.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

/// A Kiro origin that answers each path from its own script, then with 200 in that API's format.
#[derive(Clone, Default)]
struct ApiStub {
    responses: Arc<std::sync::Mutex<VecDeque<(u16, &'static str)>>>,
    legacy: Arc<std::sync::Mutex<VecDeque<(u16, &'static str)>>>,
    seen: Arc<std::sync::Mutex<Vec<Seen>>>,
}

impl ApiStub {
    fn script(&self, responses: &[(u16, &'static str)], legacy: &[(u16, &'static str)]) {
        self.responses.lock().unwrap().extend(responses);
        self.legacy.lock().unwrap().extend(legacy);
    }

    fn paths(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.path.clone())
            .collect()
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn serve(&self) -> StubAddr {
        let this = self.clone();
        stub::http(
            Router::new().fallback(axum::routing::any(move |req: Request| {
                let this = this.clone();
                async move {
                    let path = req.uri().path().to_string();
                    let headers = req.headers().clone();
                    let body = to_bytes(req.into_body(), MAX_BODY_BYTES).await.unwrap();
                    this.seen.lock().unwrap().push(Seen {
                        path: path.clone(),
                        headers,
                        body,
                    });
                    let responses = path == "/v1/responses";
                    let next = if responses {
                        this.responses.lock().unwrap().pop_front()
                    } else {
                        this.legacy.lock().unwrap().pop_front()
                    };
                    let (status, body, content_type) = match next {
                        Some((status, body)) => {
                            (status, Body::from(body), "application/x-amz-json-1.0")
                        }
                        None if responses => {
                            (200, Body::from(responses_text()), "text/event-stream")
                        }
                        None => (
                            200,
                            Body::from(LEGACY_TEXT),
                            "application/vnd.amazon.eventstream",
                        ),
                    };
                    let mut response = Response::new(body);
                    *response.status_mut() = StatusCode::from_u16(status).unwrap();
                    response
                        .headers_mut()
                        .insert("content-type", HeaderValue::from_static(content_type));
                    response
                }
            })),
        )
    }
}

/// One Kiro row (Opus, 200k input), `kiroServesClaude` on, its API `api`.
fn kiro_fleet(anthropic: &StubAddr, kiro: &StubAddr, api: Option<KiroApi>) -> Arc<Manager> {
    let manager = fleet_configured(anthropic, &["user0@example.com"], |config| {
        let row = &mut config.accounts[0];
        row.provider = Provider::Kiro;
        row.access_token = "kiro-access-1".to_string();
        row.account_uuid = Some(SERVING_ARN.to_string());
        row.kiro_profile_arn = Some(SERVING_ARN.to_string());
        row.kiro_api = api;
        config.kiro_upstream = Some(kiro.url());
        config.kiro_serves_claude = true;
    });
    manager.set_kiro_models_for_test(
        0,
        vec![KiroModel {
            id: "claude-opus-4.5".to_string(),
            max_input_tokens: 200_000,
        }],
    );
    manager
}

fn claude_body() -> String {
    serde_json::json!({
        "model": "claude-opus-4-5-20251101",
        "max_tokens": 64,
        "stream": false,
        "messages": [{"role": "user", "content": "hello"}],
    })
    .to_string()
}

async fn post(manager: Arc<Manager>) -> Response {
    drive_full(
        manager,
        Method::POST,
        "/v1/messages",
        Some(loopback_peer()),
        &[
            ("content-type", "application/json"),
            ("anthropic-version", "2023-06-01"),
        ],
        &claude_body(),
    )
    .await
}

/// The learned API is written off the async workers, so it lands a moment after the reply.
async fn learned(manager: &Manager) -> Option<KiroApi> {
    for _ in 0..100 {
        if let Some(api) = manager.kiro_api(0) {
            return Some(api);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    None
}

async fn reply_text(response: Response) -> String {
    let body: Value = serde_json::from_str(&body_text(response).await).unwrap();
    body["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn an_unlearned_row_calls_create_response_and_learns_it() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, None);

    let response = post(Arc::clone(&manager)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(reply_text(response).await, "Hello from responses");
    assert_eq!(stub.paths(), ["/v1/responses"]);
    let got = &stub.seen()[0];
    assert_eq!(got.headers["authorization"], "Bearer kiro-access-1");
    assert_eq!(got.headers["content-type"], "application/json");
    assert_eq!(got.headers["x-amzn-kiro-profile"], SERVING_ARN);
    assert_eq!(got.headers["x-amzn-kiro-origin"], "KIRO_CLI");
    assert!(!got.headers.contains_key("x-amz-target"));
    // Kiro refuses `/v1/responses` from a client that does not name itself as a Kiro client
    // (captured: no user agent, or `tcr/...`, is `access_denied`; `KiroCLI/...` is served).
    let ua = got.headers["user-agent"].to_str().unwrap();
    assert!(ua.starts_with("KiroCLI/"), "{ua}");
    let sent: Value = serde_json::from_slice(&got.body).unwrap();
    assert_eq!(sent["profileArn"], SERVING_ARN);
    assert_eq!(sent["model"], "claude-opus-4.5");
    assert_eq!(sent["input"][0]["content"], "hello");
    assert_eq!(learned(&manager).await, Some(KiroApi::Responses));
}

#[tokio::test]
async fn a_create_response_refusal_falls_back_once_and_learns_legacy() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    stub.script(&[(403, DENIED)], &[]);
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, None);

    let response = post(Arc::clone(&manager)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!reply_text(response).await.is_empty());
    assert_eq!(
        stub.paths(),
        ["/v1/responses", "/"],
        "exactly one extra call"
    );
    let legacy = &stub.seen()[1];
    assert_eq!(legacy.headers["x-amz-target"], KIRO_CHAT_TARGET);
    let sent: Value = serde_json::from_slice(&legacy.body).unwrap();
    assert!(sent["conversationState"].is_object());
    assert_eq!(learned(&manager).await, Some(KiroApi::Legacy));
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);

    // The next turn goes straight to the learned API.
    let response = post(Arc::clone(&manager)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stub.paths(), ["/v1/responses", "/", "/"]);
}

#[tokio::test]
async fn a_learned_legacy_row_never_calls_create_response() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, Some(KiroApi::Legacy));
    for _ in 0..2 {
        assert_eq!(post(Arc::clone(&manager)).await.status(), StatusCode::OK);
    }
    assert_eq!(stub.paths(), ["/", "/"]);
}

#[tokio::test]
async fn a_row_refused_by_both_apis_learns_nothing_and_is_refused() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    stub.script(&[(403, DENIED)], &[(403, DENIED)]);
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, None);

    let response = post(Arc::clone(&manager)).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let text = body_text(response).await;
    assert!(text.contains("Kiro"), "{text}");
    assert!(!text.contains("Re-login to the account"), "{text}");
    assert_eq!(stub.paths(), ["/v1/responses", "/"]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(manager.kiro_api(0), None);
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_learned_row_moved_to_the_other_api_is_relearned() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    stub.script(&[], &[(403, DENIED)]);
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, Some(KiroApi::Legacy));

    let response = post(Arc::clone(&manager)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(reply_text(response).await, "Hello from responses");
    assert_eq!(stub.paths(), ["/", "/v1/responses"]);
    for _ in 0..100 {
        if manager.kiro_api(0) == Some(KiroApi::Responses) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the row did not relearn its API");
}

#[tokio::test]
async fn a_403_that_is_not_access_denied_is_not_retried_on_the_other_api() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    stub.script(&[(403, r#"{"message":"forbidden"}"#)], &[]);
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, None);
    let _ = post(Arc::clone(&manager)).await;
    assert_eq!(stub.paths(), ["/v1/responses"]);
    assert_eq!(manager.kiro_api(0), None);
}

#[tokio::test]
async fn a_429_on_create_response_neither_falls_back_nor_learns() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    stub.script(&[(429, r#"{"message":"Too many requests"}"#); 8], &[]);
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, None);
    let _ = post(Arc::clone(&manager)).await;
    assert!(
        stub.paths().iter().all(|p| p == "/v1/responses"),
        "{:?}",
        stub.paths()
    );
    assert_eq!(manager.kiro_api(0), None);
}

#[tokio::test]
async fn a_responses_style_access_denied_also_falls_back() {
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let stub = ApiStub::default();
    stub.script(&[(403, DENIED_RESPONSES)], &[]);
    let kiro = stub.serve();
    let manager = kiro_fleet(&anthropic, &kiro, None);
    assert_eq!(post(Arc::clone(&manager)).await.status(), StatusCode::OK);
    assert_eq!(stub.paths(), ["/v1/responses", "/"]);
    assert_eq!(learned(&manager).await, Some(KiroApi::Legacy));
}

/// A Claude turn served over `/v1/responses` lands on its wire session as a Kiro session: the
/// credits Kiro reported, and no Anthropic dollar price for a token count Kiro never sent.
#[tokio::test]
async fn a_bridged_turn_books_kiro_credits_on_its_session() {
    for stream in [false, true] {
        let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
        let stub = ApiStub::default();
        let kiro = stub.serve();
        let manager = kiro_fleet(&anthropic, &kiro, Some(KiroApi::Responses));
        let mut body: Value = serde_json::from_str(&claude_body()).unwrap();
        body["stream"] = stream.into();
        body["metadata"] = serde_json::json!({"user_id": r#"{"session_id":"sess-credits"}"#});
        let response = drive_full(
            Arc::clone(&manager),
            Method::POST,
            "/v1/messages",
            Some(loopback_peer()),
            &[
                ("content-type", "application/json"),
                ("anthropic-version", "2023-06-01"),
            ],
            &body.to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        body_text(response).await;
        let row = || {
            manager
                .snapshot(OffsetDateTime::now_utc())
                .wire_sessions
                .into_iter()
                .find(|row| row.session_id == "sess-credits")
        };
        // Booked off the reply path, so it can land a moment after the client reads it.
        for _ in 0..200 {
            if row().is_some_and(|row| row.kiro_credits.is_some()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let row = row().expect("the session");
        assert_eq!(row.provider.as_deref(), Some("kiro"), "stream={stream}");
        assert_eq!(row.kiro_credits, Some(0.105), "stream={stream}");
        assert_eq!(row.cost_usd, 0.0, "stream={stream}");
    }
}
