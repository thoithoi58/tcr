//! Re-credentialing a Kiro call for the pooled account that serves it: the bearer, and the
//! `profileArn` the call names (in its JSON body, or for a query-string call in its query).
//! A kiro-cli request names its own login's profile; the serving account's token is only valid
//! for the serving account's profile, so both are swapped together. Nothing else is touched:
//! the `x-amz-*` and `amz-sdk-*` headers and every other body byte go upstream as they came.

use axum::body::Bytes;
use hyper::header::HeaderMap;
use serde_json::value::RawValue;

/// The body and query key naming the Kiro profile a call is for.
const PROFILE_ARN: &str = "profileArn";

/// The chat body's `conversationState.conversationId`, non-empty: the one identity a Kiro turn
/// carries, so it keys affinity. Borrowed from the body, so an id with a JSON escape reads as
/// absent (shortcut: kiro-cli ids are UUIDs, upgrade if one ever needs unescaping).
pub(crate) fn kiro_conversation_id(
    body: &crate::records::request_body::RequestBody,
) -> Option<&str> {
    #[derive(serde::Deserialize)]
    struct Top<'a> {
        #[serde(borrow, rename = "conversationState")]
        state: Option<State<'a>>,
    }
    #[derive(serde::Deserialize)]
    struct State<'a> {
        #[serde(borrow, rename = "conversationId")]
        id: Option<&'a str>,
    }
    let top: Top = serde_json::from_slice(body.bytes()).ok()?;
    top.state?.id.filter(|id| !id.is_empty())
}

/// The client's headers with its credential replaced by `token`
/// ([`super::build_upstream_headers`]); the AWS protocol headers are kept.
pub(crate) fn build_kiro_upstream_headers(req: &HeaderMap, token: &str) -> HeaderMap {
    super::build_upstream_headers(req, token)
}

/// `body` with the value of its top-level `"profileArn"` string replaced by `arn`, every other
/// byte unchanged. Spliced rather than re-serialised, so `conversationState` (the whole
/// conversation) is forwarded byte for byte. A body that is not a JSON object, or whose
/// `profileArn` is absent or not a string, is returned unchanged.
pub(crate) fn swap_profile_arn_in_body(body: &Bytes, arn: &str) -> Bytes {
    let Ok(top) = serde_json::from_slice::<std::collections::HashMap<String, &RawValue>>(body)
    else {
        return body.clone();
    };
    let Some(value) = top.get(PROFILE_ARN).map(|raw| raw.get()) else {
        return body.clone();
    };
    if !value.starts_with('"') {
        return body.clone();
    }
    // `RawValue` borrows from `body`, so its offset is where the value sits in it.
    let start = value.as_ptr() as usize - body.as_ptr() as usize;
    let end = start + value.len();
    let Ok(replacement) = serde_json::to_string(arn) else {
        return body.clone();
    };
    let mut out = Vec::with_capacity(body.len() - value.len() + replacement.len());
    out.extend_from_slice(&body[..start]);
    out.extend_from_slice(replacement.as_bytes());
    out.extend_from_slice(&body[end..]);
    Bytes::from(out)
}

/// `query` (without its `?`) with every `profileArn` parameter's value replaced by `arn`,
/// percent-encoded; every other parameter is kept verbatim and in order.
pub(crate) fn swap_profile_arn_in_query(query: &str, arn: &str) -> String {
    let encoded: String = form_urlencoded::byte_serialize(arn.as_bytes()).collect();
    query
        .split('&')
        .map(|pair| {
            let key = pair.split_once('=').map_or(pair, |(key, _)| key);
            if key == PROFILE_ARN {
                format!("{PROFILE_ARN}={encoded}")
            } else {
                pair.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Whether a 400/403 refuses the conversation itself (`ValidationException`, or
/// `AccessDeniedException`), by its `x-amzn-errortype` header or its body: what a Kiro account
/// is expected to answer a conversation another account started.
pub(crate) fn refuses_moved_conversation(headers: &HeaderMap, body: &[u8]) -> bool {
    let header = headers
        .get("x-amzn-errortype")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    ["ValidationException", "AccessDeniedException"]
        .iter()
        .any(|kind| header.contains(kind) || contains(body, kind.as_bytes()))
}

/// Whether a 403 is Kiro's `AccessDeniedException`, by its `x-amzn-errortype` header or its body.
/// On a bridged chat call it is what an account answers the chat API its experiment arm does not
/// allow (`config::KiroApi`), so the bridge retries once on the other API.
/// `/v1/responses` words the same refusal OpenAI-style, `{"error":{"code":"access_denied"}}`.
pub(crate) fn is_access_denied(headers: &HeaderMap, body: &[u8]) -> bool {
    const KIND: &str = "AccessDenied";
    headers
        .get("x-amzn-errortype")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|header| header.contains(KIND))
        || contains(body, KIND.as_bytes())
        || contains(body, br#""code":"access_denied""#)
}

/// Whether a 429 is about the model's capacity, not the account (`INSUFFICIENT_MODEL_CAPACITY`).
pub(crate) fn is_model_capacity_429(body: &[u8]) -> bool {
    contains(body, b"INSUFFICIENT_MODEL_CAPACITY")
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}
