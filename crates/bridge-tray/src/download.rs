//! Download of the installer, checked by size and SHA-256.

use std::path::{Path, PathBuf};

use crate::api::Fetch;
use crate::release::{AllowList, AssetPlan};
use crate::update::UpdateError;

/// Downloads the installer of `plan` to `dir`, checks size and SHA-256, and returns the path of
/// the finished file; `progress` gets the bytes so far.
pub fn download_verified(
    fetch: &dyn Fetch,
    allow: &AllowList,
    plan: &AssetPlan,
    dir: &Path,
    progress: &mut dyn FnMut(u64),
) -> Result<PathBuf, UpdateError> {
    let _ = (fetch, allow, plan, dir, progress);
    Err(UpdateError::Io("not implemented".to_owned()))
}

/// Deletes old `*-setup.exe` and `*.part` files in `dir` (not recursive).
pub fn cleanup(dir: &Path) {
    let _ = dir;
}
