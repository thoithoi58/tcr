//! Kiro rows: their tokens refresh through their own OIDC client, never the generic refresh.

use super::*;
use crate::clients::oauth::KiroRefresh;

const ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";

/// A Kiro row whose access token expires within the proactive-refresh window.
fn kiro_account(name: &str, client_secret_expires_at: i64) -> Account {
    Account {
        provider: crate::base::provider::Provider::Kiro,
        account_uuid: Some(ARN.to_string()),
        access_token: "kiro-access-1".to_string(),
        refresh_token: Some("kiro-refresh-1".to_string()),
        expires_at: Some(crate::now_ms() + 60_000),
        kiro_profile_arn: Some(ARN.to_string()),
        kiro_region: Some("eu-west-1".to_string()),
        kiro_client_id: Some("kiro-client-1".to_string()),
        kiro_client_secret: Some("kiro-secret-1".to_string()),
        kiro_client_secret_expires_at: Some(client_secret_expires_at),
        ..account(name, 0)
    }
}

/// Records each Kiro refresh's material as `(refresh token, client id, client secret, region)`
/// and mints fresh tokens; counts any call to the generic `refresh`, which a Kiro row must never
/// reach.
#[derive(Default)]
struct KiroRecorder {
    kiro: Mutex<Vec<(String, String, String, String)>>,
    generic: AtomicUsize,
}

impl TokenRefresher for KiroRecorder {
    fn refresh(
        &self,
        _provider: crate::base::provider::Provider,
        _refresh_token: String,
    ) -> RefreshFuture {
        self.generic.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(OAuthError::Transient("generic refresh".to_string())) })
    }

    fn refresh_kiro(&self, m: KiroRefresh) -> RefreshFuture {
        self.kiro
            .lock()
            .unwrap()
            .push((m.refresh_token, m.client_id, m.client_secret, m.region));
        Box::pin(async {
            Ok(Tokens {
                id_token: None,
                access_token: "kiro-access-2".to_string(),
                refresh_token: Some("kiro-refresh-2".to_string()),
                expires_at_ms: crate::now_ms() + 3_600_000,
            })
        })
    }
}

fn far_future() -> i64 {
    crate::now_ms() + 90 * 24 * 3_600_000
}

/// **An expiring Kiro token is refreshed through its OIDC client before it is served**, and
/// the rotated pair reaches the config file the way every other provider's does.
#[tokio::test]
async fn expiring_kiro_account_refreshes_before_serving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(crate::base::paths::CONFIG_FILE);
    let row = kiro_account("kiro-ROFILE", far_future());
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&serde_json::json!({ "accounts": [row.clone()] })).unwrap(),
    )
    .unwrap();
    let refresher = Arc::new(KiroRecorder::default());
    let manager = Manager::new(
        config_with(vec![row]),
        Arc::clone(&refresher) as Arc<dyn TokenRefresher>,
        Arc::new(NoProber),
        Arc::new(NoWarmer),
        Some(path.clone()),
    );

    manager.ensure_fresh(0).await;

    assert_eq!(
        *refresher.kiro.lock().unwrap(),
        vec![(
            "kiro-refresh-1".to_string(),
            "kiro-client-1".to_string(),
            "kiro-secret-1".to_string(),
            "eu-west-1".to_string()
        )]
    );
    assert_eq!(refresher.generic.load(Ordering::SeqCst), 0);
    assert_eq!(manager.access_token(0).as_deref(), Some("kiro-access-2"));
    let disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        disk.contains("kiro-access-2") && disk.contains("kiro-refresh-2"),
        "the rotated pair is persisted: {disk}"
    );
}

/// **An expired OIDC client is a dead login, found without calling the endpoint.** The row
/// goes to `error` with the re-import instruction as its login error.
#[tokio::test]
async fn client_secret_expired_marks_login_error_without_calling_endpoint() {
    // kiro-cli stores `client_secret_expires_at` as RFC 3339; the import keeps it in ms.
    let expired = crate::clients::kiro_login::rfc3339_ms("2026-01-01T00:00:00Z").unwrap();
    let refresher = Arc::new(KiroRecorder::default());
    let manager = build_manager(
        config_with(vec![kiro_account("kiro-ROFILE", expired)]),
        Arc::clone(&refresher) as Arc<dyn TokenRefresher>,
    );

    manager.ensure_fresh(0).await;

    assert!(refresher.kiro.lock().unwrap().is_empty());
    assert_eq!(refresher.generic.load(Ordering::SeqCst), 0);
    assert_eq!(manager.account_status(0), Some(AccountStatus::Error));
    assert_eq!(
        manager.snapshot(OffsetDateTime::now_utc()).accounts[0]
            .codex
            .login_error
            .as_deref(),
        Some(oauth::kiro::SIGN_IN_EXPIRED)
    );
}

/// **A Kiro row added or re-imported while the proxy runs refreshes with the client it
/// brought.** The in-memory row, not only the file, must hold the OIDC client; a re-import
/// also clears the dead login it replaces.
#[tokio::test]
async fn a_kiro_row_added_or_reimported_live_refreshes_with_its_client() {
    let refresher = Arc::new(KiroRecorder::default());
    let manager = build_manager(
        config_with(vec![account("alice@example.com", 0)]),
        Arc::clone(&refresher) as Arc<dyn TokenRefresher>,
    );
    let expired = crate::clients::kiro_login::rfc3339_ms("2026-01-01T00:00:00Z").unwrap();
    assert!(matches!(
        manager.add_or_update_account(kiro_account("kiro-ROFILE", expired)),
        AddAccountOutcome::Added { idx: 1, .. }
    ));
    manager.ensure_fresh_force(1).await;
    assert_eq!(manager.account_status(1), Some(AccountStatus::Error));

    let reimport = Account {
        kiro_client_id: Some("kiro-client-2".to_string()),
        kiro_client_secret: Some("kiro-secret-2".to_string()),
        ..kiro_account("kiro-ROFILE", far_future())
    };
    assert!(matches!(
        manager.add_or_update_account(reimport),
        AddAccountOutcome::Updated { idx: 1, .. }
    ));
    assert_eq!(
        manager.snapshot(OffsetDateTime::now_utc()).accounts[1]
            .codex
            .login_error,
        None,
        "a re-import clears the dead login"
    );
    assert!(manager.ensure_fresh_force(1).await);
    assert_eq!(
        *refresher.kiro.lock().unwrap(),
        vec![(
            "kiro-refresh-1".to_string(),
            "kiro-client-2".to_string(),
            "kiro-secret-2".to_string(),
            "eu-west-1".to_string()
        )]
    );
}

/// kiro-cli's login after a fresh `kiro-cli login`: a new refresh token and client, for `arn`.
fn kiro_cli_login(arn: &str, access_expires_at_ms: i64) -> crate::clients::kiro_login::KiroLogin {
    crate::clients::kiro_login::KiroLogin {
        access_token: "kiro-access-new".to_string(),
        refresh_token: "kiro-refresh-new".to_string(),
        expires_at_ms: access_expires_at_ms,
        profile_arn: arn.to_string(),
        login_region: "eu-west-1".to_string(),
        client_id: "kiro-client-2".to_string(),
        client_secret: "kiro-secret-2".to_string(),
        client_secret_expires_at_ms: far_future(),
    }
}

/// Rejects the stored refresh token `kiro-refresh-1` as AWS does once the session has ended,
/// accepts any other, and answers `login` as what kiro-cli holds now.
struct AfterKiroCliLogin {
    login: Option<crate::clients::kiro_login::KiroLogin>,
    posted: Mutex<Vec<(String, String)>>,
}

impl AfterKiroCliLogin {
    fn new(login: Option<crate::clients::kiro_login::KiroLogin>) -> Arc<Self> {
        Arc::new(Self {
            login,
            posted: Mutex::new(Vec::new()),
        })
    }
}

impl TokenRefresher for AfterKiroCliLogin {
    fn refresh(&self, _: crate::base::provider::Provider, _: String) -> RefreshFuture {
        Box::pin(async { Err(OAuthError::Transient("generic refresh".to_string())) })
    }

    fn refresh_kiro(&self, m: KiroRefresh) -> RefreshFuture {
        let dead = m.refresh_token == "kiro-refresh-1";
        self.posted
            .lock()
            .unwrap()
            .push((m.refresh_token, m.client_id));
        Box::pin(async move {
            if dead {
                return Err(OAuthError::AuthRejected {
                    status: 400,
                    code: Some("invalid_grant"),
                });
            }
            Ok(Tokens {
                id_token: None,
                access_token: "kiro-access-3".to_string(),
                refresh_token: Some("kiro-refresh-3".to_string()),
                expires_at_ms: crate::now_ms() + 3_600_000,
            })
        })
    }

    fn kiro_cli_login(&self) -> Option<crate::clients::kiro_login::KiroLogin> {
        self.login.clone()
    }
}

/// A manager over one Kiro row whose stored login AWS no longer accepts, backed by a file.
fn dead_kiro_row(refresher: Arc<AfterKiroCliLogin>) -> (Arc<Manager>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(crate::base::paths::CONFIG_FILE);
    let row = kiro_account("kiro-ROFILE", far_future());
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&serde_json::json!({ "accounts": [row] })).unwrap(),
    )
    .unwrap();
    let manager = Manager::new(
        config_with(vec![row]),
        refresher as Arc<dyn TokenRefresher>,
        Arc::new(NoProber),
        Arc::new(NoWarmer),
        Some(path),
    );
    (manager, dir)
}

/// **A fresh `kiro-cli login` revives a dead Kiro row without a re-import.** When the stored
/// login is refused, tcr reads kiro-cli's login; a live one for the same profile is taken over
/// as it is (no second refresh), with its client, and reaches the config file.
#[tokio::test]
async fn a_refused_kiro_refresh_takes_over_a_newer_kiro_cli_login() {
    let refresher = AfterKiroCliLogin::new(Some(kiro_cli_login(ARN, far_future())));
    let (manager, dir) = dead_kiro_row(Arc::clone(&refresher));

    assert!(manager.ensure_fresh_force(0).await, "the row is revived");

    assert_eq!(
        *refresher.posted.lock().unwrap(),
        vec![("kiro-refresh-1".to_string(), "kiro-client-1".to_string())],
        "a live kiro-cli token needs no second refresh"
    );
    assert_eq!(manager.access_token(0).as_deref(), Some("kiro-access-new"));
    assert_eq!(manager.account_status(0), Some(AccountStatus::Active));
    assert_eq!(
        manager.snapshot(OffsetDateTime::now_utc()).accounts[0]
            .codex
            .login_error,
        None
    );
    let disk = std::fs::read_to_string(dir.path().join(crate::base::paths::CONFIG_FILE)).unwrap();
    assert!(
        disk.contains("kiro-refresh-new") && disk.contains("kiro-client-2"),
        "the new login and its client are persisted: {disk}"
    );
}

/// **kiro-cli's login whose access token has lapsed is refreshed once with its own client.**
#[tokio::test]
async fn an_expired_kiro_cli_login_is_refreshed_with_its_own_client() {
    let refresher = AfterKiroCliLogin::new(Some(kiro_cli_login(ARN, crate::now_ms() - 1)));
    let (manager, _dir) = dead_kiro_row(Arc::clone(&refresher));

    assert!(manager.ensure_fresh_force(0).await);

    assert_eq!(
        *refresher.posted.lock().unwrap(),
        vec![
            ("kiro-refresh-1".to_string(), "kiro-client-1".to_string()),
            ("kiro-refresh-new".to_string(), "kiro-client-2".to_string()),
        ]
    );
    assert_eq!(manager.access_token(0).as_deref(), Some("kiro-access-3"));
    assert_eq!(manager.account_status(0), Some(AccountStatus::Active));
}

/// **Only a login for this row's profile, and only a NEW one, is taken over.** Another
/// profile's login, the same refresh token again, or no kiro-cli login at all leave the row
/// dead after its one refused refresh.
#[tokio::test]
async fn a_kiro_cli_login_for_another_profile_or_the_same_token_is_ignored() {
    let other = "arn:aws:codewhisperer:us-east-1:222222222222:profile/OTHERPROFILE";
    let same_token = crate::clients::kiro_login::KiroLogin {
        refresh_token: "kiro-refresh-1".to_string(),
        ..kiro_cli_login(ARN, far_future())
    };
    for login in [
        Some(kiro_cli_login(other, far_future())),
        Some(same_token),
        None,
    ] {
        let refresher = AfterKiroCliLogin::new(login);
        let (manager, _dir) = dead_kiro_row(Arc::clone(&refresher));

        assert!(!manager.ensure_fresh_force(0).await);

        assert_eq!(refresher.posted.lock().unwrap().len(), 1);
        assert_eq!(manager.access_token(0).as_deref(), Some("kiro-access-1"));
        assert_eq!(manager.account_status(0), Some(AccountStatus::Error));
        assert_eq!(
            manager.snapshot(OffsetDateTime::now_utc()).accounts.len(),
            1,
            "another profile's login is never added as an account"
        );
    }
}
