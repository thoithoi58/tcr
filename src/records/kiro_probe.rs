//! One Kiro account's credit meter, read from `GetUsageLimits` with no inference spent.
//!
//! A metered login reports its credits in `usageBreakdownList` and the next monthly reset in
//! `nextDateReset`; tcr carries that month in the `seven_day` slot (the spec's call: the wire and
//! the card's window label are reused rather than a new field). An Identity Center login answers
//! `FEATURE_NOT_SUPPORTED` instead, which is a fact about the plan (no meter), not a failure.

use serde_json::Value;

use crate::records::probe::{ProbeError, Usage, UsageBucket};

/// The control-plane operation that reads a login's credits.
pub const KIRO_USAGE_TARGET: &str = "AmazonCodeWhispererService.GetUsageLimits";

/// The length the credit window is reported as: Kiro credits reset monthly, and a fixed 30 days
/// avoids calendar math (ledger ruling; a 31-day month still reads "30d").
pub const KIRO_CREDIT_WINDOW_MINUTES: u32 = 30 * 24 * 60;

/// What a Kiro probe says beyond the bucket: whether the login has a credit meter at all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KiroProbeFacts {
    /// `false` for a login that answered `FEATURE_NOT_SUPPORTED`.
    pub metered: bool,
}

/// Read one Kiro account's credits at `origin` (the management host, or the test override).
pub async fn fetch_usage(
    client: &reqwest::Client,
    origin: &str,
    access_token: &str,
    profile_arn: &str,
) -> Result<Usage, ProbeError> {
    let arn: String = form_urlencoded::byte_serialize(profile_arn.as_bytes()).collect();
    let url = format!(
        "{}/?profileArn={arn}&origin=KIRO_CLI&isEmailRequired=false",
        origin.trim_end_matches('/')
    );
    let body = serde_json::json!({
        "profileArn": profile_arn,
        "origin": "KIRO_CLI",
        "isEmailRequired": false,
    });
    let response = client
        .post(&url)
        .bearer_auth(access_token)
        .header(crate::base::provider::KIRO_TARGET_HEADER, KIRO_USAGE_TARGET)
        .header(reqwest::header::CONTENT_TYPE, "application/x-amz-json-1.0")
        .body(body.to_string())
        .timeout(crate::base::http_client::PROBE_TIMEOUT)
        .send()
        .await
        .map_err(|e| ProbeError {
            status: None,
            message: format!("kiro usage probe transport: {e}"),
            retry_after_secs: None,
        })?;
    let status = response.status().as_u16();
    let retry_after_secs = crate::base::http_client::parse_retry_after(response.headers())
        .and_then(|seconds| u64::try_from(seconds).ok());
    let bytes = response.bytes().await.map_err(|e| ProbeError {
        status: Some(status),
        message: format!("kiro usage probe body: {e}"),
        retry_after_secs,
    })?;
    if matches!(status, 400 | 403) && contains(&bytes, b"FEATURE_NOT_SUPPORTED") {
        return Ok(Usage {
            kiro: Some(KiroProbeFacts { metered: false }),
            ..Usage::default()
        });
    }
    if !(200..300).contains(&status) {
        return Err(ProbeError {
            status: Some(status),
            message: format!("kiro usage probe HTTP {status}"),
            retry_after_secs,
        });
    }
    let payload: Value = serde_json::from_slice(&bytes).map_err(|e| ProbeError {
        status: Some(status),
        message: format!("kiro usage probe was not JSON: {e}"),
        retry_after_secs: None,
    })?;
    Ok(usage_from_payload(&payload))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// The credit bucket: Σ`currentUsage` / Σ`usageLimit` over the `CREDIT` entries, or the first
/// entry when none is typed `CREDIT`; the reset from `nextDateReset` (epoch seconds).
fn usage_from_payload(payload: &Value) -> Usage {
    let entries = payload
        .get("usageBreakdownList")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let credit: Vec<&Value> = entries
        .iter()
        .filter(|e| e.get("resourceType").and_then(Value::as_str) == Some("CREDIT"))
        .collect();
    let counted = if credit.is_empty() {
        entries.iter().take(1).collect()
    } else {
        credit
    };
    let sum = |key: &str| -> f64 {
        counted
            .iter()
            .filter_map(|e| e.get(key).and_then(Value::as_f64))
            .sum()
    };
    let limit = sum("usageLimit");
    let utilization = (limit > 0.0).then(|| sum("currentUsage") / limit);
    let reset_at_ms = payload
        .get("nextDateReset")
        .and_then(Value::as_f64)
        .map(|secs| (secs * 1000.0) as i64);
    Usage {
        seven_day: Some(UsageBucket {
            utilization,
            reset_at_ms,
        }),
        kiro: Some(KiroProbeFacts { metered: true }),
        ..Usage::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::stub_upstream as stub;
    use axum::Router;
    use axum::extract::Request;
    use std::sync::{Arc, Mutex};

    const ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";

    /// A management origin answering `status` + `body` and recording the request it got.
    fn origin(
        status: u16,
        body: &'static str,
        seen: Arc<Mutex<Vec<(String, String, String)>>>,
    ) -> stub::StubAddr {
        let app = Router::new().fallback(axum::routing::any(move |req: Request| {
            let seen = Arc::clone(&seen);
            async move {
                let uri = req.uri().to_string();
                let target = req.headers()["x-amz-target"].to_str().unwrap().to_string();
                let auth = req.headers()["authorization"].to_str().unwrap().to_string();
                let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap();
                let body_seen = String::from_utf8(bytes.to_vec()).unwrap();
                seen.lock()
                    .unwrap()
                    .push((uri, format!("{target} {auth}"), body_seen));
                (axum::http::StatusCode::from_u16(status).unwrap(), body)
            }
        }));
        stub::http(app)
    }

    fn client() -> reqwest::Client {
        crate::base::http_client::builder()
            .no_proxy()
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn usage_limits_success_maps_credit_breakdown_to_seven_day() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stub = origin(
            200,
            r#"{"nextDateReset":1893456000.0,"usageBreakdownList":[
                {"resourceType":"AGENTIC_REQUEST","currentUsage":999,"usageLimit":1000},
                {"resourceType":"CREDIT","currentUsage":30,"usageLimit":100},
                {"resourceType":"CREDIT","currentUsage":20,"usageLimit":100}]}"#,
            Arc::clone(&seen),
        );
        let usage = fetch_usage(&client(), &stub.url(), "kiro-access-1", ARN)
            .await
            .unwrap();
        let bucket = usage.seven_day.unwrap();
        assert_eq!(bucket.utilization, Some(0.25));
        assert_eq!(bucket.reset_at_ms, Some(1_893_456_000_000));
        assert_eq!(usage.kiro, Some(KiroProbeFacts { metered: true }));
        let (uri, head, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(
            uri,
            "/?profileArn=arn%3Aaws%3Acodewhisperer%3Aus-east-1%3A111111111111%3Aprofile%2FTESTPROFILE&origin=KIRO_CLI&isEmailRequired=false"
        );
        assert_eq!(head, format!("{KIRO_USAGE_TARGET} Bearer kiro-access-1"));
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            serde_json::json!({"profileArn": ARN, "origin": "KIRO_CLI", "isEmailRequired": false})
        );
        // What the status wire reports for the row: one monthly window in the weekly slot.
        let mut quota = crate::records::quota::Quota::default();
        quota.apply_usage(&usage);
        let facts = quota.wire_facts(crate::base::provider::Provider::Kiro);
        assert_eq!(facts.quota_windows, Some(vec!["sevenDay".to_string()]));
        assert_eq!(facts.seven_day_window_minutes, Some(43_200));
    }

    #[tokio::test]
    async fn usage_limits_without_credit_entry_reads_the_first() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stub = origin(
            200,
            r#"{"usageBreakdownList":[{"resourceType":"VIBE","currentUsage":5,"usageLimit":50},{"currentUsage":50,"usageLimit":50}]}"#,
            seen,
        );
        let usage = fetch_usage(&client(), &stub.url(), "kiro-access-1", ARN)
            .await
            .unwrap();
        assert_eq!(usage.seven_day.unwrap().utilization, Some(0.1));
        assert_eq!(usage.seven_day.unwrap().reset_at_ms, None);
    }

    #[tokio::test]
    async fn feature_not_supported_is_no_meter_not_error() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stub = origin(
            400,
            r#"{"__type":"com.amazon.aws.codewhisperer#AccessDeniedException","message":"denied","reason":"FEATURE_NOT_SUPPORTED"}"#,
            seen,
        );
        let usage = fetch_usage(&client(), &stub.url(), "kiro-access-1", ARN)
            .await
            .expect("no meter is a reading, not an error");
        assert!(usage.seven_day.is_none());
        assert_eq!(usage.kiro, Some(KiroProbeFacts { metered: false }));
        let mut quota = crate::records::quota::Quota::default();
        quota.apply_usage(&usage);
        let facts = quota.wire_facts(crate::base::provider::Provider::Kiro);
        assert_eq!(facts.quota_windows, Some(vec![]));
        assert_eq!(facts.seven_day_window_minutes, None);
    }

    #[tokio::test]
    async fn other_errors_keep_their_status() {
        let stub = origin(
            401,
            r#"{"message":"expired"}"#,
            Arc::new(Mutex::new(Vec::new())),
        );
        let error = fetch_usage(&client(), &stub.url(), "kiro-access-1", ARN)
            .await
            .unwrap_err();
        assert_eq!(error.status, Some(401));
    }
}
