//! Identifiers carried on the wire as strings.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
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

string_id! {
    /// Id Studio assigns to a command, for example `c-42`.
    ///
    /// Bridge copies it onto the single `ack` or `error` that answers the command.
    RequestId
}

string_id! {
    /// Scene id from the project document.
    SceneId
}

string_id! {
    /// Device id reported by Bridge.
    ///
    /// On Windows this is a Media Foundation symbolic link. On Linux it is a path such as
    /// `/dev/v4l/by-id/...`. Studio stores the id and sends it back unchanged.
    DeviceId
}

string_id! {
    /// Source id from the project document.
    SourceId
}
