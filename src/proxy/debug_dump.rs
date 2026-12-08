//! Local debug only — never merge. Every bridged (Kiro)
//! turn whose model names `sonnet` is written to `TCR_DEBUG_DUMP_DIR`, else
//! `~/.cache/tcr/debug-dump`: the client's request, the Kiro
//! request built from it, Kiro's raw reply bytes, and the Anthropic reply tcr sent back. Exists to
//! find why auto mode's classifier calls come back 200 with zero output tokens. Bodies hold full
//! transcripts; auth headers are never written.

use bytes::Bytes;
use futures::{Stream, StreamExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(crate) fn dir_for(model: Option<&str>) -> Option<PathBuf> {
    if !model.is_some_and(|m| m.contains("sonnet")) {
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

pub(crate) fn write(dir: &std::path::Path, prefix: &str, name: &str, body: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    // Transcripts: owner-only.
    if std::fs::create_dir_all(dir).is_ok() {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    if let Err(e) = std::fs::write(dir.join(format!("{prefix}-{name}")), body) {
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
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_sonnet_models_are_dumped() {
        assert!(dir_for(Some("claude-opus-5-5")).is_none());
        assert!(dir_for(None).is_none());
    }
}
