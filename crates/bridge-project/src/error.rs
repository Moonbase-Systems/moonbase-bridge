//! Why a document was rejected.

use bridge_contract::{ErrorCode, ErrorPayload};
use serde_json::{Map, Value, json};

use crate::SUPPORTED_FORMAT_VERSIONS;
use crate::tagged::{join_path, split_nested};

/// Why [`crate::parse`] rejected a document. Studio receives it as `invalid_project`.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ParseError {
    /// `formatVersion` is missing or not one this Bridge reads.
    #[error("formatVersion {found} is not supported (supported: {SUPPORTED_FORMAT_VERSIONS:?})")]
    UnsupportedFormat {
        /// The value in the document, `null` when absent.
        found: Value,
    },
    /// A field does not match the model.
    #[error("{path}: {message}")]
    Structure {
        /// Path of the first bad field, for example `project.scenes[0].elements[2].transform`.
        path: String,
        /// What is wrong with it.
        message: String,
    },
    /// Two entries share an id.
    #[error("duplicate {kind} id {id}")]
    DuplicateId {
        /// Which list.
        kind: IdKind,
        /// The repeated id.
        id: String,
    },
}

/// List an id belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    /// `project.scenes`.
    Scene,
    /// `project.sources`.
    Source,
    /// `project.assets`.
    Asset,
    /// `audioMixer.channels`.
    Channel,
    /// `project.transitions`.
    Transition,
    /// `scene.elements`.
    Element,
    /// `scene.groups`.
    Group,
    /// `project.studio.cameras`.
    StudioCamera,
    /// `project.studio.people`.
    Person,
    /// `project.studio.microphones`.
    Microphone,
}

impl IdKind {
    /// Name used in messages and `details.kind`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scene => "scene",
            Self::Source => "source",
            Self::Asset => "asset",
            Self::Channel => "channel",
            Self::Transition => "transition",
            Self::Element => "element",
            Self::Group => "group",
            Self::StudioCamera => "studio_camera",
            Self::Person => "person",
            Self::Microphone => "microphone",
        }
    }
}

impl std::fmt::Display for IdKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ParseError {
    /// Builds a structure error from `serde_path_to_error` output under `prefix`.
    pub(crate) fn structure(prefix: &str, error: serde_path_to_error::Error<serde_json::Error>) -> Self {
        let outer = error.path().to_string();
        let message = error.into_inner().to_string();
        let (nested, rest) = split_nested(&message);
        let path = join_path(
            std::iter::once(prefix)
                .chain(std::iter::once(outer.as_str()))
                .chain(nested),
        );
        Self::Structure {
            path,
            message: rest.to_owned(),
        }
    }
}

impl From<ParseError> for ErrorPayload {
    fn from(error: ParseError) -> Self {
        let mut details = Map::new();
        match &error {
            ParseError::UnsupportedFormat { found } => {
                details.insert("formatVersion".to_owned(), found.clone());
                details.insert("supported".to_owned(), json!(SUPPORTED_FORMAT_VERSIONS));
            }
            ParseError::Structure { path, .. } => {
                details.insert("path".to_owned(), json!(path));
            }
            ParseError::DuplicateId { kind, id } => {
                details.insert("kind".to_owned(), json!(kind.as_str()));
                details.insert("id".to_owned(), json!(id));
            }
        }
        Self {
            code: ErrorCode::InvalidProject,
            message: error.to_string(),
            details: Some(details),
        }
    }
}
