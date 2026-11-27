//! Kiro on the wire: which host each target goes to, and the bearer and `profileArn` swap.
//! Every value is a fixture; no ARN, account or token is real.

use super::*;
use crate::base::provider::{KIRO_CHAT_TARGET, KIRO_TELEMETRY_TARGET, kiro_arn_region, kiro_host};
use kiro::{swap_profile_arn_in_body, swap_profile_arn_in_query};

const SERVING_ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";
const CLIENT_ARN: &str = "arn:aws:codewhisperer:eu-central-1:222222222222:profile/CLIENTPROF";

#[test]
fn kiro_host_routes_each_target_family() {
    assert_eq!(
        kiro_host(KIRO_CHAT_TARGET, "us-east-1"),
        "runtime.us-east-1.kiro.dev"
    );
    assert_eq!(
        kiro_host(KIRO_TELEMETRY_TARGET, "eu-central-1"),
        "q.eu-central-1.amazonaws.com"
    );
    for target in [
        "AmazonCodeWhispererService.ListAvailableModels",
        "KiroControlPlaneBearerService.GetUsageLimits",
    ] {
        assert_eq!(
            kiro_host(target, "us-east-1"),
            "management.us-east-1.kiro.dev"
        );
    }
    assert_eq!(kiro_arn_region(SERVING_ARN), Some("us-east-1"));
    // A region is spliced into a host, so one that could name another host is refused.
    for arn in [
        "arn:aws:codewhisperer:evil.example.com/x:1:profile/P",
        "arn:aws:codewhisperer::1:profile/P",
        "not-an-arn",
    ] {
        assert_eq!(kiro_arn_region(arn), None, "{arn}");
    }
}

#[test]
fn swap_profile_arn_changes_only_that_value() {
    let input = format!(
        r#"{{"conversationState":{{"chatTriggerType":"MANUAL","profileArn":"nested-stays","currentMessage":{{"userInputMessage":{{"content":"hi é"}}}}}}, "profileArn" : "{CLIENT_ARN}","x":[1, 2]}}"#
    );
    let out = swap_profile_arn_in_body(&Bytes::from(input.clone()), SERVING_ARN);
    assert_eq!(
        String::from_utf8(out.to_vec()).unwrap(),
        input.replace(CLIENT_ARN, SERVING_ARN),
        "only the top-level ARN's bytes change; spacing, escapes and the nested key stay"
    );
}

/// Review focus 3: a body with no top-level `profileArn` string, or that is not JSON at all, is
/// forwarded byte for byte.
#[test]
fn kiro_body_without_profile_arn_is_forwarded_unchanged() {
    for body in [
        br#"{"conversationState":{"profileArn":"nested"}}"#.to_vec(),
        br#"{"profileArn":null}"#.to_vec(),
        br#"["profileArn","x"]"#.to_vec(),
        b"\x00\x01binary\xff".to_vec(),
        b"".to_vec(),
    ] {
        let body = Bytes::from(body);
        assert_eq!(swap_profile_arn_in_body(&body, SERVING_ARN), body);
    }
}

#[test]
fn swap_profile_arn_in_query_keeps_other_params() {
    assert_eq!(
        swap_profile_arn_in_query(
            "origin=AI_EDITOR&profileArn=arn%3Aold&nextToken=a%2Bb&flag",
            SERVING_ARN
        ),
        "origin=AI_EDITOR&profileArn=arn%3Aaws%3Acodewhisperer%3Aus-east-1%3A111111111111%3Aprofile%2FTESTPROFILE&nextToken=a%2Bb&flag"
    );
    assert_eq!(swap_profile_arn_in_query("a=1", SERVING_ARN), "a=1");
}

/// One request as the Kiro stub received it.
#[derive(Clone, Debug)]
struct Seen {
    uri: String,
    headers: HeaderMap,
    body: Bytes,
}

/// A Kiro origin that records every request and answers 200 with a fixed event-stream body.
fn kiro_origin(seen: Arc<std::sync::Mutex<Vec<Seen>>>) -> StubAddr {
    let app = Router::new().fallback(axum::routing::any(move |req: Request| {
        let seen = Arc::clone(&seen);
        async move {
            let uri = req.uri().to_string();
            let headers = req.headers().clone();
            let body = to_bytes(req.into_body(), MAX_BODY_BYTES).await.unwrap();
            seen.lock().unwrap().push(Seen { uri, headers, body });
            (
                [("content-type", "application/vnd.amazon.eventstream")],
                &b"\x00\x00\x00\x10event-bytes"[..],
            )
        }
    }));
    stub::http(app)
}

/// The boot path: a Kiro row loaded from the config carries its ARN into the row the proxy
/// serves from, and its call goes to `kiroUpstream` with that row's bearer and ARN, never to
/// the Anthropic upstream.
#[tokio::test]
async fn kiro_row_from_config_is_served_with_its_bearer_and_arn() {
    let (anthropic, anthropic_hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kiro = kiro_origin(Arc::clone(&seen));
    let manager = fleet_configured(anthropic, &["alice@example.com"], |config| {
        let row = &mut config.accounts[0];
        row.provider = Provider::Kiro;
        row.access_token = "kiro-access-1".to_string();
        row.account_uuid = Some(SERVING_ARN.to_string());
        row.kiro_profile_arn = Some(SERVING_ARN.to_string());
        config.kiro_upstream = Some(kiro.url());
    });
    let body = format!(r#"{{"conversationState":{{}},"profileArn":"{CLIENT_ARN}"}}"#);
    let (status, answer) = drive(
        manager,
        Method::POST,
        "/?profileArn=arn%3Aclient",
        Some(loopback_peer()),
        &[
            ("authorization", "Bearer client-own"),
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", KIRO_CHAT_TARGET),
            ("amz-sdk-invocation-id", "inv-1"),
        ],
        &body,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    assert_eq!(&answer[..], b"\x00\x00\x00\x10event-bytes");
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 0);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let got = &seen[0];
    assert_eq!(got.headers["authorization"], "Bearer kiro-access-1");
    assert_eq!(got.headers["x-amz-target"], KIRO_CHAT_TARGET);
    assert_eq!(got.headers["amz-sdk-invocation-id"], "inv-1");
    assert_eq!(
        String::from_utf8_lossy(&got.body),
        body.replace(CLIENT_ARN, SERVING_ARN)
    );
    assert!(
        got.uri.ends_with(
            "?profileArn=arn%3Aaws%3Acodewhisperer%3Aus-east-1%3A111111111111%3Aprofile%2FTESTPROFILE"
        ),
        "{}",
        got.uri
    );
}

/// A Kiro chat answers in an AWS event stream, binary-framed, which is not SSE: it is relayed
/// as it arrives, so the client reads the first frame while the upstream is still sending.
#[tokio::test]
async fn kiro_event_stream_is_relayed_as_it_arrives() {
    use futures::StreamExt as _;
    const FIRST: &[u8] = b"\x00\x00\x00\x10\x00\x00\x00\x00first-frame";
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::clone(&release);
    let app = Router::new().fallback(axum::routing::any(move || {
        let gate = Arc::clone(&gate);
        async move {
            let frames =
                futures::stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(FIRST)) })
                    .chain(futures::stream::once(async move {
                        gate.notified().await;
                        Ok(Bytes::from_static(b"rest"))
                    }));
            (
                [("content-type", "application/vnd.amazon.eventstream")],
                Body::from_stream(frames),
            )
        }
    }));
    let kiro = stub::http(app);
    let (anthropic, _) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let manager = fleet_configured(anthropic, &["alice@example.com"], |config| {
        let row = &mut config.accounts[0];
        row.provider = Provider::Kiro;
        row.access_token = "kiro-access-1".to_string();
        row.kiro_profile_arn = Some(SERVING_ARN.to_string());
        config.kiro_upstream = Some(kiro.url());
    });
    let first = tokio::time::timeout(Duration::from_secs(5), async {
        let response = drive_full(
            manager,
            Method::POST,
            "/",
            Some(loopback_peer()),
            &[("x-amz-target", KIRO_CHAT_TARGET)],
            "{}",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let first = body.next().await.unwrap().unwrap();
        (first, body)
    })
    .await;
    let (first, mut body) =
        first.expect("the first frame must reach the client before the upstream finishes");
    assert_eq!(&first[..], FIRST);
    release.notify_one();
    assert_eq!(&body.next().await.unwrap().unwrap()[..], b"rest");
}

/// `stable_session_key` for a Kiro request carrying `body`, with no key or user id to fall to.
fn kiro_key(body: &str) -> Option<(u64, SessionKind)> {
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
}

fn chat_in(conversation: &str, message: &str) -> String {
    format!(
        r#"{{"conversationState":{{"conversationId":"{conversation}","currentMessage":{{"userInputMessage":{{"content":"{message}"}}}}}},"profileArn":"{CLIENT_ARN}"}}"#
    )
}

#[test]
fn kiro_turns_of_one_conversation_share_a_key() {
    let first = kiro_key(&chat_in("conv-1", "hello")).expect("a conversation id keys");
    let later = kiro_key(&chat_in("conv-1", "and then?")).unwrap();
    assert_eq!(first, later);
    assert!(matches!(first.1, SessionKind::Stable));
}

#[test]
fn kiro_conversations_get_distinct_keys() {
    assert_ne!(
        kiro_key(&chat_in("conv-1", "hi")).unwrap().0,
        kiro_key(&chat_in("conv-2", "hi")).unwrap().0
    );
}

#[test]
fn kiro_control_call_without_conversation_falls_through() {
    for body in [
        r#"{"profileArn":"x"}"#,
        r#"{"conversationState":{}}"#,
        r#"{"conversationState":{"conversationId":""}}"#,
        "not json",
    ] {
        assert_eq!(kiro_key(body), None, "{body}");
    }
}
