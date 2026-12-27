//! Which copy is running, autostart rules, installer arguments and URL checks.

use std::io;
use std::path::Path;

use crate::api::{InstallKind, RunEntry, UninstallEntry};
use crate::release::{parse_url, repo_path};

/// Name of the uninstall subkey of the release installer. It keeps the old letter case: the registry
/// keeps the name of an existing key, and 0.3.0 compares it exactly.
pub const RELEASE_APP_ID: &str = "MoonBaseBridge";

/// Normal form for comparing folders: `/` separators, no `\\?\` prefix, no trailing slash,
/// lowercase. Windows paths compare case-insensitively.
fn normalize(path: &str) -> String {
    let slashed = path.replace('\\', "/");
    let trimmed = slashed.strip_prefix("//?/").unwrap_or(&slashed);
    trimmed.trim_end_matches('/').to_lowercase()
}

/// Folder of an executable path, by the same normal form (works for Windows paths anywhere).
fn parent_normalized(exe: &Path) -> String {
    let full = normalize(&exe.to_string_lossy());
    full.rsplit_once('/')
        .map_or_else(String::new, |(dir, _)| dir.to_owned())
}

/// Decides whether the executable at `exe` belongs to one of the installed `entries`.
///
/// An entry matches when its `InstallLocation` is the folder of `exe` (case-insensitive, slashes
/// and a trailing slash ignored). Only the release identity ([`RELEASE_APP_ID`]) is `updatable`;
/// the dev and installer-check identities are installed but get the release page. Anything else
/// (zip, `cargo run`) is portable.
pub fn classify(exe: &Path, entries: &[UninstallEntry]) -> InstallKind {
    let dir = parent_normalized(exe);
    let found = (!dir.is_empty())
        .then(|| {
            entries
                .iter()
                .find(|entry| normalize(&entry.install_location.to_string_lossy()) == dir)
        })
        .flatten();
    match found {
        Some(entry) => {
            let location = entry.install_location.clone();
            let command = entry.run_command.clone().unwrap_or_else(|| {
                let shown = location.to_string_lossy();
                format!("\"{}\\moonbase-bridge.exe\"", shown.trim_end_matches(['\\', '/']))
            });
            InstallKind::Installed {
                app_id: entry.key.clone(),
                dir: location,
                run: RunEntry {
                    name: entry.display_name.clone(),
                    command,
                },
                updatable: entry.key == RELEASE_APP_ID,
            }
        }
        None => InstallKind::Portable {
            dir: exe.parent().map(Path::to_path_buf).unwrap_or_default(),
        },
    }
}

/// True when the `Run` value exists and `StartupApproved` is missing or enabled (even first byte).
///
/// Task Manager writes 12 bytes into `StartupApproved\Run`; an odd first byte (3 and so on)
/// means disabled, 2 or 6 enabled.
pub fn autostart_on(run_value: Option<&str>, approved_bytes: Option<&[u8]>) -> bool {
    run_value.is_some()
        && approved_bytes
            .and_then(|bytes| bytes.first())
            .is_none_or(|first| first % 2 == 0)
}

/// Arguments of the installer: `/S /LAUNCH=1 /WAITPID={pid} /D={dir}`.
///
/// `/D=` must be last and unquoted (NSIS reads to the end of the line), so a folder with a quote,
/// a line break or any control character is refused, as is an empty one or pid 0.
pub fn installer_arguments(pid: u32, dir: &Path) -> io::Result<String> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidInput, what.to_owned());
    if pid == 0 {
        return Err(invalid("process id is 0"));
    }
    let dir: &str = dir.to_str().ok_or_else(|| invalid("install folder is not text"))?;
    if dir.trim().is_empty() {
        return Err(invalid("install folder is empty"));
    }
    if dir.contains('"') || dir.chars().any(char::is_control) {
        return Err(invalid("install folder has a quote or a control character"));
    }
    Ok(format!("/S /LAUNCH=1 /WAITPID={pid} /D={dir}"))
}

/// True for https, or http on a loopback host (`localhost`, `127.0.0.1`, `[::1]`), without user
/// info.
pub fn studio_url_ok(url: &str) -> bool {
    let Some(parts) = parse_url(url) else {
        return false;
    };
    match parts.scheme {
        "https" => true,
        _ => matches!(parts.host.as_str(), "localhost" | "127.0.0.1" | "[::1]"),
    }
}

/// True for a page under the release prefix of the repository.
pub fn release_page_ok(url: &str) -> bool {
    let prefix = format!("/{}/releases/", repo_path());
    parse_url(url).is_some_and(|parts| {
        parts.scheme == "https"
            && parts.host == "github.com"
            && parts.port.is_none()
            && parts.path.starts_with(&prefix)
            && !parts.path.split('/').any(|segment| segment == ".." || segment == ".")
            && !parts.path.to_ascii_lowercase().contains("%2e")
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use pretty_assertions::assert_eq;

    fn entry(key: &str, location: &str, name: &str, run: Option<&str>) -> UninstallEntry {
        UninstallEntry {
            key: key.to_owned(),
            install_location: PathBuf::from(location),
            display_name: name.to_owned(),
            run_command: run.map(str::to_owned),
        }
    }

    fn release_entry() -> UninstallEntry {
        entry(
            RELEASE_APP_ID,
            r"C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge",
            "Moonbase Bridge",
            Some(r#""C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge\moonbase-bridge.exe" --port 9473"#),
        )
    }

    #[test]
    fn classify_release_copy_with_case_slashes_and_prefix() {
        for exe in [
            r"C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge\moonbase-bridge.exe",
            r"c:\users\kidi\appdata\local\programs\moonbase bridge\MOONBASE-BRIDGE.EXE",
            r"\\?\C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge\moonbase-bridge.exe",
            "C:/Users/Kidi/AppData/Local/Programs/Moonbase Bridge/moonbase-bridge.exe",
        ] {
            let kind = classify(Path::new(exe), &[release_entry()]);
            let InstallKind::Installed {
                app_id,
                dir,
                run,
                updatable,
            } = kind
            else {
                panic!("{exe} should be installed");
            };
            assert_eq!(app_id, "MoonBaseBridge");
            assert_eq!(
                dir,
                PathBuf::from(r"C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge")
            );
            assert_eq!(run.name, "Moonbase Bridge");
            assert!(run.command.ends_with("--port 9473"));
            assert!(updatable);
        }
    }

    #[test]
    fn classify_trailing_slash_in_the_registry() {
        let mut e = release_entry();
        e.install_location = PathBuf::from(r"C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge\");
        let kind = classify(
            Path::new(r"C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge\moonbase-bridge.exe"),
            &[e],
        );
        assert!(matches!(kind, InstallKind::Installed { updatable: true, .. }));
    }

    #[test]
    fn classify_without_run_command_builds_the_default() {
        let e = entry(RELEASE_APP_ID, r"C:\Apps\Bridge\", "Moonbase Bridge", None);
        let InstallKind::Installed { run, .. } = classify(Path::new(r"C:\Apps\Bridge\moonbase-bridge.exe"), &[e])
        else {
            panic!("installed");
        };
        assert_eq!(run.command, r#""C:\Apps\Bridge\moonbase-bridge.exe""#);
    }

    #[test]
    fn dev_and_check_identities_are_installed_but_not_updatable() {
        for key in ["MoonbaseBridgeDev", "MoonbaseBridgeInstallerCheck"] {
            let e = entry(key, r"D:\x\bridge", "Moonbase Bridge (dev)", None);
            let kind = classify(Path::new(r"D:\x\bridge\moonbase-bridge.exe"), &[e]);
            assert!(matches!(kind, InstallKind::Installed { updatable: false, .. }), "{key}");
        }
    }

    #[test]
    fn zip_and_dev_copies_are_portable() {
        let entries = [release_entry()];
        for exe in [
            r"D:\Downloads\moonbase-bridge-0.1.1\moonbase-bridge.exe",
            r"C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge\sub\moonbase-bridge.exe",
            r"C:\Users\Kidi\AppData\Local\Programs\Moonbase Bridge2\moonbase-bridge.exe",
            r"C:\Users\Kidi\AppData\Local\Programs\moonbase-bridge.exe",
            "moonbase-bridge.exe",
        ] {
            assert!(
                matches!(classify(Path::new(exe), &entries), InstallKind::Portable { .. }),
                "{exe}"
            );
        }
        assert!(matches!(classify(Path::new("/x/y"), &[]), InstallKind::Portable { .. }));
        let InstallKind::Portable { dir } = classify(Path::new("/a/b/moonbase-bridge"), &[]) else {
            panic!("portable");
        };
        assert_eq!(dir, PathBuf::from("/a/b"));
    }

    #[test]
    fn an_empty_install_location_never_matches() {
        let e = entry(RELEASE_APP_ID, "", "Moonbase Bridge", None);
        assert!(matches!(
            classify(Path::new("moonbase-bridge.exe"), std::slice::from_ref(&e)),
            InstallKind::Portable { .. }
        ));
        assert!(matches!(
            classify(Path::new("/moonbase-bridge.exe"), &[e]),
            InstallKind::Portable { .. }
        ));
    }

    #[test]
    fn autostart_bytes() {
        let run = Some(r#""C:\x\moonbase-bridge.exe""#);
        assert!(autostart_on(run, None));
        assert!(autostart_on(run, Some(&[])));
        assert!(autostart_on(run, Some(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(autostart_on(run, Some(&[6, 0, 0, 0])));
        assert!(autostart_on(run, Some(&[0])));
        assert!(!autostart_on(run, Some(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(!autostart_on(run, Some(&[1])));
        assert!(!autostart_on(None, None));
        assert!(!autostart_on(None, Some(&[2])));
    }

    #[test]
    fn installer_arguments_put_dir_last_and_unquoted() {
        let args = installer_arguments(
            4242,
            Path::new(r"C:\Users\Kid i\AppData\Local\Programs\Moonbase Bridge"),
        )
        .expect("ok");
        assert_eq!(
            args,
            r"/S /LAUNCH=1 /WAITPID=4242 /D=C:\Users\Kid i\AppData\Local\Programs\Moonbase Bridge"
        );
        assert!(!args.contains('"'));
        assert_eq!(args.matches("/D=").count(), 1);
        assert!(args.rsplit_once(' ').is_some());
        assert!(args.contains("/D=") && args.find("/D=") > args.find("/WAITPID="));
    }

    #[test]
    fn installer_arguments_reject_bad_input() {
        for dir in [
            "C:\\a\"b",
            "C:\\a\nb",
            "C:\\a\rb",
            "C:\\a\0b",
            "C:\\a\tb",
            "",
            "   ",
            "\"C:\\a\"",
        ] {
            let err = installer_arguments(1, Path::new(dir)).expect_err(dir);
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{dir:?}");
        }
        assert!(installer_arguments(0, Path::new("C:\\a")).is_err());
    }

    #[test]
    fn studio_urls() {
        for ok in [
            "https://app.moonbasestudio.pl",
            "https://app.moonbasestudio.pl/studio?x=1",
            "http://localhost:5173",
            "http://127.0.0.1:5173/",
            "http://[::1]:5173/",
            "https://localhost",
        ] {
            assert!(studio_url_ok(ok), "{ok}");
        }
        for bad in [
            "http://app.moonbasestudio.pl",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "http://localhost@evil.example",
            "https://user:pw@app.moonbasestudio.pl",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "ms-settings:",
            "calc.exe",
            "https://",
            "https://exa mple.com",
            "https://example.com\\evil",
            "",
        ] {
            assert!(!studio_url_ok(bad), "{bad}");
        }
    }

    #[test]
    fn release_pages() {
        assert!(release_page_ok(
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/tag/v0.1.1"
        ));
        assert!(release_page_ok(
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/latest"
        ));
        for bad in [
            "http://github.com/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://github.com/Moonbase-Systems/moonbase-bridge",
            "https://github.com/Moonbase-Systems/moonbase-bridge/issues/1",
            "https://github.com/Other/repo/releases/latest",
            "https://evil.example/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://github.com@evil.example/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/../../x",
            "https://github.com:444/Moonbase-Systems/moonbase-bridge/releases/latest",
            "",
        ] {
            assert!(!release_page_ok(bad), "{bad}");
        }
    }
}
