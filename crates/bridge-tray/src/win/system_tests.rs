//! Tests of the system module. The registry is touched only under the test subkey of
//! `HKCU\Software\MoonBase\Bridge\tests`, never the real `Run` key.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::system::{WinSystem, delete_tree, write_binary, write_string};
use crate::api::{RunEntry, System};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A private registry root, deleted on drop.
struct Root {
    base: String,
    system: WinSystem,
}

impl Root {
    fn new() -> Self {
        let base = format!(
            r"Software\MoonBase\Bridge\tests\{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        Self {
            system: WinSystem::with_registry_base(&base),
            base,
        }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        delete_tree(&self.base);
    }
}

fn run_entry() -> RunEntry {
    RunEntry {
        name: "MoonBaseBridgeTest".to_owned(),
        command: r#""C:\Program Files\MoonBase Bridge\moonbase-bridge.exe" --tray-hidden"#.to_owned(),
    }
}

#[test]
fn keys_live_under_the_base() {
    let root = Root::new();
    assert!(root.system.run_key().starts_with(&root.base));
    assert!(root.system.run_key().ends_with(r"CurrentVersion\Run"));
    assert!(root.system.approved_key().ends_with(r"Explorer\StartupApproved\Run"));
    assert!(root.system.uninstall_key().ends_with(r"CurrentVersion\Uninstall"));
    let real = WinSystem::new();
    assert_eq!(real.run_key(), r"Software\Microsoft\Windows\CurrentVersion\Run");
}

#[test]
fn run_value_round_trip_and_raw_reads() {
    let root = Root::new();
    let run = run_entry();
    assert_eq!(root.system.run_value(&run.name).unwrap(), None);
    assert_eq!(root.system.approved_bytes(&run.name).unwrap(), None);

    root.system.set_autostart(&run, true).unwrap();
    assert_eq!(
        root.system.run_value(&run.name).unwrap().as_deref(),
        Some(run.command.as_str())
    );

    root.system.set_autostart(&run, false).unwrap();
    assert_eq!(root.system.run_value(&run.name).unwrap(), None);
    // Removing again is fine.
    root.system.set_autostart(&run, false).unwrap();
}

#[test]
fn turning_on_removes_a_disabled_flag() {
    let root = Root::new();
    let run = run_entry();
    let disabled = [3_u8, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
    write_binary(&root.system.approved_key(), &run.name, &disabled).unwrap();
    write_binary(&root.system.approved_key(), "Other", &[2, 0, 0, 0]).unwrap();
    assert_eq!(
        root.system.approved_bytes(&run.name).unwrap().as_deref(),
        Some(&disabled[..])
    );

    root.system.set_autostart(&run, true).unwrap();
    assert_eq!(root.system.approved_bytes(&run.name).unwrap(), None);
    // Other programs' flags stay.
    assert_eq!(
        root.system.approved_bytes("Other").unwrap().as_deref(),
        Some(&[2_u8, 0, 0, 0][..])
    );
}

#[test]
fn autostart_reads_both_keys() {
    let root = Root::new();
    let run = run_entry();
    // The result of autostart() depends on install::autostart_on, owned by another module;
    // here the registry reads that feed it are checked directly.
    root.system.set_autostart(&run, true).unwrap();
    assert!(root.system.autostart(&run).is_ok());
    assert!(root.system.run_value(&run.name).unwrap().is_some());
    write_binary(&root.system.approved_key(), &run.name, &[3, 0, 0, 0]).unwrap();
    assert_eq!(
        root.system.approved_bytes(&run.name).unwrap().as_deref(),
        Some(&[3_u8, 0, 0, 0][..])
    );
    assert!(root.system.autostart(&run).is_ok());
}

#[test]
fn autostart_without_keys_is_ok() {
    let root = Root::new();
    assert!(root.system.autostart(&run_entry()).is_ok());
}

#[test]
fn uninstall_enumeration_against_a_fake_root() {
    let root = Root::new();
    assert!(root.system.uninstall_entries().is_empty());
    let list = root.system.uninstall_key();
    let app = format!(r"{list}\MoonBaseBridge");
    write_string(&app, "DisplayName", "MoonBase Bridge").unwrap();
    write_string(
        &app,
        "InstallLocation",
        r"C:\Users\x\AppData\Local\Programs\MoonBase Bridge",
    )
    .unwrap();
    write_string(&app, "BridgeRunCommand", r#""C:\x\moonbase-bridge.exe" --tray-hidden"#).unwrap();
    let other = format!(r"{list}\Other App");
    write_string(&other, "DisplayName", "Other").unwrap();
    write_string(&other, "InstallLocation", r"D:\Other").unwrap();
    // No InstallLocation: not an install folder, skipped.
    write_string(&format!(r"{list}\NoLocation"), "DisplayName", "None").unwrap();

    let mut entries = root.system.uninstall_entries();
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[0].key, "MoonBaseBridge");
    assert_eq!(entries[0].display_name, "MoonBase Bridge");
    assert_eq!(
        entries[0].install_location,
        Path::new(r"C:\Users\x\AppData\Local\Programs\MoonBase Bridge")
    );
    assert_eq!(
        entries[0].run_command.as_deref(),
        Some(r#""C:\x\moonbase-bridge.exe" --tray-hidden"#)
    );
    assert_eq!(entries[1].key, "Other App");
    assert_eq!(entries[1].run_command, None);
}

#[test]
fn install_kind_does_not_fail_on_an_empty_root() {
    let root = Root::new();
    let _ = root.system.install_kind();
}

fn cmd() -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join(r"System32\cmd.exe")
}

#[test]
fn installer_that_exits_at_once_is_an_error() {
    let started = Instant::now();
    let result = WinSystem::new().start_installer(&cmd(), "/d /c exit 7");
    let error = result.unwrap_err();
    assert!(error.to_string().contains('7'), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn installer_that_keeps_running_is_started() {
    let started = Instant::now();
    // About 4 s of pings; it ends by itself after the test.
    WinSystem::new()
        .start_installer(&cmd(), "/d /c ping -n 5 127.0.0.1 >nul")
        .unwrap();
    assert!(started.elapsed() >= Duration::from_secs(2));
}

#[test]
fn missing_installer_is_an_error() {
    assert!(
        WinSystem::new()
            .start_installer(Path::new(r"C:\no\such\setup.exe"), "/S")
            .is_err()
    );
}
