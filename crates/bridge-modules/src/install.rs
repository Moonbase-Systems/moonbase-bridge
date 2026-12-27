//! Installing a package: download, check, extract and move in place in one step.
//!
//! Everything is made in `<root>/tmp/<id>-<nanoseconds>/`. The folder is renamed to
//! `<root>/<id>/<version>/` only after every file matched its pinned size and SHA-256 and the
//! manifest is written, so a reader never sees half a package.

use std::collections::BTreeSet;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::{error, info, warn};

use bridge_contract::module_error;

use crate::archive::{self, ArchiveError, Take};
use crate::catalog::{Package, Pinned};
use crate::fetch::{FetchError, Fetcher};

/// File name of the manifest inside an installed package.
pub const MANIFEST_FILE: &str = "manifest.json";
/// Every Bridge that uses the modules folder holds a shared lock on this file while it runs.
const LOCK_FILE: &str = ".lock";

/// An installed package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// `<root>/<id>/<version>`.
    pub dir: PathBuf,
    /// The first file of [`Package::extracted`].
    pub library: PathBuf,
}

impl Installed {
    /// A file of the package.
    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

/// Where a package is or will be: `<root>/<id>/<version>`. The folder is there only when the package
/// is whole.
pub fn target(root: &Path, package: &Package) -> PathBuf {
    root.join(package.id).join(&*package.version)
}

/// Why an install failed.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The download failed.
    #[error(transparent)]
    Fetch(#[from] FetchError),
    /// A file is not what was pinned.
    #[error("{name}: sha256 {got}, expected {expected}")]
    Checksum {
        /// File name.
        name: String,
        /// Pinned sum.
        expected: String,
        /// Sum of the file Bridge got.
        got: String,
    },
    /// The archive does not hold the expected file.
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    /// Bridge could not write the files.
    #[error("disk: {0}")]
    Disk(#[from] io::Error),
    /// The caller stopped the download.
    #[error("the download was stopped")]
    Stopped,
}

impl InstallError {
    /// The `module_error` code for Studio.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Fetch(FetchError::Write(_)) | Self::Disk(_) | Self::Archive(ArchiveError::Io(_)) => {
                module_error::DISK
            }
            Self::Fetch(FetchError::TooLong(_)) | Self::Checksum { .. } => module_error::CHECKSUM_MISMATCH,
            Self::Fetch(_) => module_error::NETWORK,
            Self::Archive(_) => module_error::ARCHIVE,
            Self::Stopped => module_error::INTERNAL,
        }
    }
}

/// Removes its folder when dropped, unless it was kept.
struct WorkDir {
    path: PathBuf,
    keep: bool,
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Installs one package into a modules folder.
pub struct Installer {
    root: PathBuf,
    package: Package,
    fetcher: Arc<dyn Fetcher>,
    /// Says to other Bridges that the folder is in use.
    used: Arc<File>,
}

impl std::fmt::Debug for Installer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Installer")
            .field("root", &self.root)
            .field("package", &self.package.id)
            .finish_non_exhaustive()
    }
}

/// Removes a path whatever it is, without following a link.
fn remove_any(path: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        fs::remove_dir_all(path)
    } else if kind.is_symlink() {
        // On Windows a link to a folder goes with `remove_dir`, not `remove_file`.
        fs::remove_file(path).or_else(|_| fs::remove_dir(path))
    } else {
        fs::remove_file(path)
    }
}

/// A real folder at `path`: a link or a file there is removed first, then the folder is made.
fn ensure_real_dir(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir()) {
        remove_any(path)?;
    }
    fs::create_dir_all(path)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Removes everything in `folder` but the entries named in `keep`. What cannot be removed stays and is logged.
fn remove_others(folder: &Path, keep: &[&str], what: &str) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if keep.iter().any(|keep| entry.file_name() == *keep) {
            continue;
        }
        let path = entry.path();
        if let Err(e) = remove_any(&path) {
            warn!(path = %path.display(), error = %e, "cannot remove {what}");
        }
    }
    Ok(())
}

/// Removes what earlier runs left: halves of downloads and other versions of the packages, except those
/// in `also`.
fn clean(root: &Path, packages: &[Package], also: &[String]) -> io::Result<()> {
    remove_others(&root.join("tmp"), &[], "a leftover of an earlier install")?;
    for package in packages {
        let folder = root.join(package.id);
        if fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir()) {
            let keep: Vec<&str> = also.iter().map(String::as_str).chain([&*package.version]).collect();
            remove_others(&folder, &keep, "an old version of a package")?;
        }
    }
    Ok(())
}

/// Marks the folder as used, and cleans it first when no other Bridge uses it: another one may be
/// downloading into `tmp`, or run an older version of a package.
fn use_folder(root: &Path, packages: &[Package], also: &[String]) -> io::Result<File> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(LOCK_FILE))?;
    match lock.try_lock() {
        Ok(()) => {
            clean(root, packages, also)?;
            lock.unlock()?;
        }
        Err(TryLockError::WouldBlock) => info!("another Bridge uses the modules folder; nothing is cleaned"),
        Err(TryLockError::Error(e)) => warn!(error = %e, "the modules folder cannot be locked; nothing is cleaned"),
    }
    // Waits only while another Bridge cleans.
    if let Err(e) = lock.lock_shared() {
        warn!(error = %e, "the modules folder is not marked as used");
    }
    Ok(lock)
}

/// The paths of everything in `dir` that is no folder, with `/`. `false` when it cannot be read.
fn collect(dir: &Path, prefix: &str, names: &mut BTreeSet<String>) -> bool {
    let Ok(read) = fs::read_dir(dir) else {
        return false;
    };
    for entry in read {
        let Ok((entry, kind)) = entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) else {
            return false;
        };
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if kind.is_dir() {
            if !collect(&entry.path(), &format!("{name}/"), names) {
                return false;
            }
        } else {
            names.insert(name);
        }
    }
    true
}

/// Size and SHA-256 of a file.
pub fn measure(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut size = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok((size, hex(&hasher.finalize())));
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
}

impl Installer {
    /// The installers of `packages`. `root` is the modules folder. Creates it and `tmp`, and removes
    /// what `tmp` holds and the other versions of the packages, unless another Bridge uses the folder.
    pub fn open_all(root: &Path, packages: Vec<Package>, fetcher: &Arc<dyn Fetcher>) -> io::Result<Vec<Self>> {
        Self::open_keeping(root, packages, &[], fetcher)
    }

    /// Like [`open_all`](Self::open_all), and the versions `also` of a package stay on the disk too.
    pub fn open_keeping(
        root: &Path,
        packages: Vec<Package>,
        also: &[String],
        fetcher: &Arc<dyn Fetcher>,
    ) -> io::Result<Vec<Self>> {
        fs::create_dir_all(root)?;
        ensure_real_dir(&root.join("tmp"))?;
        let used = Arc::new(use_folder(root, &packages, also)?);
        Ok(packages
            .into_iter()
            .map(|package| Self {
                root: root.to_owned(),
                package,
                fetcher: Arc::clone(fetcher),
                used: Arc::clone(&used),
            })
            .collect())
    }

    /// The same folder and downloader for another package, or another version of this one.
    pub(crate) fn with(&self, package: Package) -> Self {
        Self {
            root: self.root.clone(),
            package,
            fetcher: Arc::clone(&self.fetcher),
            used: Arc::clone(&self.used),
        }
    }

    pub(crate) fn fetcher(&self) -> &dyn Fetcher {
        &*self.fetcher
    }

    /// The package this installer manages.
    pub fn package(&self) -> &Package {
        &self.package
    }

    /// `root/<id>/<version>`.
    pub fn target(&self) -> PathBuf {
        target(&self.root, &self.package)
    }

    /// Every file a package holds, with the pinned size and SHA-256 (the manifest has none).
    fn expected(&self) -> Vec<(&str, u64, &str)> {
        let extracted = self.package.extracted.iter().map(|e| (&*e.name, e.size, &*e.sha256));
        let plain = self.package.plain.iter().map(|(name, p)| (&**name, p.size, &*p.sha256));
        extracted.chain(plain).collect()
    }

    fn installed(&self) -> Installed {
        let dir = self.target();
        Installed {
            library: self
                .package
                .extracted
                .first()
                .map_or_else(|| dir.clone(), |e| dir.join(&*e.name)),
            dir,
        }
    }

    fn matches(&self) -> bool {
        let dir = self.target();
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return false;
        }
        let mut names: BTreeSet<String> = BTreeSet::new();
        if !collect(&dir, "", &mut names) {
            return false;
        }
        let mut wanted: BTreeSet<String> = self.expected().iter().map(|(n, ..)| (*n).to_owned()).collect();
        wanted.insert(MANIFEST_FILE.to_owned());
        if names != wanted {
            return false;
        }
        for (name, size, sha) in self.expected() {
            let path = dir.join(name);
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                return false;
            }
            match measure(&path) {
                Ok((got_size, got_sha)) if got_size == size && got_sha == sha => {}
                _ => return false,
            }
        }
        let manifest = dir.join(MANIFEST_FILE);
        fs::symlink_metadata(&manifest).is_ok_and(|m| m.is_file())
            && fs::read(&manifest).is_ok_and(|b| serde_json::from_slice::<serde_json::Value>(&b).is_ok())
    }

    /// Whether every file is there with its pinned size. It reads none of them, so it is quick; only
    /// [`check`](Self::check) says that they are right.
    pub fn looks_complete(&self) -> bool {
        let dir = self.target();
        let size = |name: &str| {
            fs::symlink_metadata(dir.join(name))
                .ok()
                .filter(fs::Metadata::is_file)
                .map(|m| m.len())
        };
        size(MANIFEST_FILE).is_some()
            && self
                .expected()
                .iter()
                .all(|(name, wanted, _)| size(name) == Some(*wanted))
    }

    /// The package as it is on disk now: exactly the expected files, each with its pinned size and
    /// SHA-256. A partial or changed package is removed and gives `None`.
    pub fn check(&self) -> Option<Installed> {
        let dir = self.target();
        if fs::symlink_metadata(&dir).is_err() {
            return None;
        }
        if self.matches() {
            return Some(self.installed());
        }
        warn!(dir = %dir.display(), "the installed package does not match its pins; removing it");
        if let Err(e) = remove_any(&dir) {
            error!(dir = %dir.display(), error = %e, "cannot remove the damaged package");
        }
        None
    }

    fn download(
        &self,
        pinned: &Pinned,
        out: &Path,
        done: &mut u64,
        total: u64,
        progress: &mut dyn FnMut(u64, u64) -> ControlFlow<()>,
    ) -> Result<(), InstallError> {
        let mut file = File::create(out)?;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        let mut stopped = false;
        let fetched = self.fetcher.fetch(&pinned.url, pinned.size, &mut |chunk| {
            file.write_all(chunk)?;
            hasher.update(chunk);
            size += chunk.len() as u64;
            *done += chunk.len() as u64;
            if progress(*done, total).is_break() {
                stopped = true;
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
        if stopped {
            return Err(InstallError::Stopped);
        }
        fetched?;
        file.flush()?;
        let got = hex(&hasher.finalize());
        let name = out
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if size != pinned.size {
            return Err(InstallError::Checksum {
                name,
                expected: format!("{} bytes", pinned.size),
                got: format!("{size} bytes"),
            });
        }
        if got != pinned.sha256 {
            return Err(InstallError::Checksum {
                name,
                expected: pinned.sha256.to_string(),
                got,
            });
        }
        Ok(())
    }

    /// Downloads, checks and moves the package in place. `progress(done, total)` after every chunk;
    /// it can stop the download.
    pub fn install(&self, progress: &mut dyn FnMut(u64, u64) -> ControlFlow<()>) -> Result<Installed, InstallError> {
        let p = &self.package;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let work = WorkDir {
            path: self.root.join("tmp").join(format!("{}-{nanos}", p.id)),
            keep: false,
        };
        fs::create_dir_all(&work.path)?;
        let total = p.size_bytes();
        let mut done = 0_u64;

        let archive_path = work.path.join("archive.part");
        self.download(&p.archive, &archive_path, &mut done, total, progress)?;
        for (name, pinned) in &p.plain {
            self.download(pinned, &work.path.join(&**name), &mut done, total, progress)?;
        }

        let mut takes = Vec::new();
        for extracted in &p.extracted {
            let out = work.path.join(&*extracted.name);
            if let Some(folder) = out.parent() {
                fs::create_dir_all(folder)?;
            }
            takes.push(Take {
                entry: &extracted.entry,
                out,
                keep: extracted.keep,
            });
        }
        archive::extract(p.archive_kind, &archive_path, &takes)?;
        for (extracted, take) in p.extracted.iter().zip(&takes) {
            let (size, sha) = measure(&take.out)?;
            if size != extracted.size {
                return Err(InstallError::Checksum {
                    name: extracted.name.to_string(),
                    expected: format!("{} bytes", extracted.size),
                    got: format!("{size} bytes"),
                });
            }
            if sha != extracted.sha256 {
                return Err(InstallError::Checksum {
                    name: extracted.name.to_string(),
                    expected: extracted.sha256.to_string(),
                    got: sha,
                });
            }
        }
        fs::remove_file(&archive_path)?;

        let files: Vec<_> = self
            .expected()
            .into_iter()
            .map(|(name, size, sha)| serde_json::json!({ "name": name, "sha256": sha, "size": size }))
            .collect();
        let installed_at = OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default();
        let manifest = serde_json::json!({
            "id": p.id,
            "version": p.version,
            "platform": p.platform.label(),
            "installedAt": installed_at,
            "files": files,
        });
        let part = work.path.join("manifest.json.part");
        fs::write(&part, serde_json::to_vec_pretty(&manifest).map_err(io::Error::from)?)?;
        fs::rename(&part, work.path.join(MANIFEST_FILE))?;

        let target = self.target();
        if fs::symlink_metadata(&target).is_ok() {
            if self.matches() {
                // Another Bridge was faster, and may use it already.
                return Ok(self.installed());
            }
            remove_any(&target)?;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut work = work;
        match fs::rename(&work.path, &target) {
            Ok(()) => work.keep = true,
            Err(_) if self.matches() => {}
            Err(e) => return Err(e.into()),
        }
        Ok(self.installed())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! A fake fetcher and a package built from bytes, for the tests of this crate.

    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::catalog::{ArchiveKind, Extracted, Keep, Platform};

    /// Files of the fixture package.
    pub(crate) const MODEL_FILE: &str = "model.onnx";
    const MODEL_LICENSE_FILE: &str = "model-LICENSE.txt";
    const RUNTIME_LICENSE_FILE: &str = "runtime-LICENSE.txt";
    const RUNTIME_NOTICES_FILE: &str = "runtime-ThirdPartyNotices.txt";

    pub(crate) fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// Answers from a map; `None` is a network error. Counts calls and delivered chunks.
    #[derive(Default)]
    pub(crate) struct FakeFetcher {
        pub(crate) bodies: Mutex<HashMap<String, Option<Vec<u8>>>>,
        pub(crate) calls: AtomicUsize,
        pub(crate) chunks: AtomicUsize,
        /// The first this many calls fail with a network error.
        pub(crate) fail_first: AtomicUsize,
        /// Every address asked for.
        pub(crate) asked: Mutex<Vec<String>>,
    }

    impl FakeFetcher {
        pub(crate) fn put(&self, url: &str, body: Vec<u8>) {
            self.bodies.lock().expect("lock").insert(url.to_owned(), Some(body));
        }
    }

    impl Fetcher for FakeFetcher {
        fn fetch(
            &self,
            url: &str,
            max_bytes: u64,
            sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
        ) -> Result<(), FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.asked.lock().expect("lock").push(url.to_owned());
            if self.fail_first.load(Ordering::SeqCst) > 0 {
                self.fail_first.fetch_sub(1, Ordering::SeqCst);
                return Err(FetchError::Network("connection reset".to_owned()));
            }
            let body = self.bodies.lock().expect("lock").get(url).cloned().flatten();
            let Some(body) = body else {
                return Err(FetchError::Network("no route".to_owned()));
            };
            let mut total = 0_u64;
            for chunk in body.chunks(1000) {
                total += chunk.len() as u64;
                if total > max_bytes {
                    return Err(FetchError::TooLong(max_bytes));
                }
                self.chunks.fetch_add(1, Ordering::SeqCst);
                sink(chunk)?;
            }
            Ok(())
        }
    }

    pub(crate) struct Fixture {
        pub(crate) package: Package,
        pub(crate) fetcher: Arc<FakeFetcher>,
        pub(crate) model: Vec<u8>,
    }

    pub(crate) fn open(root: &Path, fx: &Fixture) -> Installer {
        let fetcher: Arc<dyn Fetcher> = fx.fetcher.clone();
        let mut installers = Installer::open_all(root, vec![fx.package.clone()], &fetcher).expect("open");
        installers.remove(0)
    }

    /// A Linux-style package of a few kilobytes.
    pub(crate) fn fixture() -> Fixture {
        let runtime = vec![7_u8; 2500];
        let license = b"licence of the runtime".to_vec();
        let notices = b"third party notices".to_vec();
        let model: Vec<u8> = (0..3500_u32).map(|i| (i % 251) as u8).collect();
        let model_license = b"licence of the model".to_vec();

        let mut archive = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(&mut archive, flate2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            for (name, data) in [
                ("top/lib/lib.so.1", &runtime),
                ("top/LICENSE", &license),
                ("top/Notices.txt", &notices),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, name, data.as_slice()).expect("append");
            }
            builder
                .into_inner()
                .expect("tar")
                .finish()
                .expect("gz")
                .flush()
                .expect("flush");
        }

        let extracted = |entry: &str, name: &str, data: &[u8]| Extracted {
            entry: entry.to_owned().into(),
            name: name.to_owned().into(),
            sha256: sha(data).into(),
            size: data.len() as u64,
            keep: Keep::Whole,
        };
        let pinned = |url: &str, data: &[u8]| Pinned {
            url: url.to_owned().into(),
            sha256: sha(data).into(),
            size: data.len() as u64,
        };

        let package = Package {
            id: "fixture",
            version: "1.0.0".into(),
            platform: Platform::LinuxX64,
            archive: pinned("https://github.com/test/ort.tgz", &archive),
            archive_kind: ArchiveKind::TarGz,
            extracted: vec![
                extracted("top/lib/lib.so.1", "lib.so.1", &runtime),
                extracted("top/LICENSE", RUNTIME_LICENSE_FILE, &license),
                extracted("top/Notices.txt", RUNTIME_NOTICES_FILE, &notices),
            ],
            plain: vec![
                (
                    MODEL_FILE.into(),
                    pinned("https://raw.githubusercontent.com/test/model.onnx", &model),
                ),
                (
                    MODEL_LICENSE_FILE.into(),
                    pinned("https://raw.githubusercontent.com/test/LICENSE", &model_license),
                ),
            ],
        };
        let fetcher = Arc::new(FakeFetcher::default());
        {
            let mut bodies = fetcher.bodies.lock().expect("lock");
            bodies.insert(package.archive.url.to_string(), Some(archive));
            bodies.insert(package.plain[0].1.url.to_string(), Some(model.clone()));
            bodies.insert(package.plain[1].1.url.to_string(), Some(model_license));
        }
        Fixture {
            package,
            fetcher,
            model,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use pretty_assertions::assert_eq;

    use super::testing::{MODEL_FILE, fixture, sha};
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn open(fx: &super::testing::Fixture, root: &Path) -> Installer {
        super::testing::open(root, fx)
    }

    #[test]
    fn installs_checks_and_moves_in_place() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let installer = open(&fx, dir.path());
        let mut last = (0, 0);
        let ready = installer
            .install(&mut |d, t| {
                last = (d, t);
                ControlFlow::Continue(())
            })
            .expect("install");
        assert_eq!(last.0, fx.package.size_bytes());
        assert_eq!(last.1, fx.package.size_bytes());
        assert_eq!(ready.dir, installer.target());
        assert_eq!(
            names(&ready.dir),
            vec![
                "lib.so.1".to_owned(),
                "manifest.json".to_owned(),
                "model-LICENSE.txt".to_owned(),
                "model.onnx".to_owned(),
                "runtime-LICENSE.txt".to_owned(),
                "runtime-ThirdPartyNotices.txt".to_owned(),
            ]
        );
        assert_eq!(fs::read(ready.file(MODEL_FILE)).expect("read"), fx.model);
        assert!(names(&dir.path().join("tmp")).is_empty());
    }

    #[test]
    fn a_wrong_checksum_leaves_nothing() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let url = &*fx.package.plain[0].1.url;
        {
            let mut bodies = fx.fetcher.bodies.lock().expect("lock");
            let body = bodies.get_mut(url).expect("model").as_mut().expect("body");
            body[10] ^= 1;
        }
        let installer = open(&fx, dir.path());
        let error = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect_err("changed byte");
        assert!(matches!(error, InstallError::Checksum { .. }));
        assert_eq!(error.code(), "checksum_mismatch");
        assert!(!installer.target().exists());
        assert!(names(&dir.path().join("tmp")).is_empty());
    }

    #[test]
    fn a_longer_body_is_refused_early() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let url = &*fx.package.plain[0].1.url;
        fx.fetcher
            .bodies
            .lock()
            .expect("lock")
            .get_mut(url)
            .expect("model")
            .as_mut()
            .expect("body")
            .extend([0; 1]);
        let installer = open(&fx, dir.path());
        let error = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect_err("too long");
        assert!(matches!(error, InstallError::Fetch(FetchError::TooLong(_))));
        assert_eq!(error.code(), "checksum_mismatch");
        // The archive, then the 3500 B model: 3 chunks of 1000 B were accepted, the 4th (500 B +
        // 1 B) crossed the limit and delivered nothing; the licence was never asked for.
        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), 2);
        assert!(!installer.target().exists());
    }

    #[test]
    fn a_network_error_then_a_retry_installs() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        fx.fetcher.fail_first.store(1, Ordering::SeqCst);
        let installer = open(&fx, dir.path());
        let error = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect_err("network");
        assert_eq!(error.code(), "network");
        assert!(names(&dir.path().join("tmp")).is_empty());
        installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect("second try");
    }

    #[test]
    fn a_missing_archive_entry_is_an_archive_error() {
        let mut fx = fixture();
        fx.package.extracted[0].entry = "top/lib/not-there.so".into();
        let dir = tempfile::tempdir().expect("dir");
        let installer = open(&fx, dir.path());
        let error = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect_err("missing");
        assert_eq!(error.code(), "archive");
        assert!(names(&dir.path().join("tmp")).is_empty());
    }

    #[test]
    fn check_after_a_restart_is_ready() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        open(&fx, dir.path())
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect("install");
        let again = open(&fx, dir.path());
        let installed = again.check().expect("ready");
        assert_eq!(installed.dir, again.target());
        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_changed_file_is_removed_at_check() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let installer = open(&fx, dir.path());
        assert!(!installer.looks_complete());
        let ready = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect("install");
        assert!(installer.looks_complete());
        let mut bytes = fs::read(ready.file(MODEL_FILE)).expect("read");
        bytes[0] ^= 1;
        fs::write(ready.file(MODEL_FILE), &bytes).expect("write");
        assert!(installer.looks_complete(), "it reads no file");
        assert_eq!(installer.check(), None);
        assert!(!installer.target().exists());
    }

    #[test]
    fn a_missing_or_extra_file_is_removed_at_check() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let installer = open(&fx, dir.path());
        let ready = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect("install");
        fs::write(ready.dir.join("extra.dll"), b"x").expect("write");
        assert_eq!(installer.check(), None);
        assert!(!installer.target().exists());

        let ready = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect("install again");
        fs::remove_file(ready.dir.join("manifest.json")).expect("remove");
        assert_eq!(installer.check(), None);
    }

    /// The browser engine keeps a file in a folder of its own.
    #[test]
    fn a_file_in_a_folder_belongs_to_the_package() {
        let mut fx = fixture();
        fx.package.extracted[1].name = "locales/one.pak".into();
        let dir = tempfile::tempdir().expect("dir");
        let installer = open(&fx, dir.path());
        let ready = installer
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect("install");
        assert!(ready.file("locales/one.pak").is_file());
        assert_eq!(ready.library, ready.dir.join("lib.so.1"));
        assert!(installer.check().is_some());
        fs::write(ready.dir.join("locales").join("one.pak"), b"half").expect("write");
        assert!(!installer.looks_complete());
        fs::write(ready.dir.join("locales").join("two.pak"), b"x").expect("write");
        assert_eq!(installer.check(), None, "a file more than the package has");
    }

    #[test]
    fn open_cleans_tmp_and_old_versions() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        open(&fx, dir.path())
            .install(&mut |_, _| ControlFlow::Continue(()))
            .expect("install");
        fs::create_dir_all(dir.path().join("tmp/x")).expect("tmp");
        fs::write(dir.path().join("tmp/x/part"), b"half").expect("write");
        fs::create_dir_all(dir.path().join("fixture/0.9.0")).expect("old");
        let installer = open(&fx, dir.path());
        assert!(names(&dir.path().join("tmp")).is_empty());
        assert_eq!(names(&dir.path().join("fixture")), vec!["1.0.0".to_owned()]);
        assert!(installer.check().is_some());
    }

    #[test]
    fn a_version_that_is_kept_stays() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        for version in ["0.8.0", "0.9.0"] {
            fs::create_dir_all(dir.path().join("fixture").join(version)).expect("old");
        }
        let fetcher: Arc<dyn Fetcher> = fx.fetcher.clone();
        let kept = ["0.9.0".to_owned()];
        Installer::open_keeping(dir.path(), vec![fx.package.clone()], &kept, &fetcher).expect("open");
        assert_eq!(names(&dir.path().join("fixture")), vec!["0.9.0".to_owned()]);
    }

    #[test]
    fn a_download_can_be_stopped() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let installer = open(&fx, dir.path());
        let error = installer
            .install(&mut |_, _| ControlFlow::Break(()))
            .expect_err("stopped");
        assert!(matches!(error, InstallError::Stopped));
        assert_eq!(fx.fetcher.chunks.load(Ordering::SeqCst), 1);
        assert!(names(&dir.path().join("tmp")).is_empty());
    }

    /// A second Bridge on another port, or one that ends at once because the port is taken.
    #[test]
    fn a_folder_in_use_is_not_cleaned() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let first = open(&fx, dir.path());
        fs::create_dir_all(dir.path().join("tmp/x")).expect("tmp");
        fs::write(dir.path().join("tmp/x/part"), b"half").expect("write");
        fs::create_dir_all(dir.path().join("fixture/0.9.0")).expect("old");
        let second = open(&fx, dir.path());
        assert_eq!(names(&dir.path().join("tmp")), vec!["x".to_owned()]);
        assert_eq!(names(&dir.path().join("fixture")), vec!["0.9.0".to_owned()]);
        drop(first);
        // The second one still uses it.
        let third = open(&fx, dir.path());
        assert_eq!(names(&dir.path().join("tmp")), vec!["x".to_owned()]);
        drop((second, third));
        let _last = open(&fx, dir.path());
        assert!(names(&dir.path().join("tmp")).is_empty());
        assert!(names(&dir.path().join("fixture")).is_empty());
    }

    #[test]
    fn a_package_that_another_bridge_installed_meanwhile_stays() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (first, second) = (open(&fx, dir.path()), open(&fx, dir.path()));
        let ready = first.install(&mut |_, _| ControlFlow::Continue(())).expect("first");
        let manifest = fs::read(ready.file(MANIFEST_FILE)).expect("manifest");
        let again = second.install(&mut |_, _| ControlFlow::Continue(())).expect("second");
        assert_eq!(again, ready);
        assert_eq!(fs::read(ready.file(MANIFEST_FILE)).expect("manifest"), manifest);
        assert!(names(&dir.path().join("tmp")).is_empty());
    }

    #[test]
    fn the_sum_helper_agrees_with_the_known_value() {
        assert_eq!(
            sha(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}

#[cfg(all(test, unix))]
mod link_tests {
    use super::testing::fixture;
    use super::*;

    #[test]
    fn a_link_in_place_of_tmp_is_removed_not_followed() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let outside = tempfile::tempdir().expect("outside");
        fs::write(outside.path().join("keep.txt"), b"mine").expect("write");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("tmp")).expect("link");
        super::testing::open(dir.path(), &fx);
        assert!(outside.path().join("keep.txt").exists());
        assert!(fs::symlink_metadata(dir.path().join("tmp")).expect("tmp").is_dir());
    }

    #[test]
    fn a_link_in_place_of_the_package_is_removed_at_check() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let outside = tempfile::tempdir().expect("outside");
        let installer = super::testing::open(dir.path(), &fx);
        fs::create_dir_all(installer.target().parent().expect("parent")).expect("parent");
        std::os::unix::fs::symlink(outside.path(), installer.target()).expect("link");
        assert_eq!(installer.check(), None);
        assert!(fs::symlink_metadata(installer.target()).is_err());
        assert!(outside.path().exists());
    }
}
