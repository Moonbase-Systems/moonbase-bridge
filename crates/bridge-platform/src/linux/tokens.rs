//! The restore tokens of the screen cast portal, one for each picked screen or window.
//!
//! A token works once: every `Start` returns a new one, which replaces the stored one at once.
//! The file has mode 0600 and is replaced through a temporary file, so a reader never sees half
//! of it. A token never appears in a log or in an error.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::PickTarget;

/// The name of the file in Bridge's folder.
pub(super) const FILE_NAME: &str = "portal-tokens.json";

/// Entries kept. The ones used longest ago go first.
const MAX_ENTRIES: usize = 32;

/// A restore token. Its `Debug` says nothing.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Token(String);

impl Token {
    pub(super) fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// The text the portal gets.
    pub(super) fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Token(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredTarget {
    Display,
    Window,
}

/// What Bridge keeps for one id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Entry {
    pub(super) token: Token,
    target: StoredTarget,
    width: Option<u32>,
    height: Option<u32>,
    /// Milliseconds since 1970, always later than every other entry's.
    updated: u64,
}

impl Entry {
    pub(super) const fn target(&self) -> PickTarget {
        match self.target {
            StoredTarget::Display => PickTarget::Display,
            StoredTarget::Window => PickTarget::Window,
        }
    }
}

type Entries = BTreeMap<String, Entry>;

/// The tokens, in memory and written through to the file.
#[derive(Debug)]
pub(super) struct TokenStore {
    path: Option<PathBuf>,
    entries: Mutex<Entries>,
}

impl TokenStore {
    /// Reads `path`. A missing file is empty, and so is one that cannot be read or parsed (one
    /// warning). Without a path the tokens live as long as the process.
    pub(super) fn open(path: Option<PathBuf>) -> Self {
        let entries = path.as_deref().map(read).unwrap_or_default();
        Self {
            path,
            entries: Mutex::new(entries),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn get(&self, id: &str) -> Option<Entry> {
        self.lock().get(id).cloned()
    }

    /// Stores the newest token of `id`, before anything else can read the old one.
    pub(super) fn put(&self, id: &str, token: Token, target: PickTarget, size: Option<(u32, u32)>) {
        let mut entries = self.lock();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX));
        let newest = entries.values().map(|entry| entry.updated).max().unwrap_or(0);
        entries.insert(
            id.to_owned(),
            Entry {
                token,
                target: match target {
                    PickTarget::Display => StoredTarget::Display,
                    PickTarget::Window => StoredTarget::Window,
                },
                width: size.map(|size| size.0),
                height: size.map(|size| size.1),
                updated: now.max(newest.saturating_add(1)),
            },
        );
        while entries.len() > MAX_ENTRIES {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.updated)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else { break };
            entries.remove(&oldest);
        }
        self.save(&entries);
    }

    pub(super) fn forget(&self, id: &str) {
        let mut entries = self.lock();
        if entries.remove(id).is_some() {
            self.save(&entries);
        }
    }

    /// Writes the file. The lock is held, so writes do not overtake each other.
    fn save(&self, entries: &Entries) {
        let Some(path) = &self.path else {
            return;
        };
        if let Err(error) = write(path, entries) {
            tracing::warn!(%error, "cannot save the screen capture permissions; they last until Bridge stops");
        }
    }
}

fn read(path: &Path) -> Entries {
    let parsed = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "it is damaged".to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Entries::new(),
        Err(error) => Err(error.to_string()),
    };
    parsed.unwrap_or_else(|why| {
        // The parse error is not printed: it can quote the file.
        tracing::warn!(
            why,
            "cannot read the screen capture permissions; screens have to be picked again"
        );
        Entries::new()
    })
}

fn write(path: &Path, entries: &Entries) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let temporary = path.with_extension("json.tmp");
    // A leftover could have other permissions, and `mode` counts only for a new file.
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec(entries)?)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn put(store: &TokenStore, id: &str, token: &str) {
        store.put(id, Token::new(token), PickTarget::Window, Some((640, 480)));
    }

    fn token(store: &TokenStore, id: &str) -> Option<String> {
        store.get(id).map(|entry| entry.token.reveal().to_owned())
    }

    #[test]
    fn a_token_is_saved_replaced_read_again_and_forgotten() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new").join(FILE_NAME);
        let store = TokenStore::open(Some(path.clone()));
        assert_eq!(token(&store, "portal:a"), None);
        put(&store, "portal:a", "first");
        put(&store, "portal:a", "second");
        let read_again = TokenStore::open(Some(path.clone()));
        assert_eq!(token(&read_again, "portal:a").as_deref(), Some("second"));
        assert_eq!(read_again.get("portal:a").unwrap().target(), PickTarget::Window);
        read_again.forget("portal:a");
        assert_eq!(token(&TokenStore::open(Some(path)), "portal:a"), None);
    }

    #[test]
    fn the_file_is_private_and_no_temporary_file_stays() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE_NAME);
        // A leftover with other permissions does not end up as the file.
        let leftover = path.with_extension("json.tmp");
        fs::write(&leftover, "leftover").unwrap();
        fs::set_permissions(&leftover, fs::Permissions::from_mode(0o666)).unwrap();
        put(&TokenStore::open(Some(path.clone())), "portal:a", "first");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!leftover.exists());
    }

    #[test]
    fn a_damaged_file_reads_as_empty_and_is_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE_NAME);
        fs::write(&path, "{\"portal:a\": {\"token\": ").unwrap();
        let store = TokenStore::open(Some(path.clone()));
        assert_eq!(token(&store, "portal:a"), None);
        put(&store, "portal:b", "first");
        assert_eq!(
            token(&TokenStore::open(Some(path)), "portal:b").as_deref(),
            Some("first")
        );
    }

    #[test]
    fn only_the_newest_entries_are_kept() {
        let store = TokenStore::open(None);
        for index in 0..=MAX_ENTRIES {
            put(&store, &format!("portal:{index:02}"), "token");
        }
        assert_eq!(token(&store, "portal:00"), None);
        assert!(token(&store, "portal:01").is_some());
        assert!(token(&store, &format!("portal:{MAX_ENTRIES:02}")).is_some());
    }

    #[test]
    fn a_token_does_not_print() {
        let store = TokenStore::open(None);
        put(&store, "portal:a", "secret-token");
        assert!(!format!("{store:?}").contains("secret-token"));
    }
}
