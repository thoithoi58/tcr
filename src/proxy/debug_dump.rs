//! Local debug only — never merge. Every bridged (Kiro)
//! turn, any model, is written to `TCR_DEBUG_DUMP_DIR`, else
//! `~/.cache/tcr/debug-dump`: the client's request, the Kiro
//! request built from it, Kiro's raw reply bytes, and the Anthropic reply tcr sent back.

use bytes::Bytes;
use futures::{Stream, StreamExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(crate) fn dir() -> Option<PathBuf> {
    // The suite drives bridged turns; it must never write into the user's real cache.
    if cfg!(test) {
        return None;
    }
    // TcrBar starts tcr without the user's env, so this local build records by default.
    std::env::var_os("TCR_DEBUG_DUMP_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/tcr/debug-dump"))
        })
}

/// One turn's files share this prefix: `<ms>-<rand>`.
pub(crate) fn turn_prefix() -> String {
    format!(
        "{}-{:04x}",
        crate::now_ms(),
        getrandom::u32().unwrap_or(0) & 0xffff
    )
}

/// How long a recorded turn is kept.
pub(crate) const KEEP: std::time::Duration = std::time::Duration::from_hours(3 * 24);

/// Deletes files in `dir` last modified more than `keep` ago. Run once per recorded turn.
pub(crate) fn prune(dir: &std::path::Path, keep: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > keep);
        if old && e.file_type().is_ok_and(|t| t.is_file()) {
            std::fs::remove_file(e.path()).ok();
        }
    }
}

pub(crate) fn write(dir: &std::path::Path, prefix: &str, name: &str, body: &[u8]) {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // Transcripts: owner-only folder and files.
    if std::fs::create_dir_all(dir).is_ok() {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).ok();
    }
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(dir.join(format!("{prefix}-{name}")))
        .and_then(|mut f| f.write_all(body));
    if let Err(e) = written {
        tracing::warn!(error = %e, "debug dump: write failed");
    }
}

/// Passes `s` through untouched and writes everything it carried to `<prefix>-<name>` when it ends
/// or is dropped (client went away mid-stream).
pub(crate) fn tee<S, E>(
    s: S,
    dir: PathBuf,
    prefix: String,
    name: &'static str,
) -> impl Stream<Item = Result<Bytes, E>>
where
    S: Stream<Item = Result<Bytes, E>>,
{
    struct Flush {
        buf: Arc<Mutex<Vec<u8>>>,
        dir: PathBuf,
        prefix: String,
        name: &'static str,
    }
    impl Drop for Flush {
        fn drop(&mut self) {
            let buf = self.buf.lock().map(|b| b.clone()).unwrap_or_default();
            write(&self.dir, &self.prefix, self.name, &buf);
        }
    }
    let buf = Arc::new(Mutex::new(Vec::new()));
    let flush = Flush {
        buf: Arc::clone(&buf),
        dir,
        prefix,
        name,
    };
    s.map(move |item| {
        let _keep = &flush;
        if let Ok(chunk) = &item {
            if let Ok(mut b) = buf.lock() {
                b.extend_from_slice(chunk);
            }
        }
        item
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tee_passes_bytes_through_and_writes_them_on_end() {
        let dir = std::env::temp_dir().join(format!("tcr-dump-test-{}", turn_prefix()));
        let src = futures::stream::iter(vec![
            Ok::<_, std::io::Error>(Bytes::from_static(b"ab")),
            Ok(Bytes::from_static(b"cd")),
        ]);
        let out: Vec<_> = tee(src, dir.clone(), "p".into(), "x").collect().await;
        assert_eq!(out.len(), 2);
        assert_eq!(std::fs::read(dir.join("p-x")).unwrap(), b"abcd");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn prune_deletes_only_files_older_than_keep() {
        let dir = std::env::temp_dir().join(format!("tcr-dump-prune-{}", turn_prefix()));
        write(&dir, "p", "old", b"x");
        write(&dir, "p", "new", b"y");
        let week_ago = std::time::SystemTime::now() - KEEP - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(dir.join("p-old"))
            .unwrap()
            .set_modified(week_ago)
            .unwrap();
        prune(&dir, KEEP);
        assert!(!dir.join("p-old").exists());
        assert!(dir.join("p-new").exists());
        std::fs::remove_dir_all(dir).ok();
    }
}
