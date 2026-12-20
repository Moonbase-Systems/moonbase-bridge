//! Contract version exchanged when a session starts.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Version of the Studio ↔ Bridge contract.
///
/// A different major means the two sides cannot talk. Minor grows when a release
/// adds an optional field, an event, or a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    /// Incremented on a breaking change.
    pub major: u16,
    /// Incremented on a backwards-compatible addition.
    pub minor: u16,
}

impl Version {
    /// Returns whether a peer speaking `other` can talk to this side.
    ///
    /// Only the major number is compared. A higher minor on either side is still compatible.
    #[must_use]
    pub const fn is_compatible_with(self, other: Self) -> bool {
        self.major == other.major
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Version of this crate's contract.
///
/// The versioning rules in `docs/contract.md` are binding from `1.0` on: a new optional
/// field, event, or command bumps `minor`, a breaking change bumps `major`.
pub const CONTRACT_VERSION: Version = Version { major: 1, minor: 14 };

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_major_is_compatible() {
        let peer = Version {
            major: CONTRACT_VERSION.major,
            minor: CONTRACT_VERSION.minor + 1,
        };
        assert!(CONTRACT_VERSION.is_compatible_with(peer));
    }

    #[test]
    fn different_major_is_not_compatible() {
        let peer = Version {
            major: CONTRACT_VERSION.major + 1,
            minor: 0,
        };
        assert!(!CONTRACT_VERSION.is_compatible_with(peer));
    }

    #[test]
    fn displays_as_major_dot_minor() {
        assert_eq!(Version { major: 2, minor: 7 }.to_string(), "2.7");
    }

    #[test]
    fn serializes_as_major_and_minor() {
        let value = serde_json::to_value(Version { major: 0, minor: 2 }).expect("serialize version");
        assert_eq!(value, serde_json::json!({ "major": 0, "minor": 2 }));
    }
}
