//! `System` on the registry, `ShellExecuteW` and `CreateProcess`.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_ROUTINE_FLAGS, REG_SZ, RRF_RT_REG_BINARY,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, PWSTR};

use crate::api::{InstallKind, RunEntry, System, UninstallEntry};

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
const ERROR_ACCESS_DENIED: i32 = 5;

/// How long a started installer must stay alive to count as started.
const INSTALLER_GRACE: Duration = Duration::from_secs(2);

/// Windows implementation of [`System`].
#[derive(Debug, Clone, Default)]
pub struct WinSystem {
    /// Registry key under HKCU that replaces `Software` in tests; `None` in production.
    pub registry_base: Option<String>,
}

impl WinSystem {
    /// Production: the real `Run`, `StartupApproved` and `Uninstall` keys.
    pub fn new() -> Self {
        Self::default()
    }

    /// Tests: the same keys under `base` (for example `Software\MoonBase\Bridge\tests\1-1`).
    pub fn with_registry_base(base: &str) -> Self {
        Self {
            registry_base: Some(base.to_owned()),
        }
    }

    fn base(&self) -> &str {
        self.registry_base.as_deref().unwrap_or("Software")
    }

    /// Path of a key below the base.
    fn key_path(&self, tail: &str) -> String {
        format!("{}\\{tail}", self.base())
    }

    /// Key of the `Run` list.
    pub fn run_key(&self) -> String {
        self.key_path(r"Microsoft\Windows\CurrentVersion\Run")
    }

    /// Key of the enabled/disabled flags of the `Run` list.
    pub fn approved_key(&self) -> String {
        self.key_path(r"Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run")
    }

    /// Key of the uninstall list.
    pub fn uninstall_key(&self) -> String {
        self.key_path(r"Microsoft\Windows\CurrentVersion\Uninstall")
    }

    /// Reads the uninstall list.
    pub fn uninstall_entries(&self) -> Vec<UninstallEntry> {
        let Ok(list) = Key::open(&self.uninstall_key(), KEY_READ.0) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for name in list.subkey_names() {
            let Ok(key) = Key::open_in(&list, &name, KEY_READ.0) else {
                continue;
            };
            let Some(location) = key.string("InstallLocation") else {
                continue;
            };
            entries.push(UninstallEntry {
                key: name,
                install_location: PathBuf::from(location),
                display_name: key.string("DisplayName").unwrap_or_default(),
                run_command: key.string("BridgeRunCommand"),
            });
        }
        entries
    }

    /// The `Run` value of `name`, as text.
    pub fn run_value(&self, name: &str) -> io::Result<Option<String>> {
        match Key::open(&self.run_key(), KEY_READ.0) {
            Ok(key) => Ok(key.string(name)),
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The `StartupApproved` bytes of `name`.
    pub fn approved_bytes(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match Key::open(&self.approved_key(), KEY_READ.0) {
            Ok(key) => Ok(key.binary(name)),
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn is_missing(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound)
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

fn check(code: WIN32_ERROR) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(i32::try_from(code.0).unwrap_or(i32::MAX)))
    }
}

/// An open registry key under HKCU, closed on drop.
#[derive(Debug)]
struct Key(HKEY);

impl Key {
    fn open(path: &str, access: u32) -> io::Result<Self> {
        Self::open_raw(HKEY_CURRENT_USER, path, access)
    }

    fn open_in(parent: &Key, name: &str, access: u32) -> io::Result<Self> {
        Self::open_raw(parent.0, name, access)
    }

    fn open_raw(parent: HKEY, path: &str, access: u32) -> io::Result<Self> {
        let path = wide(path);
        let mut key = HKEY::default();
        // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives the call and `key` is a
        // valid out pointer.
        let code = unsafe {
            RegOpenKeyExW(
                parent,
                PCWSTR(path.as_ptr()),
                None,
                windows::Win32::System::Registry::REG_SAM_FLAGS(access),
                &raw mut key,
            )
        };
        check(code)?;
        Ok(Self(key))
    }

    /// Opens `path` below HKCU for writing, creating every missing level.
    fn create(path: &str) -> io::Result<Self> {
        let path = wide(path);
        let mut key = HKEY::default();
        // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives the call and `key` is a
        // valid out pointer.
        let code = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), &raw mut key) };
        check(code)?;
        Ok(Self(key))
    }

    /// Reads a value of the given types; `None` when it is missing or of another type.
    fn get(&self, name: &str, flags: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
        let name = wide(name);
        let mut size: u32 = 0;
        // SAFETY: `name` is NUL-terminated and outlives the call; with no data buffer the call
        // only writes the needed size to `size`.
        let code = unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                PCWSTR(name.as_ptr()),
                flags,
                None,
                None,
                Some(&raw mut size),
            )
        };
        if code != ERROR_SUCCESS {
            return None;
        }
        let mut data = vec![0_u8; size as usize];
        // SAFETY: `data` holds `size` bytes and `size` tells the call so; `name` is as above.
        let code = unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                PCWSTR(name.as_ptr()),
                flags,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&raw mut size),
            )
        };
        if code != ERROR_SUCCESS {
            return None;
        }
        data.truncate(size as usize);
        Some(data)
    }

    /// A `REG_SZ` or `REG_EXPAND_SZ` value (variables expanded).
    fn string(&self, name: &str) -> Option<String> {
        let bytes = self.get(name, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ)?;
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
        Some(OsString::from_wide(&units[..end]).to_string_lossy().into_owned())
    }

    fn binary(&self, name: &str) -> Option<Vec<u8>> {
        self.get(name, RRF_RT_REG_BINARY)
    }

    fn set_string(&self, name: &str, value: &str) -> io::Result<()> {
        let name = wide(name);
        let bytes: Vec<u8> = wide(value).iter().flat_map(|unit| unit.to_le_bytes()).collect();
        // SAFETY: `name` is NUL-terminated and `bytes` is a NUL-terminated UTF-16 buffer; both
        // outlive the call and the key was opened with write access.
        check(unsafe { RegSetValueExW(self.0, PCWSTR(name.as_ptr()), None, REG_SZ, Some(&bytes)) })
    }

    /// Deletes a value; a missing value is fine.
    fn delete_value(&self, name: &str) -> io::Result<()> {
        let name = wide(name);
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let code = unsafe { RegDeleteValueW(self.0, PCWSTR(name.as_ptr())) };
        match check(code) {
            Err(error) if is_missing(&error) => Ok(()),
            other => other,
        }
    }

    fn subkey_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut index = 0;
        loop {
            // The longest key name is 255 characters.
            let mut buffer = [0_u16; 256];
            let mut length = 256_u32;
            // SAFETY: `buffer` holds `length` UTF-16 units and the call writes at most that many.
            let code = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    Some(PWSTR(buffer.as_mut_ptr())),
                    &raw mut length,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if code == ERROR_NO_MORE_ITEMS || code != ERROR_SUCCESS {
                return names;
            }
            names.push(String::from_utf16_lossy(&buffer[..length as usize]));
            index += 1;
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this value and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// Starts `setup` detached with `args` verbatim.
fn spawn_detached(setup: &Path, args: &str, flags: u32) -> io::Result<std::process::Child> {
    Command::new(setup).raw_arg(args).creation_flags(flags).spawn()
}

impl System for WinSystem {
    fn open_url(&self, url: &str) -> io::Result<()> {
        let operation = wide("open");
        let target = wide(url);
        // SAFETY: both strings are NUL-terminated and outlive the call; the other arguments are
        // null or plain values. The caller checked the URL.
        let result = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(operation.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success.
        if result.0 as usize > 32 {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "ShellExecuteW failed with {}",
                result.0 as usize
            )))
        }
    }

    fn open_folder(&self, dir: &Path) -> io::Result<()> {
        bridge_platform::open_folder(dir)
    }

    fn install_kind(&self) -> InstallKind {
        let exe = std::env::current_exe().unwrap_or_default();
        crate::install::classify(&exe, &self.uninstall_entries())
    }

    fn autostart(&self, run: &RunEntry) -> io::Result<bool> {
        let value = self.run_value(&run.name)?;
        let approved = self.approved_bytes(&run.name)?;
        Ok(crate::install::autostart_on(value.as_deref(), approved.as_deref()))
    }

    fn set_autostart(&self, run: &RunEntry, on: bool) -> io::Result<()> {
        if on {
            Key::create(&self.run_key())?.set_string(&run.name, &run.command)?;
            match Key::open(&self.approved_key(), KEY_SET_VALUE.0) {
                Ok(key) => key.delete_value(&run.name),
                Err(error) if is_missing(&error) => Ok(()),
                Err(error) => Err(error),
            }
        } else {
            match Key::open(&self.run_key(), KEY_SET_VALUE.0) {
                Ok(key) => key.delete_value(&run.name),
                Err(error) if is_missing(&error) => Ok(()),
                Err(error) => Err(error),
            }
        }
    }

    fn start_installer(&self, setup: &Path, args: &str) -> io::Result<()> {
        let flags = CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS;
        let mut child = match spawn_detached(setup, args, flags | CREATE_BREAKAWAY_FROM_JOB) {
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED) => spawn_detached(setup, args, flags)?,
            other => other?,
        };
        let start = Instant::now();
        while start.elapsed() < INSTALLER_GRACE {
            if let Some(status) = child.try_wait()? {
                return Err(io::Error::other(format!("the installer exited at once with {status}")));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    fn relaunch(&self) -> io::Result<()> {
        let exe = std::env::current_exe()?;
        Command::new(exe)
            .args(std::env::args_os().skip(1))
            .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
            .spawn()
            .map(drop)
    }
}

// Needed by the tests: cleaning up a whole test subtree.
#[cfg(test)]
pub(super) fn delete_tree(path: &str) {
    use windows::Win32::System::Registry::RegDeleteTreeW;
    let path = wide(path);
    // SAFETY: `path` is NUL-terminated and outlives the call.
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr())) };
}

#[cfg(test)]
pub(super) fn write_binary(path: &str, name: &str, bytes: &[u8]) -> io::Result<()> {
    use windows::Win32::System::Registry::REG_BINARY;
    let key = Key::create(path)?;
    let name = wide(name);
    // SAFETY: `name` is NUL-terminated, `bytes` is a plain slice, both outlive the call.
    check(unsafe { RegSetValueExW(key.0, PCWSTR(name.as_ptr()), None, REG_BINARY, Some(bytes)) })
}

#[cfg(test)]
pub(super) fn write_string(path: &str, name: &str, value: &str) -> io::Result<()> {
    Key::create(path)?.set_string(name, value)
}
