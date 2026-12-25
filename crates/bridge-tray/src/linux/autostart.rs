//! The XDG autostart entry: `~/.config/autostart/moonbase-bridge.desktop`.
//!
//! A Bridge that runs as the systemd user service has no switch: systemd already starts it, and an
//! entry would start a second copy at every login.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// File name of the entry.
pub const FILE_NAME: &str = "moonbase-bridge.desktop";
/// Name of the systemd user unit (`docs/moonbase-bridge.service`).
pub const UNIT: &str = "moonbase-bridge.service";
/// Flag the entry passes, so a Bridge started at login leaves quietly when one runs already.
pub const FLAG: &str = "--autostarted";

/// `$XDG_CONFIG_HOME/autostart`, else `~/.config/autostart`. Relative values are ignored, as the
/// base directory rules say.
pub fn directory(config_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let absolute = |value: Option<OsString>| value.map(PathBuf::from).filter(|path| path.is_absolute());
    absolute(config_home)
        .or_else(|| absolute(home).map(|home| home.join(".config")))
        .map(|dir| dir.join("autostart"))
}

/// True when a `/proc/self/cgroup` text puts this process in the systemd service of Bridge.
pub fn in_service(cgroup: &str) -> bool {
    cgroup
        .lines()
        .filter_map(|line| line.rsplit('/').next())
        .any(|unit| unit == UNIT)
}

/// Whether this process runs as the systemd user service.
pub fn runs_as_service() -> bool {
    std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|text| in_service(&text))
}

/// The `Exec` value that runs `program` with [`FLAG`], by the Desktop Entry rules: the argument is
/// quoted, `"`, `` ` ``, `$` and `\` take a backslash inside the quotes, every backslash is doubled
/// once more because the value is a string, and `%` is `%%`. `None` for a path with a control
/// character, which no rule can carry.
pub fn exec_value(program: &str) -> Option<String> {
    if program.is_empty() || program.chars().any(char::is_control) {
        return None;
    }
    let mut quoted = String::from("\"");
    for c in program.chars() {
        match c {
            '"' | '`' | '$' => {
                quoted.push_str("\\\\");
                quoted.push(c);
            }
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    Some(format!("{quoted} {FLAG}"))
}

/// The whole entry.
fn entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Moonbase Bridge\nExec={exec}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// Whether the entry is there, runs `program` and no desktop has switched it off.
pub fn is_on(dir: &Path, program: &str) -> io::Result<bool> {
    let text = match std::fs::read_to_string(dir.join(FILE_NAME)) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let value = |key: &str| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(name, _)| name.trim() == key)
            .map(|(_, value)| value.trim())
    };
    Ok(value("Hidden") != Some("true")
        && value("X-GNOME-Autostart-enabled") != Some("false")
        && value("Exec") == exec_value(program).as_deref())
}

/// Writes or removes the entry.
pub fn set(dir: &Path, program: &str, on: bool) -> io::Result<()> {
    let file = dir.join(FILE_NAME);
    if !on {
        return match std::fs::remove_file(file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    let exec = exec_value(program).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the program path cannot be written to an entry",
        )
    })?;
    std::fs::create_dir_all(dir)?;
    std::fs::write(file, entry(&exec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_escaped_by_the_entry_rules() {
        assert_eq!(
            exec_value("/opt/a b/bridge").as_deref(),
            Some("\"/opt/a b/bridge\" --autostarted")
        );
        assert_eq!(
            exec_value(r#"/x/$HOME`"\%f"#).as_deref(),
            Some(r#""/x/\\$HOME\\`\\"\\\\%%f" --autostarted"#)
        );
        assert_eq!(exec_value("/a\nExec=sh"), None);
        assert_eq!(exec_value(""), None);
    }

    #[test]
    fn the_switch_writes_and_removes_the_entry() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("autostart");
        let program = "/home/a/.local/bin/moonbase-bridge";
        assert!(!is_on(&dir, program).expect("read"));
        set(&dir, program, false).expect("nothing to remove");
        set(&dir, program, true).expect("written");
        assert!(is_on(&dir, program).expect("read"));
        assert!(!is_on(&dir, "/elsewhere/moonbase-bridge").expect("another copy"));
        let file = dir.join(FILE_NAME);
        let text = std::fs::read_to_string(&file).expect("text");
        std::fs::write(&file, format!("{text}Hidden=true\n")).expect("write");
        assert!(!is_on(&dir, program).expect("hidden"));
        std::fs::write(&file, text.replace("enabled=true", "enabled=false")).expect("write");
        assert!(!is_on(&dir, program).expect("switched off"));
        set(&dir, program, false).expect("removed");
        assert!(!file.exists());
    }

    #[test]
    fn the_directory_follows_the_base_directory_rules() {
        let os = |text: &str| Some(OsString::from(text));
        assert_eq!(directory(os("/c"), os("/h")), Some(PathBuf::from("/c/autostart")));
        assert_eq!(
            directory(os("relative"), os("/h")),
            Some(PathBuf::from("/h/.config/autostart"))
        );
        assert_eq!(directory(None, None), None);
    }

    #[test]
    fn only_the_unit_of_bridge_counts_as_the_service() {
        let base = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/";
        assert!(in_service(&format!("{base}moonbase-bridge.service\n")));
        assert!(!in_service(&format!(
            "{base}app-moonbase\\x2dbridge@autostart.service\n"
        )));
        assert!(!in_service(&format!("{base}vte-spawn-1.scope\n")));
        assert!(!in_service(""));
    }
}
