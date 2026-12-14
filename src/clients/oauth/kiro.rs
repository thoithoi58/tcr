//! Kiro's half of OAuth: refreshing a kiro-cli login's access token.
//!
//! kiro-cli signs in through AWS IAM Identity Center (SSO OIDC) with a client it registered for
//! itself, and refreshes with the OIDC `CreateToken` API: `POST https://oidc.<login region>.amazonaws.com/token`,
//! JSON `{clientId, clientSecret, grantType: "refresh_token", refreshToken}`, answered with
//! `{accessToken, expiresIn, refreshToken?, ...}` (AWS SSO OIDC API Reference, `CreateToken`,
//! <https://docs.aws.amazon.com/singlesignon/latest/OIDCAPIReference/API_CreateToken.html>). The
//! request shape is also what the community Kiro proxies send (the design spec's spike section).
//! Unverified against AWS in this repo: no test here reaches the real endpoint.
//!
//! The region is the LOGIN region (`kirocli:odic:token`'s `region`), not the profile ARN's.
//! `invalid_grant`, `expired_token` and `invalid_client` (`InvalidGrantException`,
//! `ExpiredTokenException`, `InvalidClientException`) and every 401 mean the login is dead and
//! only `kiro-cli login` plus a re-import revives it: [`OAuthError::AuthRejected`]. Every other
//! failure is [`OAuthError::Transient`].

use serde::{Deserialize, Serialize};

use crate::clients::oauth::{OAuthError, Tokens};

/// Why a Kiro row's login is dead (`AccountRuntime::login_error`), and what revives it.
pub const SIGN_IN_EXPIRED: &str = "Kiro sign-in expired — run kiro-cli login";

/// What a Kiro refresh presents: the refresh token and the OIDC client kiro-cli registered.
/// No `Debug`: it holds a client secret and a refresh token.
#[derive(Clone)]
pub struct KiroRefresh {
    pub refresh_token: String,
    pub client_id: String,
    pub client_secret: String,
    /// The login (OIDC) region the client was registered in.
    pub region: String,
}

/// The OIDC token endpoint of `region`, or `None` when `region` is not a plain region name, so a
/// value from the kiro-cli database can never point the client secret at another host.
pub fn token_endpoint(region: &str) -> Option<String> {
    let plain = !region.is_empty()
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    plain.then(|| format!("https://oidc.{region}.amazonaws.com/token"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RefreshRequest<'a> {
    client_id: &'a str,
    client_secret: &'a str,
    grant_type: &'static str,
    refresh_token: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefreshResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    refresh_token: Option<String>,
}

/// The codes that mean the login is dead, in tcr's spelling, each with the AWS exception name
/// that carries it.
const REJECTED: &[(&str, &str)] = &[
    ("invalid_grant", "InvalidGrantException"),
    ("expired_token", "ExpiredTokenException"),
    ("invalid_client", "InvalidClientException"),
];

/// The dead-login code an error response names in its `error` or `__type` field, or its
/// `x-amzn-ErrorType` header; only ever one of [`REJECTED`]'s spellings, never the body's text.
fn rejected_code(header: Option<&str>, body: &[u8]) -> Option<&'static str> {
    let v: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let named = [
        v.get("error").and_then(serde_json::Value::as_str),
        v.get("__type").and_then(serde_json::Value::as_str),
        header,
    ];
    named.into_iter().flatten().find_map(|name| {
        // `__type` may be `namespace#Name`, the header `Name:http://...`.
        let name = name.rsplit('#').next().unwrap_or(name);
        let name = name.split(':').next().unwrap_or(name);
        REJECTED
            .iter()
            .find(|(code, exception)| {
                code.eq_ignore_ascii_case(name) || exception.eq_ignore_ascii_case(name)
            })
            .map(|(code, _)| *code)
    })
}

/// The first error code an error response names (`error`, `__type`, `x-amzn-ErrorType`), bare
/// of any namespace, and only when it looks like a code: a log line may carry it, the body may not.
fn error_code(header: Option<&str>, body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    [
        v.get("error").and_then(serde_json::Value::as_str),
        v.get("__type").and_then(serde_json::Value::as_str),
        header,
    ]
    .into_iter()
    .flatten()
    .map(|name| {
        let name = name.rsplit('#').next().unwrap_or(name);
        name.split(':').next().unwrap_or(name)
    })
    .find(|name| {
        (1..=64).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
    .map(str::to_string)
}

/// Refresh a Kiro access token at `endpoint` ([`token_endpoint`] of the login region in
/// production). Bounded by `crate::clients::oauth::REFRESH_TIMEOUT`, as its Codex twin is.
pub async fn refresh_access_token_at(
    client: &reqwest::Client,
    material: &KiroRefresh,
    endpoint: &str,
) -> Result<Tokens, OAuthError> {
    let response = client
        .post(endpoint)
        .header(
            reqwest::header::USER_AGENT,
            concat!("tcr/", env!("CARGO_PKG_VERSION")),
        )
        .timeout(crate::clients::oauth::REFRESH_TIMEOUT)
        .json(&RefreshRequest {
            client_id: &material.client_id,
            client_secret: &material.client_secret,
            grant_type: "refresh_token",
            refresh_token: &material.refresh_token,
        })
        .send()
        .await
        .map_err(|e| OAuthError::Transient(format!("kiro refresh transport: {e}")))?;
    let status = response.status();
    let error_type = response
        .headers()
        .get("x-amzn-errortype")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = response
        .bytes()
        .await
        .map_err(|e| OAuthError::Transient(format!("kiro refresh body: {e}")))?;
    if !status.is_success() {
        let code = rejected_code(error_type.as_deref(), &body);
        if status.as_u16() == 401 || (status.is_client_error() && code.is_some()) {
            return Err(OAuthError::AuthRejected {
                status: status.as_u16(),
                code,
            });
        }
        return Err(OAuthError::Transient(
            match error_code(error_type.as_deref(), &body) {
                Some(code) => format!("kiro refresh HTTP {status} ({code})"),
                None => format!("kiro refresh HTTP {status}"),
            },
        ));
    }
    // The serde error's class only: its message would quote the body.
    let parsed: RefreshResponse = serde_json::from_slice(&body).map_err(|e| {
        OAuthError::Transient(format!(
            "kiro refresh response was not a token object ({:?} error)",
            e.classify()
        ))
    })?;
    let access_token = parsed
        .access_token
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            OAuthError::Transient("kiro refresh response carried no accessToken".to_string())
        })?;
    Ok(Tokens {
        id_token: None,
        access_token,
        // An omitted rotated token means the old one is still live (`Tokens::refresh_token`).
        refresh_token: Some(
            parsed
                .refresh_token
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| material.refresh_token.clone()),
        ),
        expires_at_ms: crate::clients::oauth::expires_at_from(crate::now_ms(), parsed.expires_in),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn material() -> KiroRefresh {
        KiroRefresh {
            refresh_token: "kiro-refresh-1".to_string(),
            client_id: "kiro-client-1".to_string(),
            client_secret: "kiro-secret-1".to_string(),
            region: "eu-west-1".to_string(),
        }
    }

    /// A stub token endpoint answering `status` with `reply`, recording each body it was sent.
    fn stub(status: u16, reply: serde_json::Value) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let reply = reply.clone();
                recorded.lock().unwrap().push(body);
                async move {
                    (
                        axum::http::StatusCode::from_u16(status).unwrap(),
                        axum::Json(reply),
                    )
                }
            }),
        );
        let server = crate::test_support::stub_upstream::http(app);
        (format!("{}/token", server.url()), seen)
    }

    fn client() -> reqwest::Client {
        crate::base::http_client::builder().build().unwrap()
    }

    #[tokio::test]
    async fn kiro_refresh_posts_oidc_body_and_reads_tokens() {
        let (endpoint, seen) = stub(
            200,
            serde_json::json!({"accessToken": "kiro-access-2", "expiresIn": 3600, "refreshToken": "kiro-refresh-2", "tokenType": "Bearer"}),
        );
        let before = crate::now_ms();
        let tokens = refresh_access_token_at(&client(), &material(), &endpoint)
            .await
            .expect("refresh succeeds");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            [serde_json::json!({
                "clientId": "kiro-client-1",
                "clientSecret": "kiro-secret-1",
                "grantType": "refresh_token",
                "refreshToken": "kiro-refresh-1",
            })]
        );
        assert_eq!(tokens.access_token, "kiro-access-2");
        assert_eq!(tokens.refresh_token.as_deref(), Some("kiro-refresh-2"));
        assert!(tokens.expires_at_ms >= before + 3_600_000);
        assert!(tokens.expires_at_ms <= crate::now_ms() + 3_600_000);
    }

    #[tokio::test]
    async fn kiro_refresh_keeps_refresh_token_when_absent() {
        let (endpoint, _seen) = stub(
            200,
            serde_json::json!({"accessToken": "kiro-access-2", "expiresIn": 3600}),
        );
        let tokens = refresh_access_token_at(&client(), &material(), &endpoint)
            .await
            .expect("refresh succeeds");
        assert_eq!(tokens.refresh_token.as_deref(), Some("kiro-refresh-1"));
    }

    #[tokio::test]
    async fn kiro_refresh_invalid_grant_is_auth_rejected() {
        for (status, body, code) in [
            (
                400,
                serde_json::json!({"error": "invalid_grant", "error_description": "Invalid refresh token provided"}),
                "invalid_grant",
            ),
            (
                400,
                serde_json::json!({"error": "expired_token"}),
                "expired_token",
            ),
            (
                400,
                serde_json::json!({"__type": "com.amazonaws.ssooidc#InvalidClientException"}),
                "invalid_client",
            ),
        ] {
            let (endpoint, _seen) = stub(status, body);
            match refresh_access_token_at(&client(), &material(), &endpoint).await {
                Err(OAuthError::AuthRejected { status: s, code: c }) => {
                    assert_eq!((s, c), (status, Some(code)));
                }
                other => panic!("{code}: expected AuthRejected, got {:?}", other.map(|_| ())),
            }
        }
        // Anything else stays transient: a 500, and a 400 naming no dead-login code.
        for (status, body) in [
            (500, serde_json::json!({})),
            (400, serde_json::json!({"error": "invalid_request"})),
        ] {
            let (endpoint, _seen) = stub(status, body);
            assert!(matches!(
                refresh_access_token_at(&client(), &material(), &endpoint).await,
                Err(OAuthError::Transient(_))
            ));
        }
    }

    /// A transient failure names the code AWS sent, so a log line says why the refresh failed;
    /// a value that is not a bare code (it could quote a token) is never echoed.
    #[tokio::test]
    async fn kiro_refresh_transient_failure_names_the_aws_code() {
        for (body, shown) in [
            (
                serde_json::json!({"error": "invalid_request"}),
                Some("invalid_request"),
            ),
            (
                serde_json::json!({"__type": "com.amazonaws.ssooidc#InvalidRequestException"}),
                Some("InvalidRequestException"),
            ),
            (serde_json::json!({"error": "aoa token=SECRET.value"}), None),
        ] {
            let (endpoint, _seen) = stub(400, body);
            let Err(OAuthError::Transient(msg)) =
                refresh_access_token_at(&client(), &material(), &endpoint).await
            else {
                panic!("expected a transient failure");
            };
            if let Some(code) = shown {
                assert!(msg.contains(code), "{msg:?} names {code}");
            } else {
                assert!(!msg.contains("SECRET"), "{msg:?} must not echo the body");
                assert!(msg.ends_with("HTTP 400 Bad Request"), "{msg:?}");
            }
        }
    }

    #[test]
    fn token_endpoint_accepts_only_a_plain_region() {
        assert_eq!(
            token_endpoint("eu-west-1").as_deref(),
            Some("https://oidc.eu-west-1.amazonaws.com/token")
        );
        assert_eq!(token_endpoint("evil.example/x"), None);
        assert_eq!(token_endpoint(""), None);
    }
}
