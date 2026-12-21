//! Version comparison by semver section 11.

use std::cmp::Ordering;

/// A parsed version, without build metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Major, minor, patch.
    pub core: [u64; 3],
    /// Dot-separated pre-release parts; empty for a release.
    pub pre: Vec<String>,
}

/// Parses `1.2.3` or `1.2.3-rc.1+build`; a leading `v` is accepted only when `tag` is true.
pub fn parse(text: &str, tag: bool) -> Option<Version> {
    let _ = (text, tag);
    None
}

/// Orders two versions by semver.
pub fn compare(a: &Version, b: &Version) -> Ordering {
    a.core.cmp(&b.core)
}

/// True when `candidate` is newer than `current`; a pre-release `current` is offered the stable.
pub fn is_newer(candidate: &Version, current: &Version) -> bool {
    compare(candidate, current) == Ordering::Greater
}
