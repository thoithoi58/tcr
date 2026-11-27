//! A Kiro request is routed as Kiro: it is classified by its `x-amz-target`, never lent over
//! the peer mesh, and never reaches an Anthropic account or the Anthropic upstream.

use super::*;
use crate::base::provider::{KIRO_CHAT_TARGET, KIRO_TELEMETRY_TARGET};
use crate::manager::{RequestClass, classify_request};

#[test]
fn kiro_post_root_is_never_lendable_on_peer_mesh() {
    use crate::peer::serve::{refused_path_kind, serve_is_allowed_for_path};
    assert!(!serve_is_allowed_for_path(Provider::Kiro, "/"));
    assert!(refused_path_kind(Provider::Kiro, "/").contains("Kiro"));
    // The same path is still lendable as the Anthropic request it is without a Kiro target.
    assert!(serve_is_allowed_for_path(Provider::Anthropic, "/"));
}

#[test]
fn kiro_chat_classifies_as_inference_and_telemetry_as_control() {
    assert_eq!(
        classify_request(Provider::Kiro, "/", Some(KIRO_CHAT_TARGET)),
        RequestClass::Inference
    );
    assert_eq!(
        classify_request(Provider::Kiro, "/", Some(KIRO_TELEMETRY_TARGET)),
        RequestClass::ControlPreferred
    );
    assert_eq!(
        classify_request(Provider::Kiro, "/", None),
        RequestClass::ControlPreferred
    );
}

#[test]
fn anthropic_post_root_classification_unchanged() {
    assert_eq!(
        classify_request(Provider::Anthropic, "/", None),
        RequestClass::ControlPreferred
    );
    assert_eq!(
        classify_request(Provider::Anthropic, "/v1/messages", None),
        RequestClass::Inference
    );
    // A chat target on an Anthropic request means nothing: Anthropic inference is the path.
    assert_eq!(
        classify_request(Provider::Anthropic, "/", Some(KIRO_CHAT_TARGET)),
        RequestClass::ControlPreferred
    );
    assert_eq!(
        relay_mode(&Method::POST, "/", Provider::Anthropic, true),
        Some(RelayMode::ClientCredential)
    );
}

/// Every Kiro call is re-credentialed from the pool, so none is relayed on the client's own
/// bearer, which would hand a Kiro token to whatever upstream the relay names.
#[test]
fn kiro_calls_are_never_relayed_on_the_client_credential() {
    for bearer in [false, true] {
        assert_eq!(relay_mode(&Method::POST, "/", Provider::Kiro, bearer), None);
    }
}

/// Through the router: a Kiro chat on a fleet of Anthropic accounts is not sent to the
/// Anthropic upstream, on the client's bearer or on a pooled one.
#[tokio::test]
async fn kiro_request_never_reaches_the_anthropic_upstream() {
    let (upstream, hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let manager = fleet(upstream, &["alice@example.com"]);
    let (status, body) = drive(
        manager,
        Method::POST,
        "/",
        Some(loopback_peer()),
        &[
            ("authorization", "Bearer kiro-access-1"),
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", KIRO_CHAT_TARGET),
        ],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("Kiro") && !body.contains("Codex"), "{body}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

/// A Kiro request that selects a Kiro row sends nothing yet (Task 4 wires its upstream): it is
/// refused by name, never sent with Codex's headers.
#[tokio::test]
async fn kiro_row_is_not_sent_upstream_until_its_upstream_is_wired() {
    let (upstream, hits) = spawn_counted_upstream(vec![Some(raw_200())]).await;
    let manager = fleet_configured(upstream, &["alice@example.com"], |config| {
        config.accounts[0].provider = Provider::Kiro;
    });
    let (status, body) = drive(
        manager,
        Method::POST,
        "/",
        Some(loopback_peer()),
        &[
            ("authorization", "Bearer kiro-access-1"),
            ("x-amz-target", KIRO_CHAT_TARGET),
        ],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("Kiro"), "{body}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

/// A Kiro serve records its own serving account and leaves Codex's where it was.
#[test]
fn kiro_serving_account_does_not_overwrite_codex() {
    let mut current = crate::records::stats::CurrentByProvider::default();
    current.set(Provider::Codex, 1);
    current.set(Provider::Kiro, 2);
    assert_eq!(current.get(Provider::Codex), Some(1));
    assert_eq!(current.get(Provider::Kiro), Some(2));
}
