//! Kiro out-of-credits (402) and throttling (429): which account is held, for how long, and
//! where the conversation goes next; and the containment for a moved conversation the new
//! account refuses. Every value is a fixture; no ARN, account or token is real.

use super::*;
use crate::base::provider::KIRO_CHAT_TARGET;
use std::collections::{HashMap, VecDeque};

const ARNS: [&str; 3] = [
    "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE",
    "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE2",
    "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE3",
];

/// One scripted upstream answer: status, extra headers, body.
type Answer = (u16, Vec<(&'static str, &'static str)>, &'static str);

/// What the Kiro stub answers each bearer, in order, and which bearers it saw. A bearer whose
/// script is spent gets a 200 event stream.
#[derive(Clone, Default)]
struct KiroStub {
    script: Arc<std::sync::Mutex<HashMap<String, VecDeque<Answer>>>>,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

impl KiroStub {
    fn answer(&self, bearer: &str, answer: Answer) {
        self.script
            .lock()
            .unwrap()
            .entry(format!("Bearer {bearer}"))
            .or_default()
            .push_back(answer);
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn serve(&self) -> StubAddr {
        let this = self.clone();
        stub::http(
            Router::new().fallback(axum::routing::any(move |headers: HeaderMap| {
                let this = this.clone();
                async move {
                    let bearer = headers["authorization"].to_str().unwrap().to_string();
                    this.seen
                        .lock()
                        .unwrap()
                        .push(bearer.trim_start_matches("Bearer ").to_string());
                    let next = this
                        .script
                        .lock()
                        .unwrap()
                        .get_mut(&bearer)
                        .and_then(VecDeque::pop_front);
                    let (status, extra, body) = next.unwrap_or_else(|| {
                        (
                            200,
                            vec![("content-type", "application/vnd.amazon.eventstream")],
                            "event-bytes",
                        )
                    });
                    let mut response = Response::new(Body::from(body));
                    *response.status_mut() = StatusCode::from_u16(status).unwrap();
                    for (name, value) in extra {
                        response
                            .headers_mut()
                            .insert(name, HeaderValue::from_static(value));
                    }
                    response
                }
            })),
        )
    }
}

/// `n` Kiro rows (`kiro-access-1`…), in priority order, served from `stub`.
fn kiro_fleet(n: usize, stub: &StubAddr) -> Arc<Manager> {
    let names: Vec<String> = (1..=n).map(|i| format!("kiro{i}@example.com")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let url = stub.url();
    fleet_configured("127.0.0.1:9", &names, |config| {
        for (i, row) in config.accounts.iter_mut().enumerate() {
            row.provider = Provider::Kiro;
            row.access_token = format!("kiro-access-{}", i + 1);
            row.account_uuid = Some(ARNS[i].to_string());
            row.kiro_profile_arn = Some(ARNS[i].to_string());
            row.priority = Some(i as i64 + 1);
        }
        config.kiro_upstream = Some(url);
    })
}

fn chat(conversation: &str) -> String {
    format!(
        r#"{{"conversationState":{{"conversationId":"{conversation}","currentMessage":{{"userInputMessage":{{"content":"hi"}}}}}},"profileArn":"{}"}}"#,
        ARNS[0]
    )
}

/// One Kiro chat turn as kiro-cli sends it through the listener (which attaches `SessionKey`).
async fn turn(manager: &Arc<Manager>, body: &str) -> Response {
    use tower::ServiceExt as _;
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header("content-type", "application/x-amz-json-1.0")
        .header("x-amz-target", KIRO_CHAT_TARGET)
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(ClientAddr(loopback_peer()));
    req.extensions_mut().insert(SessionKey(1));
    app(Arc::clone(manager)).oneshot(req).await.unwrap()
}

/// The affinity key the proxy derives for `body`.
fn key_of(body: &str) -> u64 {
    let parsed =
        crate::records::request_body::RequestBody::parse(Bytes::from(body.to_string()), false);
    stable_session_key(
        &HeaderMap::new(),
        &parsed,
        ProxySecrets {
            api_key: None,
            request_key: None,
        },
        &Method::POST,
        Provider::Kiro,
        "/",
        true,
    )
    .unwrap()
    .0
}

/// When account `idx` is held until, in Unix seconds.
fn held_until(manager: &Manager, idx: usize) -> Option<i64> {
    manager.snapshot(OffsetDateTime::now_utc()).accounts[idx]
        .rate_limited_until
        .map(OffsetDateTime::unix_timestamp)
}

const OUT_OF_CREDITS: Answer = (
    402,
    vec![],
    r#"{"__type":"PaymentRequiredException","message":"out of credits"}"#,
);

#[tokio::test]
async fn kiro_402_holds_until_reported_reset_and_moves() {
    let stub = KiroStub::default();
    let manager = kiro_fleet(2, &stub.serve());
    let reset = OffsetDateTime::now_utc().unix_timestamp() + 10 * 24 * 3600;
    manager.apply_usage(
        0,
        &crate::records::probe::Usage {
            seven_day: Some(crate::records::probe::UsageBucket {
                utilization: Some(0.1),
                reset_at_ms: Some(reset * 1000),
            }),
            ..Default::default()
        },
    );
    let body = chat("conv-402");
    assert_eq!(turn(&manager, &body).await.status(), StatusCode::OK);
    assert_eq!(manager.affinity_pin(key_of(&body)), Some(0));

    stub.answer("kiro-access-1", OUT_OF_CREDITS);
    let response = turn(&manager, &body).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        stub.seen(),
        ["kiro-access-1", "kiro-access-1", "kiro-access-2"]
    );
    assert_eq!(held_until(&manager, 0), Some(reset));
    assert_eq!(
        manager.affinity_pin(key_of(&body)),
        Some(1),
        "the conversation moved"
    );
}

#[tokio::test]
async fn kiro_402_without_reset_holds_one_hour() {
    let stub = KiroStub::default();
    let manager = kiro_fleet(2, &stub.serve());
    stub.answer("kiro-access-1", OUT_OF_CREDITS);
    let before = OffsetDateTime::now_utc().unix_timestamp();
    assert_eq!(turn(&manager, &chat("c")).await.status(), StatusCode::OK);
    assert_eq!(stub.seen(), ["kiro-access-1", "kiro-access-2"]);
    let until = held_until(&manager, 0).expect("held");
    assert!(
        (before + 3600..=before + 3602).contains(&until),
        "{until} vs {before}"
    );
}

/// A throttled account is parked for its `retry-after`, or 60 seconds when it names none, and
/// the turn is served by the next account.
#[tokio::test]
async fn kiro_429_parks_for_retry_after_and_moves() {
    for (retry_after, park) in [(Some("120"), 120), (None, 60)] {
        let stub = KiroStub::default();
        let manager = kiro_fleet(2, &stub.serve());
        stub.answer(
            "kiro-access-1",
            (
                429,
                retry_after
                    .map(|v| ("retry-after", v))
                    .into_iter()
                    .collect(),
                r#"{"__type":"ThrottlingException","message":"slow down"}"#,
            ),
        );
        let before = OffsetDateTime::now_utc().unix_timestamp();
        assert_eq!(turn(&manager, &chat("c")).await.status(), StatusCode::OK);
        assert_eq!(
            stub.seen(),
            ["kiro-access-1", "kiro-access-2"],
            "{retry_after:?}"
        );
        let until = held_until(&manager, 0).expect("parked");
        assert!(
            (before + park..=before + park + 2).contains(&until),
            "{retry_after:?}: {until} vs {before}"
        );
    }
}

#[tokio::test]
async fn kiro_model_capacity_429_is_passed_through_without_move() {
    const BODY: &str = r#"{"__type":"ThrottlingException","message":"busy","reason":"INSUFFICIENT_MODEL_CAPACITY"}"#;
    let stub = KiroStub::default();
    let manager = kiro_fleet(2, &stub.serve());
    stub.answer("kiro-access-1", (429, vec![], BODY));
    let response = turn(&manager, &chat("c")).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body_text(response).await, BODY);
    assert_eq!(stub.seen(), ["kiro-access-1"]);
    assert_eq!(held_until(&manager, 0), None);
}

/// Review focus 4: a conversation moved to another account whose first answer there refuses
/// it (400/403, validation or access denied) gets that refusal back; its pin is dropped and no
/// third account is tried.
#[tokio::test]
async fn kiro_moved_conversation_validation_error_is_returned_and_unpinned() {
    for (status, body) in [
        (
            400,
            r#"{"__type":"ValidationException","message":"Improperly formed request."}"#,
        ),
        (
            403,
            r#"{"__type":"AccessDeniedException","message":"conversation not found"}"#,
        ),
    ] {
        let stub = KiroStub::default();
        let manager = kiro_fleet(3, &stub.serve());
        let conversation = chat("conv-moved");
        assert_eq!(turn(&manager, &conversation).await.status(), StatusCode::OK);
        assert_eq!(manager.affinity_pin(key_of(&conversation)), Some(0));

        stub.answer("kiro-access-1", OUT_OF_CREDITS);
        stub.answer("kiro-access-2", (status, vec![], body));
        let response = turn(&manager, &conversation).await;
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(body_text(response).await, body);
        assert_eq!(
            stub.seen(),
            ["kiro-access-1", "kiro-access-1", "kiro-access-2"],
            "{status}: no third account"
        );
        assert_eq!(
            manager.affinity_pin(key_of(&conversation)),
            None,
            "{status}: unpinned"
        );
    }
}

#[tokio::test]
async fn all_kiro_accounts_held_returns_exhaustion_naming_kiro() {
    let stub = KiroStub::default();
    let manager = kiro_fleet(2, &stub.serve());
    stub.answer("kiro-access-1", OUT_OF_CREDITS);
    stub.answer("kiro-access-2", OUT_OF_CREDITS);
    let response = turn(&manager, &chat("c")).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().contains_key("retry-after"));
    assert_eq!(response.headers()["x-amzn-errortype"], "rate_limit_error");
    let body = body_text(response).await;
    assert!(
        body.contains("Kiro") && !body.contains("Codex") && !body.contains("Claude"),
        "{body}"
    );
}
