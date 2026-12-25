//! The folder a browser engine keeps its files in: private, and empty at every start.

use std::io::{Error, ErrorKind};
use std::path::{Component, Path};
use std::time::Duration;

/// The file that marks a folder as the one this program made for the browser.
const MARKER: &str = ".moonbase-browser-data";

/// Empties the user data folder before the browser starts, and makes it if it is not there.
///
/// Only an own folder is emptied: it holds the marker file, or nothing at all. The path must be
/// absolute, without `.` or `..`, and not a root; the folder itself may not be a link. Inside, a
/// link (a junction or a symbolic link) is removed and never followed.
pub(crate) fn prepare_data_folder(folder: &Path) -> std::io::Result<()> {
    let refuse = |why: &str| Err(Error::new(ErrorKind::InvalidInput, why.to_owned()));
    if folder.as_os_str().is_empty() {
        return refuse("the data folder has no path");
    }
    if !folder.is_absolute() {
        return refuse("the data folder path is not absolute");
    }
    if folder
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return refuse("the data folder path holds . or ..");
    }
    if folder.parent().is_none() {
        return refuse("the data folder is a root");
    }
    let marker = folder.join(MARKER);
    match std::fs::symlink_metadata(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            create(folder)?;
            return std::fs::write(&marker, b"");
        }
        Err(error) => return Err(error),
        Ok(meta) => {
            if is_link(&meta) || !meta.is_dir() {
                return refuse("the data folder is a link or not a folder");
            }
        }
    }
    let own = std::fs::symlink_metadata(&marker).is_ok_and(|meta| meta.is_file() && !is_link(&meta));
    if !own && std::fs::read_dir(folder)?.next().is_some() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "the data folder is not empty and was not made for the browser",
        ));
    }
    // A leftover browser process may hold a file for a moment.
    let mut tries = 0;
    loop {
        match empty(folder, true) {
            Ok(()) => break,
            Err(error) if tries >= 5 => return Err(error),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    std::fs::write(&marker, b"")
}

/// A symbolic link, a junction or any other reparse point.
#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// A link that stands for a folder: a junction or a symbolic link to one. It goes with `remove_dir`.
#[cfg(windows)]
fn is_directory_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
}

/// Elsewhere every link is a file.
#[cfg(not(windows))]
fn is_directory_link(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Makes a folder that is not there. On Unix nobody but the user can look inside.
fn create(folder: &Path) -> std::io::Result<()> {
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        let mut private = builder;
        std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
        private
    };
    builder.create(folder)
}

/// Removes what is in `folder`, and keeps the marker of the top folder.
fn empty(folder: &Path, top: bool) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if top && entry.file_name() == MARKER {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if is_link(&meta) {
            // The link itself, never what it points at.
            if is_directory_link(&meta) {
                std::fs::remove_dir(&path)?;
            } else {
                std::fs::remove_file(&path)?;
            }
        } else if meta.is_dir() {
            empty(&path, false)?;
            std::fs::remove_dir(&path)?;
        } else if let Err(error) = std::fs::remove_file(&path) {
            remove_read_only(&path, &meta, error)?;
        }
    }
    Ok(())
}

/// A read only file keeps itself on Windows.
#[cfg(windows)]
fn remove_read_only(path: &Path, meta: &std::fs::Metadata, _error: Error) -> std::io::Result<()> {
    let mut permissions = meta.permissions();
    #[allow(clippy::permissions_set_readonly_false, reason = "all it does on Windows")]
    permissions.set_readonly(false);
    let _ = std::fs::set_permissions(path, permissions);
    std::fs::remove_file(path)
}

/// Elsewhere the rights of a file say nothing about removing it.
#[cfg(not(windows))]
fn remove_read_only(_path: &Path, _meta: &std::fs::Metadata, error: Error) -> std::io::Result<()> {
    Err(error)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    #[test]
    fn only_an_own_folder_is_emptied() {
        let base = tempfile::tempdir().expect("folder");
        // A folder that was never ours.
        let foreign = base.path().join("foreign");
        std::fs::create_dir_all(&foreign).expect("dir");
        std::fs::write(foreign.join("precious.txt"), "x").expect("file");
        let error = prepare_data_folder(&foreign).expect_err("a foreign folder is refused");
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert!(foreign.join("precious.txt").exists(), "a foreign file was removed");
        // A new folder, and an empty one, become ours.
        let fresh = base.path().join("deep").join("fresh");
        prepare_data_folder(&fresh).expect("a new folder");
        assert!(fresh.join(MARKER).exists());
        let mode = std::fs::metadata(&fresh).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "nobody else may look inside");
        let empty = base.path().join("empty");
        std::fs::create_dir_all(&empty).expect("dir");
        prepare_data_folder(&empty).expect("an empty folder");
        // Ours is emptied, the marker stays.
        std::fs::create_dir_all(fresh.join("a").join("b")).expect("dirs");
        std::fs::write(fresh.join("a").join("b").join("c.txt"), "x").expect("file");
        std::fs::write(fresh.join("d.txt"), "x").expect("file");
        prepare_data_folder(&fresh).expect("own folder");
        let left: Vec<_> = std::fs::read_dir(&fresh)
            .expect("read")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(left, [MARKER]);
        // Paths that are never emptied.
        for bad in ["", "data", "a/b", "/", "/tmp/../tmp", "/tmp/.."] {
            let error = prepare_data_folder(Path::new(bad)).expect_err(bad);
            assert_eq!(error.kind(), ErrorKind::InvalidInput, "{bad}");
        }
    }

    #[test]
    fn links_out_of_the_folder_are_not_followed() {
        let base = tempfile::tempdir().expect("folder");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(&outside).expect("dirs");
        std::fs::write(outside.join("precious.txt"), "x").expect("file");
        // A link inside our folder: the link goes, what it points at stays.
        let own = base.path().join("own");
        prepare_data_folder(&own).expect("own");
        symlink(&outside, own.join("link")).expect("link");
        symlink(outside.join("precious.txt"), own.join("file link")).expect("link");
        prepare_data_folder(&own).expect("emptied");
        assert!(std::fs::symlink_metadata(own.join("link")).is_err());
        assert!(std::fs::symlink_metadata(own.join("file link")).is_err());
        assert!(outside.join("precious.txt").exists(), "the link was followed");
        // Our folder itself is a link to a place that holds the marker: nothing is touched.
        std::fs::write(outside.join(MARKER), "").expect("marker");
        let linked = base.path().join("linked");
        symlink(&outside, &linked).expect("link");
        let error = prepare_data_folder(&linked).expect_err("a linked folder is refused");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(outside.join("precious.txt").exists(), "the folder link was followed");
    }
}
