//! Reading the login `kiro-cli` holds: its OIDC token, its device registration (the client a
//! refresh presents) and the `CodeWhisperer` profile it chose, from kiro-cli's SQLite database
//! (through the system `sqlite3`, read-only) or from a [`KIRO_AUTH_ENV`] file of the same shape.

use std::path::{Path, PathBuf};

/// Names a JSON file read instead of the database:
/// `{"token": {…}, "registration": {…}, "profile": {"arn": …}}`, the values of kiro-cli's
/// `kirocli:odic:token` and `kirocli:odic:device-registration` (`auth_kv`) and
/// `api.codewhisperer.profile` (`state`). For tests, and for a machine without `sqlite3`.
pub const KIRO_AUTH_ENV: &str = "TCR_KIRO_AUTH";

const TOKEN_KEY: &str = "kirocli:odic:token";
const REGISTRATION_KEY: &str = "kirocli:odic:device-registration";
const PROFILE_KEY: &str = "api.codewhisperer.profile";

/// A kiro-cli login, as tcr stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiroLogin {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub profile_arn: String,
    /// The OIDC region the login (and its refresh) is in; not the profile's region.
    pub login_region: String,
    pub client_id: String,
    pub client_secret: String,
    pub client_secret_expires_at_ms: i64,
}

impl KiroLogin {
    /// The config row this login becomes, named `name`: identity (`accountUuid`) the profile
    /// ARN, so the same profile always lands on the same row.
    pub fn into_account(self, name: String) -> crate::base::config::Account {
        crate::base::config::Account {
            account_uuid: Some(self.profile_arn.clone()),
            refresh_token: Some(self.refresh_token),
            expires_at: Some(self.expires_at_ms),
            kiro_profile_arn: Some(self.profile_arn),
            kiro_region: Some(self.login_region),
            kiro_client_id: Some(self.client_id),
            kiro_client_secret: Some(self.client_secret),
            kiro_client_secret_expires_at: Some(self.client_secret_expires_at_ms),
            ..crate::base::config::Account::new(
                name,
                crate::base::provider::Provider::Kiro,
                self.access_token,
            )
        }
    }
}

/// Why the kiro-cli login could not be read. Each message is one line saying what to do.
#[derive(Debug, thiserror::Error)]
pub enum KiroLoginError {
    #[error(
        "kiro-cli is not logged in (no {0} entry) — run `kiro-cli login` first. Nothing was written."
    )]
    LoggedOut(&'static str),
    #[error("the kiro-cli login has no `{0}` — run `kiro-cli login` again. Nothing was written.")]
    Missing(&'static str),
    #[error(
        "the kiro-cli login's `{field}` is not an RFC 3339 time ({value}). Nothing was written."
    )]
    BadTime { field: &'static str, value: String },
    #[error(
        "no kiro-cli database at {0} — run `kiro-cli login`, or name the file with --kiro-db. Nothing was written."
    )]
    NoDatabase(PathBuf),
    #[error(
        "`sqlite3` is not on PATH, and tcr reads the kiro-cli database with it — install sqlite3, or set {KIRO_AUTH_ENV} to a JSON file holding the login. Nothing was written."
    )]
    NoSqlite3,
    #[error(
        "reading the kiro-cli database {path} with sqlite3 failed: {why}. Nothing was written."
    )]
    Sqlite { path: PathBuf, why: String },
    #[error("reading {path} ({KIRO_AUTH_ENV}) failed: {why}. Nothing was written.")]
    AuthFile { path: PathBuf, why: String },
}

/// The region of a profile ARN: its 4th `:` field (`arn:aws:codewhisperer:<region>:…`).
pub fn profile_region(arn: &str) -> Option<&str> {
    arn.split(':').nth(3).filter(|region| !region.is_empty())
}

/// A [`KiroLogin`] from the [`KIRO_AUTH_ENV`] shape.
pub fn parse_kiro_login(json: &serde_json::Value) -> Result<KiroLogin, KiroLoginError> {
    let token = json
        .get("token")
        .filter(|token| !token.is_null())
        .ok_or(KiroLoginError::LoggedOut(TOKEN_KEY))?;
    let registration = json
        .get("registration")
        .filter(|registration| !registration.is_null())
        .ok_or(KiroLoginError::LoggedOut(REGISTRATION_KEY))?;
    let text = |value: &serde_json::Value, key: &'static str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .ok_or(KiroLoginError::Missing(key))
    };
    let time = |value: &serde_json::Value, key: &'static str| {
        let raw = text(value, key)?;
        rfc3339_ms(&raw).ok_or(KiroLoginError::BadTime {
            field: key,
            value: raw,
        })
    };
    let profile = json.get("profile").unwrap_or(&serde_json::Value::Null);
    Ok(KiroLogin {
        access_token: text(token, "access_token")?,
        refresh_token: text(token, "refresh_token")?,
        expires_at_ms: time(token, "expires_at")?,
        profile_arn: text(profile, "arn")?,
        login_region: text(token, "region").or_else(|_| text(registration, "region"))?,
        client_id: text(registration, "client_id")?,
        client_secret: text(registration, "client_secret")?,
        client_secret_expires_at_ms: time(registration, "client_secret_expires_at")?,
    })
}

/// Read the kiro-cli login: the [`KIRO_AUTH_ENV`] file when that is set (it wins over `db`),
/// else the database at `db` or [`default_db_path`].
pub fn read_kiro_login(db: Option<&Path>) -> Result<KiroLogin, KiroLoginError> {
    if let Some(path) = std::env::var_os(KIRO_AUTH_ENV).filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        let auth_file = |why: String| KiroLoginError::AuthFile {
            path: path.clone(),
            why,
        };
        let text = std::fs::read_to_string(&path).map_err(|err| auth_file(err.to_string()))?;
        let json = serde_json::from_str(&text).map_err(|err| auth_file(err.to_string()))?;
        return parse_kiro_login(&json);
    }
    let path = db.map_or_else(default_db_path, Path::to_path_buf);
    if !path.is_file() {
        return Err(KiroLoginError::NoDatabase(path));
    }
    let sqlite = |why: String| KiroLoginError::Sqlite {
        path: path.clone(),
        why,
    };
    let query = format!(
        "select key, cast(value as text) as value from auth_kv where key in ('{TOKEN_KEY}','{REGISTRATION_KEY}') \
         union all select key, cast(value as text) from state where key='{PROFILE_KEY}';"
    );
    let out = std::process::Command::new("sqlite3")
        .args(["-readonly", "-json"])
        .arg(&path)
        .arg(query)
        .output()
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => KiroLoginError::NoSqlite3,
            _ => sqlite(err.to_string()),
        })?;
    if !out.status.success() {
        return Err(sqlite(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    // sqlite3 -json prints nothing at all for zero rows.
    let rows: Vec<serde_json::Value> = if stdout.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&stdout).map_err(|err| sqlite(err.to_string()))?
    };
    let mut json = serde_json::Map::new();
    for row in rows {
        let (Some(key), Some(value)) = (row["key"].as_str(), row["value"].as_str()) else {
            continue;
        };
        let slot = match key {
            TOKEN_KEY => "token",
            REGISTRATION_KEY => "registration",
            PROFILE_KEY => "profile",
            _ => continue,
        };
        let value = serde_json::from_str(value).map_err(|err| sqlite(format!("{key}: {err}")))?;
        json.insert(slot.to_string(), value);
    }
    parse_kiro_login(&serde_json::Value::Object(json))
}

/// How long `kiro-cli whoami` may take before the import names the row without it.
const WHOAMI_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The email `kiro-cli whoami` reports for `profile_arn`, or `None` when it reports none for
/// that profile: kiro-cli missing, signed out, signed in to another profile, or slower than
/// [`WHOAMI_TIMEOUT`]. kiro-cli's database holds no email, so whoami, which asks AWS, is the
/// only source. Blocking.
pub fn kiro_cli_email(profile_arn: &str) -> Option<String> {
    use crate::base::log_err::LogErr as _;
    use std::io::Read as _;
    let mut child = std::process::Command::new("kiro-cli")
        .arg("whoami")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + WHOAMI_TIMEOUT;
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().log_debug("killing a slow kiro-cli whoami");
            child.wait().log_debug("reaping a slow kiro-cli whoami");
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    parse_whoami_email(&out, profile_arn)
}

/// The `Email:` line of `kiro-cli whoami`'s output, only when that output also names
/// `profile_arn` on a line of its own, and only when it looks like an email.
pub fn parse_whoami_email(out: &str, profile_arn: &str) -> Option<String> {
    if !out.lines().any(|line| line.trim() == profile_arn) {
        return None;
    }
    out.lines()
        .find_map(|line| line.trim().strip_prefix("Email:"))
        .map(str::trim)
        .filter(|email| email.contains('@') && !email.contains(char::is_whitespace))
        .map(str::to_string)
}

/// Where kiro-cli keeps its database: `~/Library/Application Support/kiro-cli/data.sqlite3` on
/// macOS, `~/.local/share/kiro-cli/data.sqlite3` elsewhere.
pub fn default_db_path() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/kiro-cli/data.sqlite3")
    } else {
        home.join(".local/share/kiro-cli/data.sqlite3")
    }
}

pub(crate) fn rfc3339_ms(text: &str) -> Option<i64> {
    let at =
        time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()?;
    i64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_region_reads_the_fourth_field() {
        assert_eq!(
            profile_region("arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE"),
            Some("us-east-1")
        );
        assert_eq!(profile_region("not-an-arn"), None);
    }

    #[test]
    fn rfc3339_expiry_converts_to_ms() {
        assert_eq!(rfc3339_ms("2026-11-27T10:00:00Z"), Some(1_795_773_600_000));
        assert_eq!(
            rfc3339_ms("2026-11-27T10:00:00.250+00:00"),
            Some(1_795_773_600_250)
        );
        assert_eq!(rfc3339_ms("tomorrow"), None);
    }
}
