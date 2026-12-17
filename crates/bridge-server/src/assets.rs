//! Copies of Studio's files, addressed by SHA-256 (ADR-010).
//!
//! Studio keeps the bytes; Bridge keeps a copy in `{dir}/{sha256}` so the renderer can read it.
//! An upload goes to `{dir}/tmp` first and is renamed into place only when its digest matches,
//! so a reader never sees half a file. The same file used by two projects is stored once.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

/// Largest file Bridge accepts.
pub const MAX_ASSET_BYTES: u64 = 1 << 30;

/// Files nobody used for this long are removed when Bridge starts.
pub const UNUSED_FOR: Duration = Duration::from_hours(30 * 24);

/// Why an upload was refused.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The name is not a lowercase hex SHA-256.
    #[error("`{0}` is not a SHA-256 digest")]
    BadName(String),
    /// The body hashes to something else.
    #[error("the body hashes to {got}, not {expected}")]
    Mismatch {
        /// Digest in the address.
        expected: String,
        /// Digest of the body.
        got: String,
    },
    /// The body is larger than [`MAX_ASSET_BYTES`].
    #[error("the file is larger than {MAX_ASSET_BYTES} bytes")]
    TooLarge,
    /// The client stopped sending.
    #[error("upload interrupted: {0}")]
    Body(String),
    /// Disk error.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The asset cache on disk.
#[derive(Debug)]
pub struct AssetStore {
    dir: PathBuf,
    limit: u64,
    arrivals: watch::Sender<u64>,
}

impl AssetStore {
    /// Opens `dir`, creating it, and removes files unused for [`UNUSED_FOR`] and stale uploads.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(dir.join("tmp"))?;
        let store = Self {
            dir,
            limit: MAX_ASSET_BYTES,
            arrivals: watch::Sender::new(0),
        };
        store.clean(SystemTime::now());
        Ok(store)
    }

    /// The same store with a smaller upload limit, for tests.
    #[must_use]
    pub fn with_limit(mut self, limit: u64) -> Self {
        self.limit = limit;
        self
    }

    /// Where the store keeps its files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file for `sha256`, if Bridge has it.
    pub fn path(&self, sha256: &str) -> Option<PathBuf> {
        if !is_digest(sha256) {
            return None;
        }
        let path = self.dir.join(sha256);
        path.is_file().then_some(path)
    }

    /// Marks a file as used now, so the start-up sweep keeps it.
    pub fn touch(&self, sha256: &str) {
        if let Some(path) = self.path(sha256)
            && let Err(error) = std::fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(SystemTime::now()))
        {
            tracing::debug!(%error, path = %path.display(), "cannot mark asset as used");
        }
    }

    /// The digests in `wanted` that the store does not have, in their order, without repeats.
    pub fn missing(&self, wanted: &[String]) -> Vec<String> {
        let mut missing: Vec<String> = Vec::new();
        for digest in wanted {
            let digest = digest.to_ascii_lowercase();
            if self.path(&digest).is_none() && !missing.contains(&digest) {
                missing.push(digest);
            }
        }
        missing
    }

    /// Bumps on every stored file. The renderer retries missing assets when it changes.
    pub fn arrivals(&self) -> watch::Receiver<u64> {
        self.arrivals.subscribe()
    }

    /// Stores `body` as `sha256` once it hashes to that digest.
    ///
    /// `declared` is the `Content-Length`, checked against the limit before reading.
    pub async fn store<S, B, E>(&self, sha256: &str, declared: Option<u64>, body: S) -> Result<(), StoreError>
    where
        S: Stream<Item = Result<B, E>> + Unpin,
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        let expected = sha256.to_ascii_lowercase();
        if !is_digest(&expected) {
            return Err(StoreError::BadName(sha256.to_owned()));
        }
        if declared.is_some_and(|length| length > self.limit) {
            return Err(StoreError::TooLarge);
        }
        let temporary = self
            .dir
            .join("tmp")
            .join(format!("{expected}.{}", std::process::id()))
            .with_added_extension(unique());
        let result = self.receive(&temporary, &expected, body).await;
        match result {
            Ok(()) => {
                if let Err(error) = tokio::fs::rename(&temporary, self.dir.join(&expected)).await {
                    let _ = tokio::fs::remove_file(&temporary).await;
                    // Windows does not replace a file that a decoder has open. What is there has
                    // the same digest, so the upload has nothing to add.
                    if self.path(&expected).is_none() {
                        return Err(error.into());
                    }
                    self.touch(&expected);
                    tracing::debug!(%error, sha256 = %expected, "the asset is already stored and in use");
                    return Ok(());
                }
                self.arrivals.send_modify(|count| *count += 1);
                tracing::info!(sha256 = %expected, "asset stored");
                Ok(())
            }
            Err(error) => {
                let _ = tokio::fs::remove_file(&temporary).await;
                Err(error)
            }
        }
    }

    async fn receive<S, B, E>(&self, temporary: &Path, expected: &str, mut body: S) -> Result<(), StoreError>
    where
        S: Stream<Item = Result<B, E>> + Unpin,
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        let mut file = tokio::fs::File::create(temporary).await?;
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|error| StoreError::Body(error.to_string()))?;
            let chunk = chunk.as_ref();
            size += chunk.len() as u64;
            if size > self.limit {
                return Err(StoreError::TooLarge);
            }
            hasher.update(chunk);
            file.write_all(chunk).await?;
        }
        file.flush().await?;
        file.sync_all().await?;
        let got = hex(&hasher.finalize());
        if got != expected {
            return Err(StoreError::Mismatch {
                expected: expected.to_owned(),
                got,
            });
        }
        Ok(())
    }

    /// Removes files unused since `now - UNUSED_FOR`, and every leftover upload.
    fn clean(&self, now: SystemTime) {
        let cutoff = now.checked_sub(UNUSED_FOR).unwrap_or(SystemTime::UNIX_EPOCH);
        let mut removed = 0_usize;
        for (dir, stale) in [(self.dir.clone(), false), (self.dir.join("tmp"), true)] {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let old = meta.modified().is_ok_and(|modified| modified < cutoff);
                if (stale || old) && std::fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        if removed > 0 {
            tracing::info!(removed, "asset cache cleaned");
        }
    }
}

/// `true` for 64 lowercase hex digits.
pub fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// A per-upload suffix, so two uploads of the same file do not share a temporary file.
fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    fn chunks(parts: &[&'static [u8]]) -> impl Stream<Item = Result<&'static [u8], String>> + Unpin {
        futures_util::stream::iter(parts.iter().map(|part| Ok(*part)).collect::<Vec<_>>())
    }

    fn uploads_left(dir: &Path) -> usize {
        std::fs::read_dir(dir.join("tmp")).expect("tmp").count()
    }

    /// `ffmpeg` opens the file it plays without letting others replace it. A second Studio tab can
    /// send the same file meanwhile.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_file_that_is_being_played_can_be_uploaded_again() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;

        let dir = tempfile::tempdir().expect("dir");
        let store = AssetStore::open(dir.path()).expect("store");
        let sha = digest(b"hello");
        store.store(&sha, None, chunks(&[b"hello"])).await.expect("stored");
        let path = store.path(&sha).expect("path");
        let playing = std::fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .expect("open");
        store
            .store(&sha, None, chunks(&[b"hello"]))
            .await
            .expect("stored already");
        drop(playing);
        assert_eq!(std::fs::read(path).expect("read"), b"hello");
        assert_eq!(uploads_left(dir.path()), 0);
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_put_in_place_is_an_error_and_leaves_no_upload() {
        let dir = tempfile::tempdir().expect("dir");
        let store = AssetStore::open(dir.path()).expect("store");
        let sha = digest(b"hello");
        std::fs::create_dir(dir.path().join(&sha)).expect("in the way");
        let result = store.store(&sha, None, chunks(&[b"hello"])).await;
        assert!(matches!(result, Err(StoreError::Io(_))), "{result:?}");
        assert_eq!(uploads_left(dir.path()), 0);
    }

    #[tokio::test]
    async fn stores_a_file_under_its_digest() {
        let dir = tempfile::tempdir().expect("dir");
        let store = AssetStore::open(dir.path()).expect("store");
        let sha = digest(b"hello world");
        let mut arrivals = store.arrivals();
        assert_eq!(store.missing(std::slice::from_ref(&sha)), std::slice::from_ref(&sha));

        store
            .store(&sha, Some(11), chunks(&[b"hello ", b"world"]))
            .await
            .expect("stored");
        assert_eq!(
            std::fs::read(store.path(&sha).expect("path")).expect("read"),
            b"hello world"
        );
        assert!(store.missing(std::slice::from_ref(&sha)).is_empty());
        assert!(arrivals.has_changed().expect("sender alive"));
        arrivals.mark_unchanged();
        // The same file again, as a second project would send it: still one copy.
        store.store(&sha, None, chunks(&[b"hello world"])).await.expect("again");
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 2, "file and tmp/");
    }

    #[tokio::test]
    async fn refuses_a_body_with_another_digest() {
        let dir = tempfile::tempdir().expect("dir");
        let store = AssetStore::open(dir.path()).expect("store");
        let sha = digest(b"expected");
        let error = store
            .store(&sha, None, chunks(&[b"something else"]))
            .await
            .expect_err("mismatch");
        assert!(matches!(error, StoreError::Mismatch { .. }), "{error}");
        assert!(store.path(&sha).is_none());
        assert_eq!(std::fs::read_dir(dir.path().join("tmp")).expect("tmp").count(), 0);
    }

    #[tokio::test]
    async fn refuses_files_over_the_limit() {
        let dir = tempfile::tempdir().expect("dir");
        let store = AssetStore::open(dir.path()).expect("store").with_limit(4);
        let sha = digest(b"too long");
        let declared = store.store(&sha, Some(8), chunks(&[b"too long"])).await;
        assert!(matches!(declared, Err(StoreError::TooLarge)));
        let streamed = store.store(&sha, None, chunks(&[b"too ", b"long"])).await;
        assert!(matches!(streamed, Err(StoreError::TooLarge)));
        assert_eq!(std::fs::read_dir(dir.path().join("tmp")).expect("tmp").count(), 0);
    }

    #[test]
    fn names_must_be_lowercase_sha256() {
        assert!(is_digest(&"a".repeat(64)));
        assert!(!is_digest(&"A".repeat(64)));
        assert!(!is_digest("../etc/passwd"));
        assert!(!is_digest(&"a".repeat(63)));
    }

    #[test]
    fn the_sweep_drops_old_files_and_leftover_uploads() {
        let dir = tempfile::tempdir().expect("dir");
        let store = AssetStore::open(dir.path()).expect("store");
        let fresh = "a".repeat(64);
        let old = "b".repeat(64);
        std::fs::write(dir.path().join(&fresh), b"1").expect("write");
        std::fs::write(dir.path().join(&old), b"2").expect("write");
        std::fs::write(dir.path().join("tmp").join("partial"), b"3").expect("write");
        let long_ago = SystemTime::now() - UNUSED_FOR - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(dir.path().join(&old))
            .and_then(|file| file.set_modified(long_ago))
            .expect("age");

        store.clean(SystemTime::now());
        assert!(store.path(&fresh).is_some());
        assert!(store.path(&old).is_none());
        assert!(!dir.path().join("tmp").join("partial").exists());
    }
}
