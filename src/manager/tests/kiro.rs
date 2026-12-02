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
