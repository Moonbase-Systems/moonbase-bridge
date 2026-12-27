//! The versions of the browser engine (ADR-023): the list Bridge was built with, a newer signed one
//! from the project, and which of them this machine uses.
//!
//! The list says for every version where its archive is and what the size and SHA-256 of each file
//! are. A list that does not come with the program counts only with the signature of the project, so
//! neither the server of the list nor the one of the engine can hand Bridge other files. Its serial
//! number only grows: an older signed list is refused.

use std::collections::BTreeSet;
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use bridge_contract::{ModuleNextVersion, ModuleNotice, ModuleVersion, ModuleVersions, director_module, module_notice};

use crate::catalog::{ArchiveKind, Extracted, Keep, Package, Pinned, Platform, face_package, is_lower_hex_64};
use crate::fetch::{Fetcher, allowed};
use crate::install::{Installer, target};

/// Where the project publishes the signed list.
pub const LIST_URL: &str =
    "https://raw.githubusercontent.com/Moonbase-Systems/moonbase-bridge/browser-engines/linux-x86_64.json";
/// The public half of the key that signs the list (Ed25519). The private half is with the owner of the
/// project and in no repository.
pub const LIST_KEY: [u8; 32] = [
    0x10, 0x45, 0x99, 0xfe, 0x87, 0x7e, 0xdd, 0x17, 0x52, 0x78, 0xf5, 0x74, 0x45, 0xea, 0x7a, 0x74, 0x7d, 0x27, 0x3d,
    0x84, 0x20, 0xab, 0x39, 0x1e, 0x61, 0x3b, 0x7c, 0x22, 0xd5, 0x93, 0x92, 0xe1,
];
/// Stands before the list in what is signed, so that the signature is good for nothing else.
const SIGNED_FOR: &str = "moonbase-bridge browser engines v1\n";
/// The longest signed list Bridge reads.
pub(crate) const MOST_LIST_BYTES: u64 = 1024 * 1024;
/// How many versions the operator chooses from: the newest and two before it.
const OFFERED: usize = 3;
/// The most a version may take, downloaded or on the disk.
const MOST_BYTES: u64 = 2_000_000_000;
/// File name of what Bridge remembers, in the modules folder.
const STATE_FILE: &str = "browser-versions.json";
/// Held by the Bridge that owns [`STATE_FILE`].
const OWNER_FILE: &str = "browser-versions.lock";
/// How often a version may be on trial without an outcome: Bridge or the computer ended meanwhile.
const MOST_TRIALS: u32 = 2;

/// Why a list is not taken.
#[derive(Debug, thiserror::Error)]
pub enum ListError {
    /// It is no JSON of the expected form.
    #[error("the list cannot be read: {0}")]
    Unreadable(#[from] serde_json::Error),
    /// The project did not sign it.
    #[error("the signature of the list is wrong")]
    Signature,
    /// It says something no list may say.
    #[error("the list is not valid: {0}")]
    Invalid(String),
}

/// Three numbers, as versions of the engine and of Bridge have.
type Number = (u32, u32, u32);

fn number(version: &str) -> Option<Number> {
    let mut parts = version.split('.').map(|part| {
        let plain =
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part == "0" || !part.starts_with('0'));
        plain.then(|| part.parse().ok()).flatten()
    });
    let number = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(number)
}

/// The archive of a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineArchive {
    /// `https://` address on one of the known hosts.
    pub url: String,
    /// Lower-case hex SHA-256.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

/// A file Bridge takes out of the archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineFile {
    /// Path in the folder of the archive.
    pub entry: String,
    /// Path in the installed package.
    pub name: String,
    /// Lower-case hex SHA-256 of what is kept.
    pub sha256: String,
    /// Size of what is kept, in bytes.
    pub size: u64,
    /// Only the part of the library that a program loads is kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loaded_part_only: bool,
}

/// One version of the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineVersion {
    /// Version of the Chromium Embedded Framework.
    pub version: String,
    /// Version of Chromium in it.
    pub chromium: String,
    /// Nobody should use it any more. An entry is withdrawn, never removed: a Bridge that runs it still
    /// has to check its files.
    #[serde(default)]
    pub withdrawn: bool,
    /// The oldest Bridge whose helper runs it. `None`: every one that reads the list.
    #[serde(default)]
    pub min_bridge: Option<String>,
    /// The newest Bridge whose helper runs it. `None`: every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bridge: Option<String>,
    /// What is downloaded.
    pub archive: EngineArchive,
    /// The one folder in the archive.
    pub folder: String,
    /// The files taken out of it. The first is the library.
    pub files: Vec<EngineFile>,
}

/// A relative path without a way out of its folder.
fn is_plain_path(path: &str) -> bool {
    !path.contains(['\\', ':', '\0']) && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// How an archive is packed, by its name.
pub fn kind_of(url: &str) -> Option<ArchiveKind> {
    if url.ends_with(".tar.bz2") {
        Some(ArchiveKind::TarBz2)
    } else if url.ends_with(".tar.xz") {
        Some(ArchiveKind::TarXz)
    } else {
        None
    }
}

impl EngineVersion {
    fn check(&self) -> Result<(), String> {
        let wrong = |what: &str| Err(format!("{}: {what}", self.version));
        if number(&self.version).is_none() {
            return wrong("no version number");
        }
        let bridges = [&self.min_bridge, &self.max_bridge];
        if bridges.into_iter().flatten().any(|bridge| number(bridge).is_none()) {
            return wrong("minBridge or maxBridge is no version number");
        }
        if !allowed(&self.archive.url) || kind_of(&self.archive.url).is_none() {
            return wrong("the address of the archive");
        }
        if !is_plain_path(&self.folder) || self.folder.contains('/') {
            return wrong("the folder in the archive");
        }
        let mut names = BTreeSet::new();
        for file in &self.files {
            if !is_plain_path(&file.entry) || !is_plain_path(&file.name) || !names.insert(&file.name) {
                return wrong("the name of a file");
            }
        }
        if self.files.is_empty() {
            return wrong("no files");
        }
        let sums = self.files.iter().map(|file| (&file.sha256, file.size));
        for (sha256, size) in sums.chain([(&self.archive.sha256, self.archive.size)]) {
            if !is_lower_hex_64(sha256) || size == 0 || size > MOST_BYTES {
                return wrong("the sum or the size of a file");
            }
        }
        Ok(())
    }

    /// The package of this version.
    pub fn package(&self) -> Package {
        Package {
            id: director_module::BROWSER,
            version: self.version.clone().into(),
            platform: Platform::LinuxX64,
            archive: Pinned {
                url: self.archive.url.clone().into(),
                sha256: self.archive.sha256.clone().into(),
                size: self.archive.size,
            },
            archive_kind: kind_of(&self.archive.url).unwrap_or(ArchiveKind::TarXz),
            extracted: self
                .files
                .iter()
                .map(|file| Extracted {
                    entry: format!("{}/{}", self.folder, file.entry).into(),
                    name: file.name.clone().into(),
                    sha256: file.sha256.clone().into(),
                    size: file.size,
                    keep: if file.loaded_part_only {
                        Keep::Loaded
                    } else {
                        Keep::Whole
                    },
                })
                .collect(),
            plain: Vec::new(),
        }
    }

    fn may_run(&self, bridge: &str) -> bool {
        !self.withdrawn && number(bridge).is_none_or(|bridge| self.runs_with(bridge))
    }

    fn runs_with(&self, bridge: Number) -> bool {
        let limit = |version: &Option<String>| version.as_deref().and_then(number);
        limit(&self.min_bridge).is_none_or(|min| bridge >= min)
            && limit(&self.max_bridge).is_none_or(|max| bridge <= max)
    }
}

/// The versions of the engine the project tested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineList {
    /// Grows with every change.
    pub serial: u64,
    /// [`Platform::label`].
    pub platform: String,
    /// Newest first.
    pub versions: Vec<EngineVersion>,
}

/// What the project publishes: the text of the list, as it is signed.
#[derive(Debug, Serialize, Deserialize)]
struct Signed {
    list: String,
    /// Lower-case hex.
    signature: String,
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = text
        .chars()
        .map(|c| c.to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
        .collect();
    let digits = digits.filter(|digits| digits.len() % 2 == 0)?;
    Some(digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect())
}

#[cfg(target_arch = "x86_64")]
fn is_signed(message: &[u8], signature: &[u8], key: &[u8; 32]) -> bool {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(message, signature)
        .is_ok()
}

/// There is no engine for other processors, so there is no list to check.
#[cfg(not(target_arch = "x86_64"))]
fn is_signed(_message: &[u8], _signature: &[u8], _key: &[u8; 32]) -> bool {
    false
}

impl EngineList {
    /// The list this Bridge was built with. A test reads it, so `None` cannot happen in a release.
    pub fn built_in() -> Option<Self> {
        Self::parse(include_str!("../engines/linux-x86_64.json"))
            .inspect_err(|why| error!(%why, "the built-in list of browser engines"))
            .ok()
    }

    /// Reads a list and checks what it says.
    pub fn parse(text: &str) -> Result<Self, ListError> {
        let list: Self = serde_json::from_str(text)?;
        let invalid = |what: String| Err(ListError::Invalid(what));
        if list.platform != Platform::LinuxX64.label() {
            return invalid(format!("it is for {}", list.platform));
        }
        if list.versions.is_empty() {
            return invalid("it is empty".to_owned());
        }
        for version in &list.versions {
            version.check().map_err(ListError::Invalid)?;
        }
        let numbers: Vec<_> = list.versions.iter().map(|version| number(&version.version)).collect();
        if !numbers.is_sorted_by(|newer, older| newer > older) {
            return invalid("the versions are not sorted".to_owned());
        }
        Ok(list)
    }

    /// Reads what the project published, if `key` signed it.
    pub fn open_signed(published: &str, key: &[u8; 32]) -> Result<Self, ListError> {
        let signed: Signed = serde_json::from_str(published)?;
        let signature = from_hex(&signed.signature).ok_or(ListError::Signature)?;
        let message = [SIGNED_FOR.as_bytes(), signed.list.as_bytes()].concat();
        if !is_signed(&message, &signature, key) {
            return Err(ListError::Signature);
        }
        Self::parse(&signed.list)
    }

    /// Whether `version` is on the list for this Bridge.
    fn runs(&self, version: &str, bridge: &str) -> bool {
        self.get(version).is_some_and(|entry| entry.may_run(bridge))
    }

    fn get(&self, version: &str) -> Option<&EngineVersion> {
        self.versions.iter().find(|entry| entry.version == version)
    }
}

/// A version that did not start here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Refused {
    version: String,
    /// The Bridge that tried it. Another one tries again.
    bridge: String,
}

/// A version that is on the disk and was not used yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Coming {
    version: String,
    /// Trials that began and had no outcome.
    trials: u32,
}

/// What stays on the disk between runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    chosen: Option<String>,
    /// The choice that was in effect before the last one, for a chosen version that does not start.
    settled: Option<String>,
    active: Option<String>,
    /// The version before `active`. Its files stay.
    previous: Option<String>,
    coming: Option<Coming>,
    refused: Vec<Refused>,
    notice: Option<ModuleNotice>,
    /// The newest signed list, as it was published. Its signature is checked at every start.
    published: Option<String>,
}

/// The versions of the engine on this machine.
#[derive(Debug)]
pub struct Versions {
    root: PathBuf,
    key: [u8; 32],
    bridge: String,
    list: EngineList,
    saved: Saved,
    /// Another Bridge that uses this folder owns what is remembered. This one then writes nothing there
    /// and updates only on command.
    owned_elsewhere: bool,
    /// Held as long as this Bridge owns it.
    _owner: Option<File>,
    on_disk: BTreeSet<String>,
    pub(crate) next: Option<ModuleNextVersion>,
}

/// Tries to own what is remembered in `root`. `Ok(None)`: another Bridge does.
fn own(root: &Path) -> io::Result<Option<File>> {
    std::fs::create_dir_all(root)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(OWNER_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

impl Versions {
    /// Reads what Bridge remembered in the modules folder `root`. `None` when there is no list at all.
    pub fn open(root: &Path, bridge: &str) -> Option<Self> {
        Some(Self::open_with(root, bridge, EngineList::built_in()?, LIST_KEY))
    }

    pub(crate) fn open_with(root: &Path, bridge: &str, built_in: EngineList, key: [u8; 32]) -> Self {
        let (owner, owned_elsewhere) = match own(root) {
            Ok(Some(file)) => (Some(file), false),
            Ok(None) => {
                info!("another Bridge uses the modules folder; it takes care of the browser engine");
                (None, true)
            }
            Err(error) => {
                warn!(%error, "the modules folder cannot be locked");
                (None, false)
            }
        };
        let saved: Saved = std::fs::read(root.join(STATE_FILE))
            .ok()
            .and_then(|text| {
                serde_json::from_slice(&text)
                    .inspect_err(|error| warn!(%error, "what Bridge remembered about the browser engine is lost"))
                    .ok()
            })
            .unwrap_or_default();
        let mut versions = Self {
            root: root.to_owned(),
            key,
            bridge: bridge.to_owned(),
            list: built_in,
            saved,
            owned_elsewhere,
            _owner: owner,
            on_disk: BTreeSet::new(),
            next: None,
        };
        if let Some(published) = versions.saved.published.take()
            && let Ok(list) = EngineList::open_signed(&published, &versions.key)
            && list.serial > versions.list.serial
        {
            versions.list = list;
            versions.saved.published = Some(published);
        }
        versions.look();
        if versions.active().is_none() {
            // Installed by a Bridge that remembered nothing.
            versions.saved.active = versions
                .list
                .versions
                .iter()
                .map(|entry| &entry.version)
                .find(|version| versions.on_disk.contains(*version))
                .cloned();
        }
        versions.settle();
        versions
    }

    /// Looks which versions have a folder. Whether the files in it are right is checked before one runs.
    fn look(&mut self) {
        let there = |entry: &&EngineVersion| target(&self.root, &entry.package()).is_dir();
        self.on_disk = self
            .list
            .versions
            .iter()
            .filter(there)
            .map(|entry| entry.version.clone())
            .collect();
    }

    fn save(&self) {
        if self.owned_elsewhere {
            return;
        }
        let part = self.root.join(format!("{STATE_FILE}.part"));
        let write = || -> io::Result<()> {
            std::fs::write(&part, serde_json::to_vec_pretty(&self.saved)?)?;
            std::fs::rename(&part, self.root.join(STATE_FILE))
        };
        if let Err(error) = write() {
            warn!(%error, "what Bridge knows about the browser engine was not saved");
        }
    }

    /// The version in use, or the one that was until its files broke.
    fn active(&self) -> Option<&EngineVersion> {
        self.list.get(self.saved.active.as_deref()?)
    }

    /// The version in use, else the one Bridge would install.
    pub fn current(&self) -> Option<&EngineVersion> {
        self.active().or_else(|| self.wanted())
    }

    fn may_run(&self, entry: &EngineVersion) -> bool {
        entry.may_run(&self.bridge)
    }

    /// What the operator chooses from: the newest versions and the chosen one, newest first.
    fn offered(&self) -> impl Iterator<Item = &EngineVersion> {
        self.list
            .versions
            .iter()
            .filter(|entry| self.may_run(entry))
            .enumerate()
            .filter(|(index, entry)| *index < OFFERED || self.saved.chosen.as_ref() == Some(&entry.version))
            .map(|(_, entry)| entry)
    }

    fn is_refused(&self, version: &str) -> bool {
        self.saved
            .refused
            .iter()
            .any(|refused| refused.version == version && refused.bridge == self.bridge)
    }

    /// The version this machine should use: the chosen one, else the newest that starts here.
    pub(crate) fn wanted(&self) -> Option<&EngineVersion> {
        match &self.saved.chosen {
            Some(chosen) => self.offered().find(|entry| entry.version == *chosen),
            None => self.offered().find(|entry| !self.is_refused(&entry.version)),
        }
    }

    /// The version to move to. `None` while the wanted one is in use.
    pub(crate) fn upcoming(&self) -> Option<&EngineVersion> {
        self.wanted()
            .filter(|wanted| self.saved.active.as_ref() != Some(&wanted.version))
    }

    /// Whether the operator chose a version.
    pub(crate) fn has_choice(&self) -> bool {
        self.saved.chosen.is_some()
    }

    /// Whether Bridge takes care of the engine without being asked, when updates are `automatic` or not:
    /// it goes on with what the operator chose, and leaves a version nobody should use.
    pub(crate) fn moves(&self, automatic: bool) -> bool {
        let leaves = || self.active().is_some_and(|entry| !self.may_run(entry));
        !self.owned_elsewhere && (automatic || self.has_choice() || leaves())
    }

    /// Whether another Bridge owns what is remembered.
    pub(crate) fn owned_elsewhere(&self) -> bool {
        self.owned_elsewhere
    }

    /// The versions that stay on the disk when Bridge cleans up.
    pub(crate) fn kept(&self) -> Vec<String> {
        let coming = self.saved.coming.as_ref().map(|coming| &coming.version);
        [&self.saved.active, &self.saved.previous, &self.saved.chosen]
            .into_iter()
            .flatten()
            .chain(coming)
            .cloned()
            .collect()
    }

    /// Brings what is remembered in line with the list. A version that is withdrawn, unknown or not for
    /// this Bridge is not chosen any more, and the operator hears about a withdrawn one.
    fn settle(&mut self) {
        let withdrawn = |version: &Option<String>| {
            let entry = self.list.get(version.as_deref()?)?;
            entry.withdrawn.then(|| entry.version.clone())
        };
        if let Some(version) = withdrawn(&self.saved.chosen).or_else(|| withdrawn(&self.saved.active)) {
            self.saved.notice = Some(ModuleNotice {
                code: module_notice::WITHDRAWN.to_owned(),
                version,
            });
        }
        if let Some(chosen) = self
            .saved
            .chosen
            .take_if(|chosen| !self.list.runs(chosen, &self.bridge))
        {
            info!(version = %chosen, "the chosen browser engine is not offered any more");
        }
        self.saved
            .settled
            .take_if(|settled| !self.list.runs(settled, &self.bridge));
        let upcoming = self.upcoming().map(|entry| entry.version.clone());
        self.next.take_if(|next| Some(&next.version) != upcoming.as_ref());
        self.saved
            .coming
            .take_if(|coming| Some(&coming.version) != upcoming.as_ref());
    }

    /// Takes a list the project published, when it is newer. Says whether anything changed.
    pub(crate) fn accept(&mut self, published: &str) -> Result<bool, ListError> {
        let list = EngineList::open_signed(published, &self.key)?;
        if list.serial <= self.list.serial {
            return Ok(false);
        }
        info!(serial = list.serial, newest = %list.versions[0].version, "a new list of browser engines");
        self.list = list;
        self.saved.published = Some(published.to_owned());
        self.look();
        self.settle();
        self.save();
        Ok(true)
    }

    /// The operator chose. `false` when that version is not offered.
    pub(crate) fn choose(&mut self, version: Option<String>) -> bool {
        if let Some(version) = &version {
            if !self.offered().any(|entry| entry.version == *version) {
                return false;
            }
            // Asked for by hand, it gets another chance.
            self.saved.refused.retain(|refused| refused.version != *version);
            self.saved.coming.take_if(|coming| coming.version == *version);
        }
        if self.upcoming().is_none() {
            self.saved.settled = self.saved.chosen.take();
        }
        self.saved.chosen = version;
        self.saved.notice = None;
        self.next = None;
        self.save();
        true
    }

    /// The files of `version` are here. They stay until it was tried, also when Bridge ends before that.
    pub(crate) fn arrived(&mut self, version: &str) {
        self.on_disk.insert(version.to_owned());
        if self
            .saved
            .coming
            .as_ref()
            .is_none_or(|coming| coming.version != version)
        {
            self.saved.coming = Some(Coming {
                version: version.to_owned(),
                trials: 0,
            });
            self.save();
        }
    }

    /// Writes down that `version` goes on trial. `false` when the trials before took Bridge down.
    pub(crate) fn begin_trial(&mut self, version: &str) -> bool {
        self.arrived(version);
        let Some(coming) = self.saved.coming.as_mut().filter(|coming| coming.trials < MOST_TRIALS) else {
            return false;
        };
        coming.trials += 1;
        self.save();
        true
    }

    /// The version on trial works and waits for its turn.
    pub(crate) fn passed(&mut self) {
        if let Some(coming) = &mut self.saved.coming {
            coming.trials = 0;
        }
        self.save();
    }

    /// `version` is in use from now on.
    pub(crate) fn activate(&mut self, version: &str) {
        self.on_disk.insert(version.to_owned());
        self.next = None;
        self.saved.coming = None;
        self.saved.refused.retain(|refused| refused.version != version);
        if self.saved.active.as_deref() != Some(version) {
            self.saved.previous = self.saved.active.replace(version.to_owned());
        }
        self.save();
    }

    /// `version` does not start here: Bridge stays with the one in use.
    pub(crate) fn refuse(&mut self, version: &str) {
        self.next = None;
        self.saved.coming = None;
        self.saved.refused.retain(|refused| refused.version != version);
        self.saved.refused.push(Refused {
            version: version.to_owned(),
            bridge: self.bridge.clone(),
        });
        if self.saved.chosen.as_deref() == Some(version) {
            self.saved.chosen = self.saved.settled.take().filter(|settled| settled != version);
        }
        self.saved.notice = Some(ModuleNotice {
            code: module_notice::DID_NOT_START.to_owned(),
            version: version.to_owned(),
        });
        self.save();
    }

    /// For `director.modules.state`.
    pub(crate) fn report(&self) -> ModuleVersions {
        ModuleVersions {
            chosen: self.saved.chosen.clone(),
            offered: self
                .offered()
                .map(|entry| ModuleVersion {
                    version: entry.version.clone(),
                    size_bytes: entry.archive.size,
                    installed: self.on_disk.contains(&entry.version),
                })
                .collect(),
            next: self.next.clone(),
            notice: self.saved.notice.clone(),
        }
    }
}

/// The packages of a platform with their installers, and the versions of the browser engine where it is
/// one of them. `bridge` is the version of Bridge.
pub fn open_packages(
    root: &Path,
    platform: Platform,
    bridge: &str,
    fetcher: &Arc<dyn Fetcher>,
) -> io::Result<(Vec<Installer>, Option<Versions>)> {
    let versions = (platform == Platform::LinuxX64)
        .then(|| Versions::open(root, bridge))
        .flatten();
    let engine = versions
        .as_ref()
        .and_then(Versions::current)
        .map(EngineVersion::package);
    let kept = versions.as_ref().map(Versions::kept).unwrap_or_default();
    let packages = std::iter::once(face_package(platform)).chain(engine).collect();
    let installers = Installer::open_keeping(root, packages, &kept, fetcher)?;
    Ok((installers, versions))
}

#[cfg(test)]
pub(crate) mod testing {
    //! Lists and signatures for the tests of this crate.

    use ring::signature::{Ed25519KeyPair, KeyPair};

    use super::*;
    use crate::catalog::is_lower_hex_64;

    /// A key only the tests have.
    pub(crate) fn key() -> (Ed25519KeyPair, [u8; 32]) {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).expect("seed");
        let public = pair.public_key().as_ref().try_into().expect("32 bytes");
        (pair, public)
    }

    pub(crate) fn publish(list: &EngineList) -> String {
        let list = serde_json::to_string(list).expect("json");
        let signature = key().0.sign(format!("{SIGNED_FOR}{list}").as_bytes());
        let signature = crate::install::hex(signature.as_ref());
        serde_json::to_string(&Signed { list, signature }).expect("json")
    }

    /// A version whose archive holds one small library, and the bytes of the archive.
    pub(crate) fn version(name: &str) -> (EngineVersion, Vec<u8>) {
        let library = format!("engine {name}").into_bytes();
        let options = lzma_rust2::XzOptions::with_preset(0);
        let encoder = lzma_rust2::XzWriter::new(Vec::new(), options).expect("xz");
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(library.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "top/Release/libcef.so", library.as_slice())
            .expect("append");
        let archive = builder.into_inner().expect("tar").finish().expect("xz");
        let sha = crate::install::testing::sha;
        let entry = EngineVersion {
            version: name.to_owned(),
            chromium: format!("{name}.1"),
            withdrawn: false,
            min_bridge: None,
            max_bridge: None,
            archive: EngineArchive {
                url: format!("https://cef-builds.spotifycdn.com/{name}.tar.xz"),
                sha256: sha(&archive),
                size: archive.len() as u64,
            },
            folder: "top".to_owned(),
            files: vec![EngineFile {
                entry: "Release/libcef.so".to_owned(),
                name: "libcef.so".to_owned(),
                sha256: sha(&library),
                size: library.len() as u64,
                loaded_part_only: false,
            }],
        };
        assert!(is_lower_hex_64(&entry.archive.sha256));
        (entry, archive)
    }

    pub(crate) fn list(serial: u64, versions: &[&str]) -> EngineList {
        EngineList {
            serial,
            platform: Platform::LinuxX64.label().to_owned(),
            versions: versions.iter().map(|name| version(name).0).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::testing::{key, list, publish};
    use super::*;

    fn open(root: &Path, built_in: EngineList) -> Versions {
        Versions::open_with(root, "1.0.0", built_in, key().1)
    }

    fn name(entry: Option<&EngineVersion>) -> Option<&str> {
        entry.map(|entry| entry.version.as_str())
    }

    fn offered(versions: &Versions) -> Vec<String> {
        versions
            .report()
            .offered
            .into_iter()
            .map(|entry| entry.version)
            .collect()
    }

    #[test]
    fn the_built_in_list_is_valid_and_written_by_the_tool() {
        let text = include_str!("../engines/linux-x86_64.json");
        let list = EngineList::parse(text).expect("valid");
        let newest = &list.versions[0];
        assert_eq!(newest.files[0].name, "libcef.so");
        assert!(newest.files[0].loaded_part_only);
        assert!(!newest.withdrawn, "a new Bridge must have an engine to install");
        assert_eq!(serde_json::to_string_pretty(&list).expect("json") + "\n", text);
    }

    #[test]
    fn only_a_signed_list_is_read() {
        let (_, public) = key();
        let published = publish(&list(3, &["2.0.0"]));
        assert_eq!(EngineList::open_signed(&published, &public).expect("signed").serial, 3);
        assert!(matches!(
            EngineList::open_signed(&published, &LIST_KEY),
            Err(ListError::Signature)
        ));
        let changed = published.replace("2.0.0", "2.0.1");
        assert!(matches!(
            EngineList::open_signed(&changed, &public),
            Err(ListError::Signature)
        ));
        for signature in ["", "0", "zz", "00", "é0"] {
            let forged = serde_json::to_string(&Signed {
                list: "{}".to_owned(),
                signature: signature.to_owned(),
            });
            assert!(matches!(
                EngineList::open_signed(&forged.expect("json"), &public),
                Err(ListError::Signature)
            ));
        }
        EngineList::open_signed("no list", &public).expect_err("unreadable");
    }

    #[test]
    fn a_list_that_leaves_its_folder_or_hosts_is_refused() {
        let refused = |change: fn(&mut EngineList)| {
            let mut list = list(1, &["2.0.0", "1.0.0"]);
            change(&mut list);
            let text = serde_json::to_string(&list).expect("json");
            assert!(matches!(EngineList::parse(&text), Err(ListError::Invalid(_))), "{text}");
        };
        refused(|list| list.versions[0].version = "../x".to_owned());
        refused(|list| list.versions[0].version = "2.0".to_owned());
        refused(|list| list.versions[0].version = "02.0.0".to_owned());
        refused(|list| list.versions[0].files[0].name = "../libcef.so".to_owned());
        refused(|list| list.versions[0].files[0].name = "/libcef.so".to_owned());
        refused(|list| list.versions[0].files.clear());
        refused(|list| list.versions[0].files[0].size = 0);
        refused(|list| list.versions[0].archive.size = u64::MAX);
        refused(|list| list.versions[0].archive.sha256.clear());
        refused(|list| list.versions[0].archive.url = "https://example.com/a.tar.xz".to_owned());
        refused(|list| list.versions[0].archive.url = "https://github.com/a.zip".to_owned());
        refused(|list| list.versions[0].folder = "a/b".to_owned());
        refused(|list| list.versions[0].min_bridge = Some("new".to_owned()));
        refused(|list| list.versions[0].max_bridge = Some("new".to_owned()));
        refused(|list| list.versions.reverse());
        refused(|list| list.versions.clear());
        refused(|list| list.platform = "windows-x86_64".to_owned());
    }

    #[test]
    fn the_newest_version_is_wanted_until_the_operator_chooses() {
        let dir = tempfile::tempdir().expect("dir");
        let five = || list(1, &["10.0.0", "9.0.0", "8.0.10", "8.0.9", "7.0.0"]);
        let mut versions = open(dir.path(), five());
        assert_eq!(offered(&versions), ["10.0.0", "9.0.0", "8.0.10"]);
        assert_eq!(name(versions.wanted()), Some("10.0.0"));
        versions.activate("10.0.0");
        assert_eq!(name(versions.upcoming()), None);

        assert!(!versions.choose(Some("7.0.0".to_owned())), "not offered");
        assert!(versions.choose(Some("8.0.10".to_owned())));
        assert_eq!(name(versions.upcoming()), Some("8.0.10"));
        versions.activate("8.0.10");

        // It stays chosen after a restart and when newer ones push it off the list.
        let newer = list(2, &["11.0.0", "10.0.0", "9.0.0", "8.0.10"]);
        assert!(versions.accept(&publish(&newer)).expect("signed"));
        drop(versions);
        let mut versions = open(dir.path(), five());
        assert_eq!(offered(&versions), ["11.0.0", "10.0.0", "9.0.0", "8.0.10"]);
        assert_eq!(name(versions.upcoming()), None);
        assert_eq!(versions.kept(), ["8.0.10", "10.0.0", "8.0.10"]);
        assert!(versions.choose(None));
        assert_eq!(name(versions.upcoming()), Some("11.0.0"));
    }

    #[test]
    fn an_older_list_or_a_strange_one_changes_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let mut versions = open(dir.path(), list(5, &["2.0.0"]));
        assert!(!versions.accept(&publish(&list(4, &["3.0.0"]))).expect("signed"));
        assert!(!versions.accept(&publish(&list(5, &["3.0.0"]))).expect("signed"));
        versions.accept("{}").expect_err("no list");
        assert_eq!(name(versions.wanted()), Some("2.0.0"));
        // A Bridge with a newer list of its own forgets the published one.
        assert!(versions.accept(&publish(&list(6, &["3.0.0"]))).expect("signed"));
        let versions = open(dir.path(), list(7, &["4.0.0"]));
        assert_eq!(name(versions.wanted()), Some("4.0.0"));
    }

    #[test]
    fn a_withdrawn_version_is_left_and_the_operator_hears_of_it() {
        let dir = tempfile::tempdir().expect("dir");
        let mut versions = open(dir.path(), list(1, &["3.0.0", "2.0.0", "1.0.0"]));
        assert!(versions.choose(Some("2.0.0".to_owned())));
        versions.activate("2.0.0");
        let mut newer = list(2, &["3.0.0", "2.0.0", "1.0.0"]);
        newer.versions[1].withdrawn = true;
        assert!(versions.accept(&publish(&newer)).expect("signed"));
        let report = versions.report();
        assert_eq!(report.chosen, None);
        assert_eq!(offered(&versions), ["3.0.0", "1.0.0"]);
        assert_eq!(name(versions.upcoming()), Some("3.0.0"));
        // Its files can still be checked until the other one is here.
        assert_eq!(name(versions.current()), Some("2.0.0"));
        let notice = report.notice.expect("notice");
        assert_eq!((notice.code.as_str(), notice.version.as_str()), ("withdrawn", "2.0.0"));
    }

    #[test]
    fn a_version_that_does_not_start_is_left_until_bridge_changes() {
        let dir = tempfile::tempdir().expect("dir");
        let both = || list(1, &["2.0.0", "1.0.0"]);
        let mut versions = open(dir.path(), both());
        versions.activate("1.0.0");
        versions.refuse("2.0.0");
        assert_eq!(name(versions.upcoming()), None);
        assert_eq!(versions.report().notice.expect("notice").code, "did_not_start");

        let newer = Versions::open_with(dir.path(), "1.0.1", both(), key().1);
        assert_eq!(name(newer.upcoming()), Some("2.0.0"));

        // Chosen by hand it is tried again, and the choice before comes back when it fails again.
        assert!(versions.choose(Some("1.0.0".to_owned())));
        assert!(versions.choose(Some("2.0.0".to_owned())));
        assert_eq!(name(versions.upcoming()), Some("2.0.0"));
        versions.refuse("2.0.0");
        assert_eq!(versions.report().chosen.as_deref(), Some("1.0.0"));
        assert_eq!(name(versions.upcoming()), None);
    }

    #[test]
    fn a_version_for_a_newer_bridge_is_not_offered() {
        let dir = tempfile::tempdir().expect("dir");
        let mut both = list(1, &["2.0.0", "1.0.0"]);
        both.versions[0].min_bridge = Some("1.10.0".to_owned());
        let versions = Versions::open_with(dir.path(), "1.9.0", both.clone(), key().1);
        assert_eq!(name(versions.wanted()), Some("1.0.0"));
        let versions = Versions::open_with(dir.path(), "1.10.0", both, key().1);
        assert_eq!(name(versions.wanted()), Some("2.0.0"));

        // An engine too old for the helper of a new Bridge is left, also without automatic updates.
        let dir = tempfile::tempdir().expect("dir");
        let mut both = list(1, &["2.0.0", "1.0.0"]);
        let mut versions = open(dir.path(), both.clone());
        assert!(versions.choose(Some("1.0.0".to_owned())));
        versions.activate("1.0.0");
        drop(versions);
        both.versions[1].max_bridge = Some("1.0.0".to_owned());
        let versions = Versions::open_with(dir.path(), "1.1.0", both, key().1);
        assert_eq!(versions.report().chosen, None);
        assert_eq!(name(versions.upcoming()), Some("2.0.0"));
        assert!(versions.moves(false));
    }

    #[test]
    fn a_choice_this_bridge_does_not_know_is_forgotten() {
        let dir = tempfile::tempdir().expect("dir");
        let mut newer = open(dir.path(), list(2, &["3.0.0", "2.0.0"]));
        assert!(newer.choose(Some("3.0.0".to_owned())));
        newer.activate("3.0.0");
        drop(newer);
        // Back to the Bridge from before.
        let versions = open(dir.path(), list(1, &["2.0.0", "1.0.0"]));
        assert_eq!(name(versions.current()), Some("2.0.0"));
        assert_eq!(versions.report().chosen, None);
    }

    #[test]
    fn what_comes_next_follows_the_list() {
        let dir = tempfile::tempdir().expect("dir");
        let mut versions = open(dir.path(), list(1, &["2.0.0", "1.0.0"]));
        versions.activate("1.0.0");
        versions.arrived("2.0.0");
        versions.next = Some(ModuleNextVersion {
            version: "2.0.0".to_owned(),
            state: bridge_contract::NextVersionState::Waiting,
            progress: None,
            error: None,
        });
        let mut withdrawn = list(2, &["2.0.0", "1.0.0"]);
        withdrawn.versions[0].withdrawn = true;
        assert!(versions.accept(&publish(&withdrawn)).expect("signed"));
        assert_eq!(name(versions.upcoming()), None);
        assert_eq!(versions.report().next, None);
        assert_eq!(versions.kept(), ["1.0.0"]);
    }

    #[test]
    fn a_version_before_its_trial_stays_on_the_disk_and_has_two_tries() {
        let dir = tempfile::tempdir().expect("dir");
        let both = || list(1, &["2.0.0", "1.0.0"]);
        let mut versions = open(dir.path(), both());
        versions.activate("1.0.0");
        versions.arrived("2.0.0");
        for works in [true, true, false] {
            drop(versions);
            versions = open(dir.path(), both());
            assert_eq!(versions.kept(), ["1.0.0", "2.0.0"]);
            assert_eq!(versions.begin_trial("2.0.0"), works);
        }
        // Asked for by hand, it is tried again.
        assert!(versions.choose(Some("2.0.0".to_owned())));
        assert!(versions.begin_trial("2.0.0"));
    }

    #[test]
    fn the_choice_before_comes_back_after_a_restart_too() {
        let dir = tempfile::tempdir().expect("dir");
        let three = || list(1, &["3.0.0", "2.0.0", "1.0.0"]);
        let mut versions = open(dir.path(), three());
        assert!(versions.choose(Some("1.0.0".to_owned())));
        versions.activate("1.0.0");
        // The first of these two never came into use.
        assert!(versions.choose(Some("3.0.0".to_owned())));
        assert!(versions.choose(Some("2.0.0".to_owned())));
        drop(versions);
        let mut versions = open(dir.path(), three());
        versions.refuse("2.0.0");
        assert_eq!(versions.report().chosen.as_deref(), Some("1.0.0"));
        assert_eq!(name(versions.upcoming()), None);
    }

    #[test]
    fn a_second_bridge_on_the_folder_leaves_it_to_the_first() {
        let dir = tempfile::tempdir().expect("dir");
        let both = || list(1, &["2.0.0", "1.0.0"]);
        let mut first = open(dir.path(), both());
        let mut second = open(dir.path(), both());
        assert!(first.moves(true) && !second.moves(true));
        assert!(first.choose(Some("1.0.0".to_owned())));
        assert!(second.choose(Some("2.0.0".to_owned())));
        drop((first, second));
        assert_eq!(open(dir.path(), both()).report().chosen.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn an_engine_from_before_is_found() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::create_dir_all(dir.path().join("browser/1.0.0")).expect("folder");
        std::fs::write(dir.path().join(STATE_FILE), "broken").expect("write");
        let versions = open(dir.path(), list(1, &["2.0.0", "1.0.0"]));
        assert_eq!(name(versions.current()), Some("1.0.0"));
        assert_eq!(name(versions.upcoming()), Some("2.0.0"));
    }
}
