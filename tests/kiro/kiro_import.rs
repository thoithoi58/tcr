//! `tcr login --from-kiro`, end to end against the BUILT BINARY: the flag reads the kiro-cli
//! login (a `TCR_KIRO_AUTH` file, or the kiro-cli database through `sqlite3`) and writes a Kiro
//! row, and every way the read can fail is one actionable line with nothing written.
//!
//! Isolation is [`crate::tcr_env::tcr`]'s: a scratch `HOME`, a cleared environment (so no
//! developer `TCR_KIRO_AUTH`, and the real kiro-cli database under the real `HOME` is never
//! read), and `proxy.port: 0` in the config, which names no listener. All values are fake.
use std::path::{Path, PathBuf};
use std::process::Output;

const ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";

fn kiro_auth_json(access: &str, refresh: &str) -> String {
    format!(
        r#"{{"token":{{"access_token":"{access}","refresh_token":"{refresh}","expires_at":"2026-11-27T10:00:00Z","region":"eu-west-1","start_url":"https://example.awsapps.com/start","oauth_flow":"DeviceCode","scopes":["codewhisperer:completions"]}},"registration":{{"client_id":"kiro-client-1","client_secret":"kiro-secret-1","client_secret_expires_at":"2027-01-01T00:00:00Z","region":"eu-west-1"}},"profile":{{"arn":"{ARN}"}}}}"#
    )
}

/// A scratch `HOME` with an offline config holding `accounts`; returns it and the config path.
fn scratch_home(accounts: &str) -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().expect("a scratch HOME must be creatable");
    let config = home.path().join("tcr.json");
    std::fs::write(
        &config,
        format!(r#"{{ "proxy": {{ "port": 0 }}, "accounts": {accounts} }}"#),
    )
    .expect("writing the scratch config");
    (home, config)
}

fn login_from_kiro(home: &Path, config: &Path, auth: Option<&Path>, extra: &[&str]) -> Output {
    let mut command = crate::tcr_env::tcr(home);
    command
        .args(["login", "--from-kiro", "--config"])
        .arg(config)
        .args(extra);
    if let Some(auth) = auth {
        command.env("TCR_KIRO_AUTH", auth);
    }
    command.output().expect("spawning the built tcr binary")
}

fn accounts_of(config: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(config).expect("reading the config");
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("a parseable config");
    parsed["accounts"].as_array().cloned().unwrap_or_default()
}

fn write_auth(home: &Path, body: &str) -> PathBuf {
    let auth = home.join("kiro-auth.json");
    std::fs::write(&auth, body).expect("writing the fake kiro auth file");
    auth
}

#[test]
fn from_kiro_imports_tokens_profile_and_client() {
    let (home, config) = scratch_home("[]");
    let auth = write_auth(
        home.path(),
        &kiro_auth_json("kiro-access-1", "kiro-refresh-1"),
    );

    let out = login_from_kiro(home.path(), &config, Some(&auth), &[]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let accounts = accounts_of(&config);
    assert_eq!(accounts.len(), 1, "{accounts:?}");
    let row = &accounts[0];
    assert_eq!(row["name"], "kiro-ROFILE");
    assert_eq!(row["provider"], "kiro");
    assert_eq!(row["credentialVersion"], 3);
    assert_eq!(row["accessToken"], "kiro-access-1");
    assert_eq!(row["refreshToken"], "kiro-refresh-1");
    assert_eq!(row["expiresAt"], 1_795_773_600_000_i64);
    assert_eq!(row["kiroProfileArn"], ARN);
    assert_eq!(row["kiroRegion"], "eu-west-1");
    assert_eq!(row["kiroClientId"], "kiro-client-1");
    assert_eq!(row["kiroClientSecret"], "kiro-secret-1");
    assert_eq!(row["kiroClientSecretExpiresAt"], 1_798_761_600_000_i64);

    let listed = crate::tcr_env::tcr(home.path())
        .args(["accounts", "--config"])
        .arg(&config)
        .output()
        .expect("running tcr accounts");
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listed.status.success() && stdout.contains("kiro-ROFILE"),
        "tcr accounts lists the row: {stdout} {}",
        String::from_utf8_lossy(&listed.stderr)
    );
}

#[test]
fn from_kiro_reimport_same_profile_updates_not_duplicates() {
    let (home, config) = scratch_home("[]");
    let auth = write_auth(
        home.path(),
        &kiro_auth_json("kiro-access-1", "kiro-refresh-1"),
    );
    assert!(
        login_from_kiro(home.path(), &config, Some(&auth), &[])
            .status
            .success()
    );
    let auth = write_auth(
        home.path(),
        &kiro_auth_json("kiro-access-2", "kiro-refresh-2")
            .replace("kiro-secret-1", "kiro-secret-2"),
    );
    let out = login_from_kiro(home.path(), &config, Some(&auth), &[]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let accounts = accounts_of(&config);
    assert_eq!(accounts.len(), 1, "one row per profile: {accounts:?}");
    assert_eq!(accounts[0]["accessToken"], "kiro-access-2");
    assert_eq!(accounts[0]["refreshToken"], "kiro-refresh-2");
    assert_eq!(accounts[0]["kiroClientSecret"], "kiro-secret-2");
}

#[test]
fn from_kiro_logged_out_writes_nothing() {
    let (home, config) = scratch_home("[]");
    let before = std::fs::read(&config).expect("reading the config");
    let auth = write_auth(
        home.path(),
        &format!(
            r#"{{"registration":{{"client_id":"kiro-client-1"}},"profile":{{"arn":"{ARN}"}}}}"#
        ),
    );

    let out = login_from_kiro(home.path(), &config, Some(&auth), &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "a logged-out read must fail");
    assert!(stderr.contains("kiro-cli login"), "stderr: {stderr}");
    assert_eq!(std::fs::read(&config).expect("reading the config"), before);
}

#[test]
fn from_kiro_missing_db_names_the_path() {
    let (home, config) = scratch_home("[]");
    let before = std::fs::read(&config).expect("reading the config");
    let out = login_from_kiro(
        home.path(),
        &config,
        None,
        &["--kiro-db", "/nonexistent/kiro.sqlite3"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        stderr.contains("/nonexistent/kiro.sqlite3"),
        "stderr: {stderr}"
    );
    assert_eq!(std::fs::read(&config).expect("reading the config"), before);
}

#[test]
fn from_kiro_without_sqlite3_suggests_tcr_kiro_auth() {
    let (home, config) = scratch_home("[]");
    let before = std::fs::read(&config).expect("reading the config");
    let db = home.path().join("data.sqlite3");
    std::fs::write(&db, b"").expect("writing a placeholder database");
    let empty = home.path().join("empty-path");
    std::fs::create_dir_all(&empty).expect("creating an empty PATH dir");

    let out = crate::tcr_env::tcr(home.path())
        .env("PATH", &empty)
        .args(["login", "--from-kiro", "--config"])
        .arg(&config)
        .arg("--kiro-db")
        .arg(&db)
        .output()
        .expect("spawning the built tcr binary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("TCR_KIRO_AUTH"), "stderr: {stderr}");
    assert_eq!(std::fs::read(&config).expect("reading the config"), before);
}

/// The real read path: a database with kiro-cli's tables, read through the system `sqlite3`.
/// Skipped (with a line on stderr) where there is no `/usr/bin/sqlite3`.
#[test]
fn from_kiro_reads_the_kiro_cli_database() {
    let sqlite3 = Path::new("/usr/bin/sqlite3");
    if !sqlite3.exists() {
        eprintln!("skipped: no /usr/bin/sqlite3");
        return;
    }
    let (home, config) = scratch_home("[]");
    let db = home.path().join("data.sqlite3");
    let full: serde_json::Value =
        serde_json::from_str(&kiro_auth_json("kiro-access-1", "kiro-refresh-1")).expect("json");
    let quote = |value: &serde_json::Value| value.to_string().replace('\'', "''");
    let sql = format!(
        "create table auth_kv (key text primary key, value text); \
         create table state (key text primary key, value blob); \
         insert into auth_kv values ('kirocli:odic:token', '{}'); \
         insert into auth_kv values ('kirocli:odic:device-registration', '{}'); \
         insert into state values ('api.codewhisperer.profile', '{}');",
        quote(&full["token"]),
        quote(&full["registration"]),
        quote(&full["profile"])
    );
    let made = std::process::Command::new(sqlite3)
        .arg(&db)
        .arg(sql)
        .status()
        .expect("running sqlite3");
    assert!(made.success());

    let out = login_from_kiro(
        home.path(),
        &config,
        None,
        &["--kiro-db", db.to_str().expect("utf-8")],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let accounts = accounts_of(&config);
    assert_eq!(accounts[0]["kiroProfileArn"], ARN);
    assert_eq!(accounts[0]["accessToken"], "kiro-access-1");
}

/// A `PATH` dir holding a fake `kiro-cli` whose `whoami` prints `reply` and exits `code`.
fn fake_kiro_cli(home: &Path, reply: &str, code: i32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = home.join("fake-bin");
    std::fs::create_dir_all(&bin).expect("creating the fake PATH dir");
    let script = bin.join("kiro-cli");
    std::fs::write(
        &script,
        // `printf` is a builtin: `PATH` is only this dir, so `cat` would not be found.
        format!("#!/bin/sh\nprintf '%s\\n' '{reply}'\nexit {code}\n"),
    )
    .expect("writing the fake kiro-cli");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("making the fake kiro-cli executable");
    bin
}

/// What `kiro-cli whoami` prints for a company login on `arn`.
fn whoami(email: &str, arn: &str) -> String {
    format!(
        "Logged in with IAM Identity Center (https://example.awsapps.com/start)\n\
         Email: {email}\n\nProfile:\nQDevProfile-us-east-1\n{arn}"
    )
}

/// `tcr login --from-kiro` with `bin` as the whole `PATH`.
fn login_from_kiro_on_path(
    home: &Path,
    config: &Path,
    auth: &Path,
    bin: &Path,
    extra: &[&str],
) -> Output {
    crate::tcr_env::tcr(home)
        .env("PATH", bin)
        .env("TCR_KIRO_AUTH", auth)
        .args(["login", "--from-kiro", "--config"])
        .arg(config)
        .args(extra)
        .output()
        .expect("spawning the built tcr binary")
}

fn assert_ok(out: &Output) {
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// **A new Kiro account is named after the email `kiro-cli whoami` reports**, the way a Claude
/// account is, and `--name` still wins over it.
#[test]
fn from_kiro_names_a_new_row_after_its_email() {
    for (extra, expected) in [
        (&[][..], "alice@example.com"),
        (&["--name", "work-kiro"][..], "work-kiro"),
    ] {
        let (home, config) = scratch_home("[]");
        let auth = write_auth(
            home.path(),
            &kiro_auth_json("kiro-access-1", "kiro-refresh-1"),
        );
        let bin = fake_kiro_cli(home.path(), &whoami("alice@example.com", ARN), 0);

        assert_ok(&login_from_kiro_on_path(
            home.path(),
            &config,
            &auth,
            &bin,
            extra,
        ));

        let accounts = accounts_of(&config);
        assert_eq!(accounts.len(), 1, "{accounts:?}");
        assert_eq!(accounts[0]["name"], expected);
    }
}

/// **No usable email keeps the profile-id name**: kiro-cli signed out, or signed in to
/// another profile than the one being imported. The import itself never fails over it.
#[test]
fn from_kiro_without_an_email_for_this_profile_keeps_the_profile_name() {
    let other = "arn:aws:codewhisperer:us-east-1:222222222222:profile/OTHERPROFILE";
    for (reply, code) in [
        ("Not logged in".to_string(), 1),
        (whoami("bob@example.com", other), 0),
    ] {
        let (home, config) = scratch_home("[]");
        let auth = write_auth(
            home.path(),
            &kiro_auth_json("kiro-access-1", "kiro-refresh-1"),
        );
        let bin = fake_kiro_cli(home.path(), &reply, code);

        assert_ok(&login_from_kiro_on_path(
            home.path(),
            &config,
            &auth,
            &bin,
            &[],
        ));

        assert_eq!(accounts_of(&config)[0]["name"], "kiro-ROFILE", "{reply}");
    }
}

/// **A re-import renames a row still carrying its made-up `kiro-…` name to the email**,
/// keeping its groups, and says the running proxy shows it after a restart. A name the
/// operator chose is never changed.
#[test]
fn from_kiro_reimport_renames_only_an_auto_named_row() {
    for (old, expected) in [("kiro-ROFILE", "alice@example.com"), ("my-kiro", "my-kiro")] {
        let (home, config) = scratch_home("[]");
        let auth = write_auth(
            home.path(),
            &kiro_auth_json("kiro-access-1", "kiro-refresh-1"),
        );
        assert_ok(&login_from_kiro(
            home.path(),
            &config,
            Some(&auth),
            &["--name", old],
        ));
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).expect("config")).expect("json");
        doc["accounts"][0]["groups"] = serde_json::json!(["work"]);
        std::fs::write(&config, doc.to_string()).expect("writing the config");
        let auth = write_auth(
            home.path(),
            &kiro_auth_json("kiro-access-2", "kiro-refresh-2"),
        );
        let bin = fake_kiro_cli(home.path(), &whoami("alice@example.com", ARN), 0);

        let out = login_from_kiro_on_path(home.path(), &config, &auth, &bin, &[]);
        assert_ok(&out);

        let accounts = accounts_of(&config);
        assert_eq!(accounts.len(), 1, "{accounts:?}");
        assert_eq!(accounts[0]["name"], expected);
        assert_eq!(accounts[0]["groups"], serde_json::json!(["work"]));
        assert_eq!(accounts[0]["accessToken"], "kiro-access-2");
        let said = String::from_utf8_lossy(&out.stdout).to_string()
            + &String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            said.contains("Renamed"),
            old != expected,
            "{old}: the rename is reported, and only when it happens: {said}"
        );
    }
}
