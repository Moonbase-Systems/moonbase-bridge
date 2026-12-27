use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::{BaseDirs, UserDirs};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

const LOG_FILE_PREFIX: &str = "bridge";

/// The folder of the browser engine's user data for the Bridge on `port`:
/// `{local data}/Moonbase/Bridge/browser/{port}` on Windows. The engine empties it at start.
pub(crate) fn browser_data_dir(port: u16) -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("cannot determine the user's home directory")?;
    let base = if cfg!(windows) {
        dirs.data_local_dir().join("Moonbase").join("Bridge")
    } else {
        dirs.data_local_dir().join("moonbase").join("bridge")
    };
    Ok(base.join("browser").join(port.to_string()))
}

/// GPU crates that log every shader and resource at `debug`. They stay at `warn` unless the
/// filter names them.
const NOISY_GPU_TARGETS: [&str; 4] = ["wgpu_core", "wgpu_hal", "naga", "wgpu"];

/// Per-user log directory.
///
/// - Windows: `%LOCALAPPDATA%\Moonbase\Bridge\logs`
/// - Linux: `$XDG_STATE_HOME/moonbase/bridge/logs` (`~/.local/state/...`)
/// - Elsewhere: the local data directory with the Linux layout
pub(crate) fn default_log_dir() -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("cannot determine the user's home directory")?;
    Ok(log_dir_under(&dirs))
}

/// Per-user directory for what Bridge keeps between runs: on Linux the permissions of the picked
/// screens.
///
/// - Windows: `%LOCALAPPDATA%\Moonbase\Bridge`
/// - Elsewhere: `$XDG_DATA_HOME/moonbase/bridge` (`~/.local/share/...`)
pub(crate) fn default_state_dir() -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("cannot determine the user's home directory")?;
    Ok(if cfg!(windows) {
        dirs.data_local_dir().join("Moonbase").join("Bridge")
    } else {
        dirs.data_local_dir().join("moonbase").join("bridge")
    })
}

/// Per-user directory for copies of Studio's files (ADR-010).
///
/// - Windows: `%LOCALAPPDATA%\Moonbase\Bridge\assets`
/// - Elsewhere: `$XDG_DATA_HOME/moonbase/bridge/assets` (`~/.local/share/...`)
pub(crate) fn default_asset_dir() -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("cannot determine the user's home directory")?;
    Ok(if cfg!(windows) {
        dirs.data_local_dir().join("Moonbase").join("Bridge").join("assets")
    } else {
        dirs.data_local_dir().join("moonbase").join("bridge").join("assets")
    })
}

/// Per-user directory for the downloaded director packages (stage 11, part H).
///
/// - Windows: `%LOCALAPPDATA%\Moonbase\Bridge\modules`
/// - Elsewhere: `$XDG_DATA_HOME/moonbase/bridge/modules` (`~/.local/share/...`)
pub(crate) fn default_modules_dir() -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("cannot determine the user's home directory")?;
    Ok(if cfg!(windows) {
        dirs.data_local_dir().join("Moonbase").join("Bridge").join("modules")
    } else {
        dirs.data_local_dir().join("moonbase").join("bridge").join("modules")
    })
}

/// Per-user directory of the director plugins the operator unpacks.
///
/// - Windows: `%LOCALAPPDATA%\Moonbase\Bridge\directors`
/// - Elsewhere: `$XDG_DATA_HOME/moonbase/bridge/directors` (`~/.local/share/...`)
pub(crate) fn default_directors_dir() -> Result<PathBuf> {
    Ok(default_modules_dir()?.with_file_name("directors"))
}

/// The directory in which each director plugin gets a data folder: `director-data` beside the
/// modules folder. An update of a plugin keeps it, and a Bridge started with `--modules-dir` keeps
/// it apart from the operator's.
pub(crate) fn director_data_dir(modules_dir: &Path) -> PathBuf {
    modules_dir.with_file_name("director-data")
}

/// The file of the global hotkeys.
///
/// - Windows: `%LOCALAPPDATA%\Moonbase\Bridge\hotkeys.json`
/// - Elsewhere: `$XDG_DATA_HOME/moonbase/bridge/hotkeys.json` (`~/.local/share/...`)
pub(crate) fn default_hotkeys_file() -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("cannot determine the user's home directory")?;
    Ok(if cfg!(windows) {
        dirs.data_local_dir()
            .join("Moonbase")
            .join("Bridge")
            .join("hotkeys.json")
    } else {
        dirs.data_local_dir()
            .join("moonbase")
            .join("bridge")
            .join("hotkeys.json")
    })
}

/// Per-user folder for downloaded installers (the tray's updater):
/// `%LOCALAPPDATA%\Moonbase\Bridge\updates` on Windows, the Linux layout elsewhere.
#[cfg_attr(not(windows), allow(dead_code, reason = "only the Windows tray stores downloads"))]
pub(crate) fn update_dir() -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("cannot determine the user's home directory")?;
    Ok(if cfg!(windows) {
        dirs.data_local_dir().join("Moonbase").join("Bridge").join("updates")
    } else {
        dirs.data_local_dir().join("moonbase").join("bridge").join("updates")
    })
}

/// Where recordings go: `Moonbase` in the user's Videos folder, or in the home folder when the
/// system names no Videos folder. The folder is made when a recording starts.
pub(crate) fn default_recording_dir() -> Result<PathBuf> {
    let dirs = UserDirs::new().context("cannot determine the user's home directory")?;
    Ok(recording_dir_in(dirs.video_dir(), dirs.home_dir()))
}

fn recording_dir_in(video: Option<&Path>, home: &Path) -> PathBuf {
    video.unwrap_or(home).join("Moonbase")
}

#[cfg(windows)]
fn log_dir_under(dirs: &BaseDirs) -> PathBuf {
    dirs.data_local_dir().join("Moonbase").join("Bridge").join("logs")
}

#[cfg(not(windows))]
fn log_dir_under(dirs: &BaseDirs) -> PathBuf {
    dirs.state_dir()
        .unwrap_or_else(|| dirs.data_local_dir())
        .join("moonbase")
        .join("bridge")
        .join("logs")
}

/// Sends logs to stderr and to a daily rolling file in `log_dir`.
///
/// Keep the returned guard alive until exit, or buffered file lines are lost.
pub(crate) fn init(log_dir: &Path, filter: &str) -> Result<WorkerGuard> {
    std::fs::create_dir_all(log_dir).with_context(|| format!("cannot create log directory {}", log_dir.display()))?;

    let file_appender = tracing_appender::rolling::daily(log_dir, LOG_FILE_PREFIX);
    let (file_writer, guard) = tracing_appender::non_blocking(file_appender);
    let filter = EnvFilter::try_new(quiet_gpu(filter)).with_context(|| format!("invalid log filter `{filter}`"))?;

    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_writer(std::io::stderr))
        .with(fmt::layer().with_ansi(false).with_writer(file_writer))
        .try_init()
        .context("cannot install the log subscriber")?;

    Ok(guard)
}

/// `filter` with the GPU crates at `warn`, unless it sets them itself.
fn quiet_gpu(filter: &str) -> String {
    let mut directives = filter.to_owned();
    for target in NOISY_GPU_TARGETS {
        let named = filter
            .split(',')
            .any(|directive| directive.trim().split(['=', '[']).next() == Some(target));
        if !named {
            if !directives.is_empty() {
                directives.push(',');
            }
            directives.push_str(target);
            directives.push_str("=warn");
        }
    }
    directives
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_crates_stay_quiet_unless_asked_for() {
        assert_eq!(
            quiet_gpu("debug"),
            "debug,wgpu_core=warn,wgpu_hal=warn,naga=warn,wgpu=warn"
        );
        assert_eq!(
            quiet_gpu("info,wgpu_hal=trace"),
            "info,wgpu_hal=trace,wgpu_core=warn,naga=warn,wgpu=warn"
        );
        assert!(EnvFilter::try_new(quiet_gpu("debug")).is_ok());
    }

    #[test]
    fn recordings_go_to_videos_or_else_to_home() {
        let home = Path::new("/home/ola");
        assert_eq!(
            recording_dir_in(Some(Path::new("/home/ola/Wideo")), home),
            Path::new("/home/ola/Wideo/Moonbase")
        );
        assert_eq!(recording_dir_in(None, home), Path::new("/home/ola/Moonbase"));
    }

    #[test]
    fn update_dir_ends_with_bridge_updates() {
        let dir = update_dir().unwrap();
        let tail: Vec<_> = dir
            .components()
            .rev()
            .take(3)
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        assert_eq!(tail, ["updates", "bridge", "moonbase"]);
    }

    #[test]
    fn default_log_dir_ends_with_bridge_logs() {
        let dir = default_log_dir().unwrap();
        let tail: Vec<_> = dir.components().rev().take(3).collect();
        let tail: Vec<_> = tail
            .iter()
            .rev()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        assert_eq!(tail, ["moonbase", "bridge", "logs"]);
    }
}
