//! A Kiro chat, end to end against the BUILT BINARY: a scratch HOME, a free port, one stub origin
//! as `upstream` and one as `kiroUpstream`. Proves the hops the unit suites take on faith: that a
//! Kiro row added by a live `tcr login --from-kiro` serves the next chat with its own bearer and
//! profile ARN, its event stream relayed byte for byte, and that with no Kiro row a Kiro chat is
//! refused by name and reaches neither origin.
//!
//! Never binds 3456 (`dead_port`). Isolation is [`crate::tcr_env::tcr`]'s; the quota probe is off
//! (`quotaProbeSeconds: 0`) so carol's fixture bearer is never sent anywhere. All values are fake.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tcr::base::log_err::LogErr as _;
use tcr::test_support::child::KillOnDrop;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;

const SERVING_ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";
const CLIENT_ARN: &str = "arn:aws:codewhisperer:us-east-1:222222222222:profile/CLIENTPROF";
const CHAT_TARGET: &str = "AmazonCodeWhispererStreamingService.GenerateAssistantResponse";
/// The bytes the Kiro stub streams back: an AWS event-stream frame prefix and payload, which no
/// hop may parse or re-encode.
const EVENT_STREAM: &[u8] =
    b"\x00\x00\x00\x3a\x00\x00\x00\x20\xde\xad\xbe\xefassistantResponseEvent{\"content\":\"ok\"}";
const SERVER_LOG: &str = "tcr-server.log";

/// One request as a stub origin received it.
#[derive(Clone, Debug)]
struct Seen {
    origin: &'static str,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
struct Ledger(Arc<Mutex<Vec<Seen>>>);

#[derive(Clone)]
struct Stub {
    ledger: Ledger,
    origin: &'static str,
}

async fn stub_handler(
    State(Stub { ledger, origin }): State<Stub>,
    headers: HeaderMap,
    req: axum::extract::Request,
) -> Response {
    let body = axum::body::to_bytes(req.into_body(), 1 << 20)
        .await
        .unwrap_or_else(|_| Bytes::new());
    ledger.0.lock().unwrap().push(Seen {
        origin,
        headers,
        body: body.to_vec(),
    });
    (
        StatusCode::OK,
        [("content-type", "application/vnd.amazon.eventstream")],
        EVENT_STREAM,
    )
        .into_response()
}

fn spawn_stub(origin: &'static str, ledger: Ledger) -> String {
    let app = Router::new()
        .fallback(any(stub_handler))
        .with_state(Stub { ledger, origin });
    tcr::test_support::stub_upstream::http(app).url()
}

struct Server {
    child: KillOnDrop,
    port: u16,
    home: tempfile::TempDir,
    config: PathBuf,
}

impl Server {
    fn log(&self) -> String {
        std::fs::read_to_string(self.home.path().join(SERVER_LOG)).unwrap_or_default()
    }

    async fn chat(&self) -> (StatusCode, HeaderMap, Bytes) {
        self.chat_with(chat_body()).await
    }

    /// One chat on a connection of its own: the proxy falls back to pinning by connection when a
    /// request names no identity, so a reused connection would keep turns together on its own.
    async fn chat_with(&self, body: String) -> (StatusCode, HeaderMap, Bytes) {
        let response = tcr::test_support::loopback::client_with_timeout(Duration::from_secs(30))
            .post(format!("http://127.0.0.1:{}/", self.port))
            .header("authorization", "Bearer client-own")
            .header("content-type", "application/x-amz-json-1.0")
            .header("x-amz-target", CHAT_TARGET)
            .body(body)
            .send()
            .await
            .expect("the proxy answers");
        let status = StatusCode::from_u16(response.status().as_u16()).unwrap();
        let mut headers = HeaderMap::new();
        for (name, value) in response.headers() {
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_str().as_bytes()).unwrap(),
                axum::http::HeaderValue::from_bytes(value.as_bytes()).unwrap(),
            );
        }
        (status, headers, response.bytes().await.unwrap())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.child.kill().log_debug("killing a test child");
        self.child.wait().log_debug("reaping a test child");
        if std::thread::panicking() {
            eprintln!("--- tcr server log (:{}) ---\n{}", self.port, self.log());
        }
    }
}

fn chat_body() -> String {
    format!(
        r#"{{"conversationState":{{"chatTriggerType":"MANUAL","currentMessage":{{"userInputMessage":{{"content":"hi"}}}}}},"profileArn":"{CLIENT_ARN}"}}"#
    )
}

fn write_config(path: &Path, port: u16, upstream: &str, kiro_upstream: &str) {
    std::fs::write(
        path,
        format!(
            r#"{{
  "proxy": {{ "port": {port} }},
  "upstream": "{upstream}",
  "kiroUpstream": "{kiro_upstream}",
  "quotaProbeSeconds": 0,
  "accounts": [
    {{ "name": "carol@example.com", "accessToken": "at-carol", "expiresAt": 4102444800000 }}
  ]
}}"#
        ),
    )
    .unwrap();
}

/// Boot `tcr server --headless` and wait for THIS child's own "listening" line; a port lost to
/// a concurrent bind is retried on another (the same loop as `tests/codex/codex_e2e.rs`).
async fn start_server(upstream: &str, kiro_upstream: &str) -> Server {
    const ATTEMPTS: usize = 5;
    for attempt in 0..ATTEMPTS {
        let port = tcr::test_support::loopback::unused_port();
        let home = tempfile::tempdir().unwrap();
        let config = home
            .path()
            .join(".config")
            .join(tcr::base::paths::CONFIG_FILE);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        write_config(&config, port, upstream, kiro_upstream);
        let log = std::fs::File::create(home.path().join(SERVER_LOG)).unwrap();
        let mut command = crate::tcr_env::tcr(home.path());
        command
            .current_dir(home.path())
            .args(["server", "--headless", "--config"])
            .arg(&config)
            .env("NO_COLOR", "1")
            .env("RUST_LOG", "info")
            .stdout(std::process::Stdio::from(log.try_clone().unwrap()))
            .stderr(std::process::Stdio::from(log));
        let child = KillOnDrop::spawn(&mut command).unwrap();
        let mut server = Server {
            child,
            port,
            home,
            config,
        };
        let listening = format!("listening on http://127.0.0.1:{port} (headless)");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if server.log().contains(&listening) {
                return server;
            }
            if let Some(exit) = server.child.try_wait().unwrap() {
                let log = server.log();
                let collision = exit.code() == Some(4)
                    || (exit.code() == Some(1)
                        && log.contains(&format!("Error: failed to bind 127.0.0.1:{port}")));
                assert!(
                    collision && attempt + 1 < ATTEMPTS,
                    "tcr server exited ({exit}) before it listened on :{port}"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "tcr server did not come up on :{port}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    unreachable!("the last failed attempt panics")
}

/// Review focus 2: a Kiro chat on a fleet with no Kiro account gets a tcr refusal that names
/// Kiro, and neither the Claude account's origin nor the Kiro origin is reached.
#[tokio::test(flavor = "multi_thread")]
async fn kiro_request_with_no_kiro_accounts_is_refused_not_served_by_claude() {
    let ledger = Ledger::default();
    let upstream = spawn_stub("anthropic", ledger.clone());
    let kiro = spawn_stub("kiro", ledger.clone());
    let server = start_server(&upstream, &kiro).await;

    let (status, _, body) = server.chat().await;
    let body = String::from_utf8_lossy(&body);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body.contains("Kiro"), "{body}");
    let seen = ledger.0.lock().unwrap().clone();
    assert!(seen.is_empty(), "no origin may be reached: {seen:?}");
}

/// A live `tcr login --from-kiro` adds the row to the running server, and the next chat leaves
/// for `kiroUpstream` on that row's bearer and profile ARN with everything else as the client
/// sent it, and its event stream comes back unmodified.
#[tokio::test(flavor = "multi_thread")]
async fn kiro_chat_is_sent_with_the_pooled_bearer_and_arn() {
    let ledger = Ledger::default();
    let upstream = spawn_stub("anthropic", ledger.clone());
    let kiro = spawn_stub("kiro", ledger.clone());
    let server = start_server(&upstream, &kiro).await;

    login_kiro(&server, "kiro-access-1", SERVING_ARN).await;

    let (status, headers, answer) = server.chat().await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    assert_eq!(
        &answer[..],
        EVENT_STREAM,
        "the event stream is relayed byte for byte"
    );
    assert_eq!(
        headers["content-type"], "application/vnd.amazon.eventstream",
        "{headers:?}"
    );
    let seen = ledger.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let got = &seen[0];
    assert_eq!(got.origin, "kiro");
    assert_eq!(got.headers["authorization"], "Bearer kiro-access-1");
    assert_eq!(got.headers["x-amz-target"], CHAT_TARGET);
    assert_eq!(
        String::from_utf8_lossy(&got.body),
        chat_body().replace(CLIENT_ARN, SERVING_ARN)
    );
}

/// `tcr login --from-kiro` against the running server, importing a login with this bearer and ARN.
async fn login_kiro(server: &Server, access_token: &str, arn: &str) {
    let auth = server
        .home
        .path()
        .join(format!("kiro-auth-{access_token}.json"));
    std::fs::write(
        &auth,
        format!(
            r#"{{"token":{{"access_token":"{access_token}","refresh_token":"kiro-refresh-{access_token}","expires_at":"2099-01-01T00:00:00Z","region":"us-east-1"}},"registration":{{"client_id":"kiro-client-1","client_secret":"kiro-secret-1","client_secret_expires_at":"2099-01-01T00:00:00Z"}},"profile":{{"arn":"{arn}"}}}}"#
        ),
    )
    .unwrap();
    let mut login = crate::tcr_env::tcr(server.home.path());
    login
        .current_dir(server.home.path())
        .args(["login", "--from-kiro", "--config"])
        .arg(&server.config)
        .env("TCR_KIRO_AUTH", &auth);
    let out = tokio::task::spawn_blocking(move || login.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        out.status.success(),
        "login: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `tcr priority <name> --first` against the running server.
async fn prefer(server: &Server, name: &str) {
    let mut cmd = crate::tcr_env::tcr(server.home.path());
    cmd.current_dir(server.home.path())
        .args(["priority", name, "--first", "--config"])
        .arg(&server.config);
    let out = tokio::task::spawn_blocking(move || cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(out.status.success(), "priority: {out:?}");
}

/// Three turns of one conversation, each on a fresh connection, stay on one account. Priority is moved
/// between turns, so only the conversation pin keeps the bearer.
#[tokio::test(flavor = "multi_thread")]
async fn kiro_conversation_stays_on_one_account() {
    let ledger = Ledger::default();
    let upstream = spawn_stub("anthropic", ledger.clone());
    let kiro = spawn_stub("kiro", ledger.clone());
    let server = start_server(&upstream, &kiro).await;
    login_kiro(&server, "kiro-access-1", SERVING_ARN).await;
    login_kiro(
        &server,
        "kiro-access-2",
        "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE2",
    )
    .await;

    let body = chat_body().replace(
        r#"{"chatTriggerType""#,
        r#"{"conversationId":"conv-1","chatTriggerType""#,
    );
    // Rows are named from the ARN's tail; the first import is first in rotation. Before each
    // later turn the OTHER row is moved to the front, so an unpinned pick would switch accounts.
    for (turn, front) in [None, Some("kiro-OFILE2"), Some("kiro-ROFILE")]
        .into_iter()
        .enumerate()
    {
        if let Some(name) = front {
            prefer(&server, name).await;
        }
        let (status, _, _) = server.chat_with(body.clone()).await;
        assert_eq!(status, StatusCode::OK, "turn {turn}");
    }
    let seen = ledger.0.lock().unwrap().clone();
    let bearers: Vec<_> = seen
        .iter()
        .map(|s| s.headers["authorization"].to_str().unwrap().to_string())
        .collect();
    assert_eq!(bearers.len(), 3, "{seen:?}");
    assert!(bearers.iter().all(|b| *b == bearers[0]), "{bearers:?}");
}
