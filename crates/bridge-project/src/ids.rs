//! Identifiers from the project document.
//!
//! `SceneId`, `SourceId`, and `DeviceId` travel on the contract as well, so they come from
//! `bridge-contract`. The rest exist only inside the document.

use std::fmt;

use serde::Deserialize;

macro_rules! document_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

document_id! {
    /// `project.id`.
    ProjectId
}

document_id! {
    /// Scene element id. Unique inside one scene.
    ElementId
}

document_id! {
    /// Asset id.
    AssetId
}

document_id! {
    /// Group id inside one scene.
    GroupId
}

document_id! {
    /// Audio mixer channel id.
    ChannelId
}

document_id! {
    /// `audioMixer.overlay.sounds[].id`.
    OverlaySoundId
}

document_id! {
    /// Transition id.
    TransitionId
}

document_id! {
    /// Element or audio effect id.
    EffectId
}

document_id! {
    /// `project.studio.cameras[].id`.
    StudioCameraId
}

document_id! {
    /// `project.studio.people[].id`.
    PersonId
}

document_id! {
    /// `project.studio.microphones[].id`.
    MicrophoneId
}
