//! Download of the installer, checked by size and SHA-256.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::api::Fetch;
use crate::fetch::get_following;
use crate::release::{AllowList, AssetPlan, MAX_CHECKSUM_BYTES, SetupAsset, parse_checksum};
use crate::update::UpdateError;

const PREFIX: &str = "moonbase-bridge-";
const SETUP_SUFFIX: &str = "-setup.exe";
const PART_SUFFIX: &str = ".part";

/// A downloaded installer that passed the size and hash checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The finished file.
    pub path: PathBuf,
    /// Its size.
    pub size: u64,
    /// Its SHA-256, lowercase hex.
    pub sha256: String,
}

struct HashWriter {
    file: File,
    hasher: Sha256,
    written: u64,
}

impl Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn io_error(err: &io::Error) -> UpdateError {
    UpdateError::Io(err.to_string())
}

fn name_ok(name: &str) -> bool {
    name.starts_with(PREFIX)
        && name.ends_with(SETUP_SUFFIX)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Reads the `.sha256` file and cross-checks it with the API digest.
fn expected_hash(fetch: &dyn Fetch, allow: &AllowList, setup: &SetupAsset) -> Result<String, UpdateError> {
    if !allow.allows_download(&setup.checksum_url) {
        return Err(UpdateError::NotAllowed(setup.checksum_url.clone()));
    }
    let mut body = Vec::new();
    get_following(
        fetch,
        allow,
        &setup.checksum_url,
        &[],
        &mut body,
        MAX_CHECKSUM_BYTES,
        &mut |_| {},
    )?;
    let text = std::str::from_utf8(&body).map_err(|_| UpdateError::Verify("checksum file is not text".to_owned()))?;
    let hash = parse_checksum(text, &setup.name)
        .ok_or_else(|| UpdateError::Verify("checksum file has the wrong format".to_owned()))?;
    if let Some(digest) = &setup.digest
        && *digest != hash
    {
        return Err(UpdateError::Verify(
            "checksum file disagrees with the release digest".to_owned(),
        ));
    }
    Ok(hash)
}

fn fetch_part(
    fetch: &dyn Fetch,
    allow: &AllowList,
    setup: &SetupAsset,
    part: &Path,
    progress: &mut dyn FnMut(u64),
) -> Result<(u64, String), UpdateError> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(part)
        .map_err(|err| io_error(&err))?;
    let mut writer = HashWriter {
        file,
        hasher: Sha256::new(),
        written: 0,
    };
    get_following(fetch, allow, &setup.url, &[], &mut writer, setup.size, progress)?;
    writer.flush().map_err(|err| io_error(&err))?;
    writer.file.sync_all().map_err(|err| io_error(&err))?;
    Ok((writer.written, hex(&writer.hasher.finalize())))
}

/// Downloads the installer of `plan` to `dir`, checks size and SHA-256, and returns the path of
/// the finished file; `progress` gets the bytes so far.
///
/// The file is written as `{name}.part`, hashed while it streams, and renamed only when it has
/// exactly the size of the asset and the hash of the `.sha256` file (which must agree with the
/// API digest). A failed download leaves no `.part` behind.
pub fn download_verified(
    fetch: &dyn Fetch,
    allow: &AllowList,
    plan: &AssetPlan,
    dir: &Path,
    progress: &mut dyn FnMut(u64),
) -> Result<Verified, UpdateError> {
    let setup = plan
        .setup
        .as_ref()
        .ok_or_else(|| UpdateError::BadResponse("this release has no installer".to_owned()))?;
    if !name_ok(&setup.name) {
        return Err(UpdateError::NotAllowed(setup.name.clone()));
    }
    if !allow.allows_download(&setup.url) {
        return Err(UpdateError::NotAllowed(setup.url.clone()));
    }
    let expected = expected_hash(fetch, allow, setup)?;
    fs::create_dir_all(dir).map_err(|err| io_error(&err))?;
    let part = dir.join(format!("{}{PART_SUFFIX}", setup.name));
    let result = fetch_part(fetch, allow, setup, &part, progress);
    let outcome = result.and_then(|(size, sha256)| {
        if size != setup.size {
            return Err(UpdateError::Verify(format!(
                "size is {size} bytes, expected {}",
                setup.size
            )));
        }
        if sha256 != expected {
            return Err(UpdateError::Verify("SHA-256 does not match".to_owned()));
        }
        let path = dir.join(&setup.name);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_error(&err)),
        }
        fs::rename(&part, &path).map_err(|err| io_error(&err))?;
        Ok(Verified { path, size, sha256 })
    });
    if outcome.is_err() {
        let _ = fs::remove_file(&part);
    }
    outcome
}

/// Hashes the finished file again, right before it is run.
pub fn reverify(file: &Verified) -> Result<(), UpdateError> {
    let mut input = File::open(&file.path).map_err(|err| io_error(&err))?;
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let n = input.read(&mut buf).map_err(|err| io_error(&err))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    if size != file.size || hex(&hasher.finalize()) != file.sha256 {
        return Err(UpdateError::Verify("the file changed after the download".to_owned()));
    }
    Ok(())
}

/// Deletes old `moonbase-bridge-*-setup.exe` and `moonbase-bridge-*.part` files in `dir` (not
/// recursive, regular files only).
pub fn cleanup(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if kind.is_file() && name.starts_with(PREFIX) && (name.ends_with(SETUP_SUFFIX) || name.ends_with(PART_SUFFIX)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::fake::{FakeFetch, Reply};
    use crate::release::Release;
    use pretty_assertions::assert_eq;

    const NAME: &str = "moonbase-bridge-0.1.1-windows-x64-setup.exe";
    const BASE: &str = "https://github.com/Moonbase-Systems/moonbase-bridge/releases/download/v0.1.1";
    const CDN: &str = "https://release-assets.githubusercontent.com/blob/1?sig=x";

    fn data() -> Vec<u8> {
        (0..5000_u32).map(|n| u8::try_from(n % 251).expect("byte")).collect()
    }

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    fn plan_for(bytes: &[u8], digest: Option<String>) -> AssetPlan {
        let release: Release =
            serde_json::from_str(include_str!("../tests/fixtures/release-0.1.1.json")).expect("fixture");
        let mut plan = crate::release::plan(&release, "x64");
        let setup = plan.setup.as_mut().expect("setup");
        setup.size = bytes.len() as u64;
        setup.digest = digest;
        plan
    }

    fn fetch_for(bytes: &[u8], checksum: &str) -> FakeFetch {
        FakeFetch::default()
            .route(
                &format!("{BASE}/{NAME}.sha256"),
                Reply::status(200, checksum.as_bytes()),
            )
            .route(&format!("{BASE}/{NAME}"), Reply::redirect(302, CDN))
            .route(CDN, Reply::status(200, bytes))
    }

    fn run(fetch: &FakeFetch, plan: &AssetPlan, dir: &Path) -> Result<Verified, UpdateError> {
        download_verified(fetch, &AllowList::github(), plan, dir, &mut |_| {})
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("dir")
            .map(|e| e.expect("entry").file_name().into_string().expect("utf8"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn downloads_verifies_and_renames() {
        let bytes = data();
        let hash = sha(&bytes);
        let fetch = fetch_for(&bytes, &format!("{hash}  {NAME}\n"));
        let dir = tempfile::tempdir().expect("tmp");
        let mut last = 0;
        let got = download_verified(
            &fetch,
            &AllowList::github(),
            &plan_for(&bytes, Some(hash.clone())),
            &dir.path().join("updates"),
            &mut |n| last = n,
        )
        .expect("downloaded");
        assert_eq!(last, bytes.len() as u64);
        assert_eq!(got.sha256, hash);
        assert_eq!(got.size, bytes.len() as u64);
        assert_eq!(got.path, dir.path().join("updates").join(NAME));
        assert_eq!(fs::read(&got.path).expect("file"), bytes);
        assert_eq!(files(&dir.path().join("updates")), [NAME]);
        reverify(&got).expect("still good");
        // Checksum first, then the asset through its redirect.
        assert_eq!(
            fetch.urls(),
            [
                format!("{BASE}/{NAME}.sha256"),
                format!("{BASE}/{NAME}"),
                CDN.to_owned()
            ]
        );
        // The last progress report is the full size.
    }

    #[test]
    fn works_without_a_digest_and_replaces_an_old_file() {
        let bytes = data();
        let fetch = fetch_for(&bytes, &format!("{}  {NAME}\r\n", sha(&bytes)));
        let dir = tempfile::tempdir().expect("tmp");
        fs::write(dir.path().join(NAME), b"old").expect("old");
        let got = run(&fetch, &plan_for(&bytes, None), dir.path()).expect("downloaded");
        assert_eq!(fs::read(got.path).expect("file"), bytes);
    }

    #[test]
    fn reverify_catches_a_changed_file() {
        let bytes = data();
        let fetch = fetch_for(&bytes, &format!("{}  {NAME}\n", sha(&bytes)));
        let dir = tempfile::tempdir().expect("tmp");
        let got = run(&fetch, &plan_for(&bytes, None), dir.path()).expect("downloaded");
        let mut changed = bytes.clone();
        changed[10] ^= 1;
        fs::write(&got.path, &changed).expect("write");
        assert!(matches!(reverify(&got), Err(UpdateError::Verify(_))));
        fs::remove_file(&got.path).expect("rm");
        assert!(matches!(reverify(&got), Err(UpdateError::Io(_))));
    }

    #[test]
    fn hash_mismatch_deletes_everything() {
        let bytes = data();
        let wrong = sha(b"something else");
        let fetch = fetch_for(&bytes, &format!("{wrong}  {NAME}\n"));
        let dir = tempfile::tempdir().expect("tmp");
        let err = run(&fetch, &plan_for(&bytes, None), dir.path()).expect_err("mismatch");
        assert!(matches!(err, UpdateError::Verify(_)));
        assert_eq!(files(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn a_mismatch_keeps_an_older_good_file() {
        let bytes = data();
        let fetch = fetch_for(&bytes, &format!("{}  {NAME}\n", sha(b"x")));
        let dir = tempfile::tempdir().expect("tmp");
        fs::write(dir.path().join(NAME), b"old").expect("old");
        run(&fetch, &plan_for(&bytes, None), dir.path()).expect_err("mismatch");
        assert_eq!(files(dir.path()), [NAME]);
    }

    #[test]
    fn size_mismatch_fails_before_the_rename() {
        let bytes = data();
        let hash = sha(&bytes);
        let fetch = fetch_for(&bytes, &format!("{hash}  {NAME}\n"));
        let dir = tempfile::tempdir().expect("tmp");
        let mut plan = plan_for(&bytes, None);
        // The asset claims more than the server sends.
        plan.setup.as_mut().expect("setup").size += 1;
        let err = run(&fetch, &plan, dir.path()).expect_err("short");
        assert!(matches!(err, UpdateError::Verify(_)));
        assert_eq!(files(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn more_than_the_asset_size_is_refused() {
        let bytes = data();
        let fetch = fetch_for(&bytes, &format!("{}  {NAME}\n", sha(&bytes)));
        let dir = tempfile::tempdir().expect("tmp");
        let mut plan = plan_for(&bytes, None);
        plan.setup.as_mut().expect("setup").size -= 1;
        assert!(run(&fetch, &plan, dir.path()).is_err());
        assert_eq!(files(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn network_failure_leaves_no_part_file() {
        let bytes = data();
        let fetch = FakeFetch::default()
            .route(
                &format!("{BASE}/{NAME}.sha256"),
                Reply::status(200, format!("{}  {NAME}\n", sha(&bytes)).as_bytes()),
            )
            .route(&format!("{BASE}/{NAME}"), Reply::Timeout);
        let dir = tempfile::tempdir().expect("tmp");
        let err = run(&fetch, &plan_for(&bytes, None), dir.path()).expect_err("timeout");
        assert!(matches!(err, UpdateError::Network(_)));
        assert_eq!(files(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn bad_checksum_files_stop_before_the_download() {
        let bytes = data();
        let hash = sha(&bytes);
        for text in [
            format!("{hash}  other.exe\n"),
            format!("{hash}\n"),
            format!("{hash}  {NAME}\n{hash}  {NAME}\n"),
            "not a checksum".to_owned(),
        ] {
            let fetch = fetch_for(&bytes, &text);
            let dir = tempfile::tempdir().expect("tmp");
            let err = run(&fetch, &plan_for(&bytes, None), dir.path()).expect_err("bad file");
            assert!(matches!(err, UpdateError::Verify(_)), "{text:?}");
            assert_eq!(fetch.urls().len(), 1, "the installer is not fetched");
            assert_eq!(files(dir.path()), Vec::<String>::new());
        }
    }

    #[test]
    fn a_digest_that_disagrees_with_the_checksum_file_fails() {
        let bytes = data();
        let fetch = fetch_for(&bytes, &format!("{}  {NAME}\n", sha(&bytes)));
        let dir = tempfile::tempdir().expect("tmp");
        let plan = plan_for(&bytes, Some(sha(b"other")));
        let err = run(&fetch, &plan, dir.path()).expect_err("disagree");
        assert!(matches!(err, UpdateError::Verify(_)));
        assert_eq!(fetch.urls().len(), 1);
    }

    #[test]
    fn a_disallowed_redirect_stops_the_download() {
        let bytes = data();
        let fetch = FakeFetch::default()
            .route(
                &format!("{BASE}/{NAME}.sha256"),
                Reply::status(200, format!("{}  {NAME}\n", sha(&bytes)).as_bytes()),
            )
            .route(
                &format!("{BASE}/{NAME}"),
                Reply::redirect(302, "http://objects.githubusercontent.com/x"),
            )
            .route("http://objects.githubusercontent.com/x", Reply::status(200, &bytes));
        let dir = tempfile::tempdir().expect("tmp");
        let err = run(&fetch, &plan_for(&bytes, None), dir.path()).expect_err("refused");
        assert!(matches!(err, UpdateError::NotAllowed(_)));
        assert_eq!(files(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn urls_and_names_outside_the_release_are_refused() {
        let bytes = data();
        let fetch = FakeFetch::default();
        let dir = tempfile::tempdir().expect("tmp");
        let mut plan = plan_for(&bytes, None);
        plan.setup.as_mut().expect("setup").url = "https://objects.githubusercontent.com/x".to_owned();
        assert!(matches!(
            run(&fetch, &plan, dir.path()),
            Err(UpdateError::NotAllowed(_))
        ));
        let mut plan = plan_for(&bytes, None);
        plan.setup.as_mut().expect("setup").checksum_url = "https://evil.example/x.sha256".to_owned();
        assert!(matches!(
            run(&fetch, &plan, dir.path()),
            Err(UpdateError::NotAllowed(_))
        ));
        for name in [
            "../moonbase-bridge-0.1.1-setup.exe",
            "evil.exe",
            "moonbase-bridge-x/setup-setup.exe",
            "moonbase-bridge-x-setup.exe ",
        ] {
            let mut plan = plan_for(&bytes, None);
            plan.setup.as_mut().expect("setup").name = name.to_owned();
            assert!(
                matches!(run(&fetch, &plan, dir.path()), Err(UpdateError::NotAllowed(_))),
                "{name}"
            );
        }
        let mut plan = plan_for(&bytes, None);
        plan.setup = None;
        assert!(matches!(
            run(&fetch, &plan, dir.path()),
            Err(UpdateError::BadResponse(_))
        ));
        assert!(fetch.urls().is_empty());
    }

    #[test]
    fn cleanup_removes_only_old_installers_and_parts() {
        let dir = tempfile::tempdir().expect("tmp");
        for name in [
            "moonbase-bridge-0.1.0-windows-x64-setup.exe",
            "moonbase-bridge-0.1.1-windows-x64-setup.exe.part",
            "keep.txt",
            "other-setup.exe",
            "moonbase-bridge-0.1.0.zip",
        ] {
            fs::write(dir.path().join(name), b"x").expect("file");
        }
        fs::create_dir(dir.path().join("moonbase-bridge-dir-setup.exe")).expect("dir");
        fs::create_dir(dir.path().join("sub")).expect("dir");
        fs::write(dir.path().join("sub").join("moonbase-bridge-1-setup.exe"), b"x").expect("file");
        cleanup(dir.path());
        assert_eq!(
            files(dir.path()),
            [
                "keep.txt",
                "moonbase-bridge-0.1.0.zip",
                "moonbase-bridge-dir-setup.exe",
                "other-setup.exe",
                "sub"
            ]
        );
        assert!(dir.path().join("sub").join("moonbase-bridge-1-setup.exe").exists());
        cleanup(&dir.path().join("missing"));
    }
}
