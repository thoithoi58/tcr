//! The local incident log: `<cache dir>/incidents.jsonl`, one JSON object a line, kept so a
//! crash or a bridge failure can be retro'd and reproduced after the server log has rotated away
//! (it keeps five daily files) and after TcrBar has dropped the proxy's stderr (it holds it in
//! memory only).
//!
//! Each line is `{"ts", "kind", "build_sha", ...}`. Two kinds today: `panic`, from the panic hook
//! [`crate::stores::file_log::install_panic_flush`] installs, and `kiro_bridge_400`, from the
//! proxy. A bridge record's `shape` never contains prompt text, tool inputs, tool results, tokens,
//! the profile ARN or the conversation id. Its `body` (Kiro's error body) and a panic's `message`
//! are passed through as-is and could quote request content, so the file is owner-only, like the
//! server log, which already holds the same body.
//!
//! The file is owner-only (0600), on the same rule as the log directory: a file that cannot be
//! made owner-only is not written. Past [`ROTATE_BYTES`] it is renamed to `incidents.jsonl.1`,
//! replacing the older one, so the pair is bounded at about twice that.
//!
//! Plain blocking `std::fs`, with no tracing on its own path, so the panic hook can call it from
//! any thread, the log writer's included. A write is one `write_all` of a line opened for append.

use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value};

/// The size past which the file is rotated before the next append.
pub const ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// Append one `kind` record holding `fields` to the log at `path`.
pub fn append(path: &Path, kind: &str, fields: Map<String, Value>) -> io::Result<()> {
    // Missing directories are created owner-only, as the log directory's are. An existing cache
    // directory is left as it is (0755 by design): this file protects itself by its own mode, as
    // `session-affinity.json` beside it does.
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        std::fs::rename(path, PathBuf::from(rotated))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    // `mode` only governs a file this call creates; one that already existed is re-asserted.
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("incident log is not owner-only"));
        }
    }
    let mut record = Map::new();
    let ts = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    record.insert("ts".into(), ts.into());
    record.insert("kind".into(), kind.into());
    record.insert("build_sha".into(), crate::base::build_info::SHA.into());
    record.extend(fields);
    let mut line = Value::Object(record).to_string();
    line.push('\n');
    file.write_all(line.as_bytes())
}

/// [`append`] from a serving path: a failure is logged once per process, then ignored, so a
/// broken incident log never costs a request anything.
pub fn record(path: &Path, kind: &str, fields: Map<String, Value>) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if let Err(error) = append(path, kind, fields)
        && !WARNED.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(path = %path.display(), %error, "could not write the incident log; further failures are not logged");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_one_owner_only_line_and_a_full_file_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tcr").join("incidents.jsonl");
        let mut fields = Map::new();
        fields.insert("n".into(), 1.into());
        append(&path, "test", fields.clone()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let line: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(line["kind"], "test");
        assert_eq!(line["n"], 1);
        assert_eq!(line["build_sha"], crate::base::build_info::SHA);
        assert!(line["ts"].as_str().is_some_and(|ts| ts.contains('T')));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .set_len(ROTATE_BYTES + 1)
            .unwrap();
        append(&path, "test", fields).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        let rotated = dir.path().join("tcr").join("incidents.jsonl.1");
        assert_eq!(std::fs::metadata(rotated).unwrap().len(), ROTATE_BYTES + 1);
    }
}
