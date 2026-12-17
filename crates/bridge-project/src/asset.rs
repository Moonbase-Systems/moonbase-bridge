//! `project.assets[]`.

use serde::Deserialize;

use crate::ids::AssetId;
use crate::tagged::tagged_union;

/// A file the project uses.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Asset {
    /// Asset id.
    pub id: AssetId,
    /// File name.
    pub name: String,
    /// Media type.
    #[serde(rename = "type")]
    pub kind: AssetKind,
    /// Where the bytes are.
    pub location: AssetLocation,
    /// Whether Studio has the bytes.
    pub availability: Availability,
    /// What Studio knows about the file.
    pub metadata: Option<AssetMetadata>,
}

/// `asset.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AssetKind {
    /// Still picture.
    Image,
    /// Video file.
    Video,
    /// Audio file.
    Audio,
    /// Animated GIF.
    Gif,
    /// Anything else.
    Other,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `asset.location`.
///
/// A storage key points at the browser's storage, which Bridge cannot read. How Bridge gets
/// those bytes is decided before Program Output draws images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetLocation {
    /// `storageKey`: inside Studio's browser storage.
    StorageKey(StorageKey),
    /// `remoteUrl`: an address Bridge can fetch.
    RemoteUrl(RemoteUrl),
    /// A kind this Bridge does not know.
    Unknown {
        /// The `kind` string.
        kind: String,
    },
}

tagged_union!(AssetLocation, "kind", {
    "storageKey" => StorageKey(StorageKey),
    "remoteUrl" => RemoteUrl(RemoteUrl),
});

/// `location` with `kind: storageKey`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StorageKey {
    /// Storage key.
    pub key: String,
}

/// `location` with `kind: remoteUrl`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RemoteUrl {
    /// URL.
    pub url: String,
}

/// `asset.availability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Availability {
    /// Studio has the bytes.
    Available,
    /// The bytes are gone.
    Missing,
    /// Upload or download in progress.
    Pending,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `asset.metadata`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetMetadata {
    /// MIME type.
    pub mime_type: Option<String>,
    /// File size.
    pub byte_size: Option<f64>,
    /// Picture width.
    pub width: Option<f64>,
    /// Picture height.
    pub height: Option<f64>,
    /// Play length.
    pub duration_ms: Option<f64>,
    /// Lowercase hex SHA-256 of the file. Bridge finds its copy by it (ADR-010). Older
    /// documents have none until Studio computes it.
    #[serde(default)]
    pub sha256: Option<String>,
}

impl Asset {
    /// The digest Bridge looks the file up by, when the document has a valid one.
    pub fn sha256(&self) -> Option<&str> {
        let digest = self.metadata.as_ref()?.sha256.as_deref()?;
        (digest.len() == 64 && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))).then_some(digest)
    }
}
