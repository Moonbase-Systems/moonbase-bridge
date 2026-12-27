use std::path::PathBuf;

use clap::builder::BoolishValueParser;
use clap::{Parser, ValueEnum};

/// TCP port on `127.0.0.1`.
pub(crate) const DEFAULT_PORT: u16 = 9473;

/// Origins allowed without `--origin`: the comma-separated list given at build time for a
/// release package, or Studio's dev server.
const DEFAULT_ORIGINS: &str = match option_env!("MOONBASE_BRIDGE_DEFAULT_ORIGINS") {
    Some(origins) => origins,
    None => "http://localhost:3000,http://127.0.0.1:3000",
};

/// Command-line options. Bridge has no window, so configuration comes from here.
#[derive(Debug, Parser)]
#[command(name = "moonbase-bridge", version, about)]
#[expect(clippy::struct_excessive_bools, reason = "independent command-line switches")]
pub(crate) struct Cli {
    /// Directory for session logs. Defaults to the per-user state directory.
    #[arg(long, env = "MOONBASE_BRIDGE_LOG_DIR")]
    pub(crate) log_dir: Option<PathBuf>,

    /// Log filter in `tracing` env-filter syntax, e.g. `info` or `moonbase_bridge=debug`.
    #[arg(long, env = "MOONBASE_BRIDGE_LOG", default_value = "info")]
    pub(crate) log_filter: String,

    /// TCP port on `127.0.0.1`.
    #[arg(long, env = "MOONBASE_BRIDGE_PORT", default_value_t = DEFAULT_PORT)]
    pub(crate) port: u16,

    /// `Origin` of a browser allowed to open a WebSocket.
    ///
    /// Repeat the flag, or set `MOONBASE_BRIDGE_ORIGIN` to a comma-separated list.
    /// Either one replaces the defaults: Studio's dev server, or the origins set when this
    /// package was built.
    #[arg(long = "origin", env = "MOONBASE_BRIDGE_ORIGIN", value_delimiter = ',', default_value = DEFAULT_ORIGINS)]
    pub(crate) origins: Vec<String>,

    /// Pretend to publish: `stream.start` goes live after a moment and nothing leaves the machine.
    ///
    /// For Studio work until the encoder exists. Studio sees `simulated_output` in the features.
    #[arg(long, env = "MOONBASE_BRIDGE_SIMULATE_OUTPUT", value_parser = BoolishValueParser::new())]
    pub(crate) simulate_output: bool,

    /// Offers the cameras and microphones of a recorded studio beside the real ones: a folder with
    /// `symulacja.json`, video files and WAV files (`docs/simulation.md`).
    ///
    /// All of them play one timeline in a loop. Needs `ffmpeg`. Studio sees `simulated_studio` in
    /// the features. Bridge does not start when the folder is not a valid pack.
    #[arg(long, env = "MOONBASE_BRIDGE_SIMULATE_STUDIO", value_name = "DIR")]
    pub(crate) simulate_studio: Option<PathBuf>,

    /// Path to `ffmpeg`. Defaults to `ffmpeg` next to this executable, then `PATH`.
    #[arg(long, env = "MOONBASE_BRIDGE_FFMPEG")]
    pub(crate) ffmpeg: Option<PathBuf>,

    /// Where copies of Studio's files go. Defaults to the per-user data directory.
    #[arg(long, env = "MOONBASE_BRIDGE_ASSET_DIR")]
    pub(crate) asset_dir: Option<PathBuf>,

    /// The card VA-API encodes on, a render node such as `/dev/dri/renderD129` (Linux). Without
    /// it Bridge takes the first card that encodes.
    #[arg(long, env = "MOONBASE_BRIDGE_VAAPI_DEVICE")]
    pub(crate) vaapi_device: Option<PathBuf>,

    /// Where the downloaded director packages go. Defaults to the per-user data directory.
    #[arg(long, env = "MOONBASE_BRIDGE_MODULES_DIR")]
    pub(crate) modules_dir: Option<PathBuf>,

    /// The folder of the director plugins. Defaults to `directors` in the per-user data directory.
    #[arg(long, env = "MOONBASE_BRIDGE_DIRECTORS_DIR")]
    pub(crate) directors_dir: Option<PathBuf>,

    /// The file that keeps the global hotkeys. Defaults to `hotkeys.json` in the per-user data
    /// directory.
    #[arg(long, env = "MOONBASE_BRIDGE_HOTKEYS_FILE")]
    pub(crate) hotkeys_file: Option<PathBuf>,

    /// No global hotkeys (tests and diagnostics), and no `global_hotkeys` in the features.
    /// Accepted and ignored where there are none.
    #[arg(long, env = "MOONBASE_BRIDGE_NO_HOTKEYS", value_parser = BoolishValueParser::new())]
    pub(crate) no_hotkeys: bool,

    /// No scene preview (measurements and diagnostics): `GET /preview.mjpeg` answers `404`, and
    /// there is no `scene_preview` in the features.
    #[arg(long, env = "MOONBASE_BRIDGE_NO_SCENE_PREVIEW", value_parser = BoolishValueParser::new())]
    pub(crate) no_scene_preview: bool,

    /// Where recordings go. Defaults to `Moonbase` in the user's Videos folder, or in the home
    /// folder when there is none.
    ///
    /// Only Bridge picks this folder: no command from Studio carries a path. It is made when a
    /// recording starts, not before.
    #[arg(long, env = "MOONBASE_BRIDGE_RECORDING_DIR")]
    pub(crate) recording_dir: Option<PathBuf>,

    /// Publish `ffmpeg`'s test pattern and tone instead of Program Output.
    ///
    /// Checks the encoder and the RTMP link on a machine without a usable GPU.
    #[arg(long, env = "MOONBASE_BRIDGE_TEST_PATTERN", value_parser = BoolishValueParser::new())]
    pub(crate) test_pattern: bool,

    /// Adds a 1 kHz tone at -12 dBFS to the program mix, without any device.
    ///
    /// Diagnostics: checks the audio path to ffmpeg and RTMP.
    #[arg(long, env = "MOONBASE_BRIDGE_AUDIO_TEST_TONE", value_parser = BoolishValueParser::new())]
    pub(crate) audio_test_tone: bool,

    /// Replaces the camera and microphone `moonbase:sync-test` with a flash and a beep that start
    /// together, so a recording of the stream shows how far the sound lags the picture.
    ///
    /// Diagnostics: the devices are in no list. Bridge does not check device ids, so a document
    /// that names them loads. Used by `tools/av-check.mjs`.
    #[arg(long, env = "MOONBASE_BRIDGE_AV_SYNC_TEST", value_parser = BoolishValueParser::new())]
    pub(crate) av_sync_test: bool,

    /// Does not play the headphone monitor, and does not advertise `audio_monitor`: the browser
    /// plays it.
    ///
    /// For a second Bridge started for tests, so it does not play on the operator's output.
    #[arg(long, env = "MOONBASE_BRIDGE_NO_MONITOR", value_parser = BoolishValueParser::new())]
    pub(crate) no_monitor: bool,

    /// No tray icon, no menu and no update checks (tests and diagnostics). Accepted and ignored
    /// where there is no tray.
    #[arg(long, env = "MOONBASE_BRIDGE_NO_TRAY", value_parser = BoolishValueParser::new())]
    pub(crate) no_tray: bool,

    /// No automatic update checks, neither for Bridge nor for the browser engine of Linux; "Check for
    /// updates" in the tray menu and a version chosen in Studio still work.
    #[arg(long, env = "MOONBASE_BRIDGE_NO_UPDATE_CHECK", value_parser = BoolishValueParser::new())]
    pub(crate) no_update_check: bool,

    /// Set by the autostart entry on Linux: when Bridge runs already, this start leaves without
    /// telling it.
    #[arg(long, hide = true)]
    pub(crate) autostarted: bool,

    /// The tray icon is added hidden and shows no balloons (smoke tests). Accepted and ignored
    /// where there is no tray.
    #[arg(long, hide = true, env = "MOONBASE_BRIDGE_TRAY_HIDDEN", value_parser = BoolishValueParser::new())]
    pub(crate) tray_hidden: bool,

    /// Most source previews (`/sources/{id}.mjpeg`) open at once. Another one gets `503`.
    #[arg(long, env = "MOONBASE_BRIDGE_MAX_PREVIEWS", default_value_t = crate::previews::DEFAULT_MAX)]
    pub(crate) max_previews: usize,

    /// GPU that draws Program Output: its index in the adapter list Studio shows, or part of its
    /// name. Defaults to the high-performance adapter.
    #[arg(long, env = "MOONBASE_BRIDGE_GPU")]
    pub(crate) gpu: Option<String>,

    /// How captured screens reach the renderer. `cpu` is for diagnosing the GPU path.
    ///
    /// `auto` keeps frames on the GPU when the display is on the renderer's card and the driver
    /// shares textures, and copies through memory otherwise. `cpu` always copies.
    #[arg(long, env = "MOONBASE_BRIDGE_CAPTURE_PATH", value_enum, default_value_t = CapturePathChoice::Auto)]
    pub(crate) capture_path: CapturePathChoice,
}

/// `--capture-path`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum CapturePathChoice {
    /// The GPU path when it works, memory otherwise.
    Auto,
    /// Always through memory.
    Cpu,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn defaults_without_arguments() {
        let cli = Cli::try_parse_from(["moonbase-bridge"]).unwrap();
        assert_eq!(cli.log_dir, None);
        assert_eq!(cli.log_filter, "info");
        assert_eq!(cli.port, DEFAULT_PORT);
        assert!(!cli.simulate_output);
        assert!(!cli.audio_test_tone);
        assert!(!cli.av_sync_test);
        assert!(!cli.no_monitor);
        assert!(!cli.no_tray);
        assert!(!cli.no_update_check);
        assert!(!cli.tray_hidden);
        assert_eq!(cli.capture_path, CapturePathChoice::Auto);
        assert_eq!(cli.ffmpeg, None);
        assert_eq!(cli.recording_dir, None);
        assert_eq!(
            cli.origins,
            vec!["http://localhost:3000".to_owned(), "http://127.0.0.1:3000".to_owned()]
        );
    }

    #[test]
    fn explicit_origin_replaces_the_dev_defaults() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--origin", "https://studio.example"]).unwrap();
        assert_eq!(cli.origins, vec!["https://studio.example".to_owned()]);
    }

    #[test]
    fn the_modules_dir_is_an_option() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--modules-dir", "/tmp/m"]).unwrap();
        assert_eq!(cli.modules_dir, Some(PathBuf::from("/tmp/m")));
        assert_eq!(Cli::try_parse_from(["moonbase-bridge"]).unwrap().modules_dir, None);
    }

    #[test]
    fn the_simulated_studio_is_an_option() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--simulate-studio", "/tmp/pack"]).unwrap();
        assert_eq!(cli.simulate_studio, Some(PathBuf::from("/tmp/pack")));
        assert_eq!(Cli::try_parse_from(["moonbase-bridge"]).unwrap().simulate_studio, None);
    }

    #[test]
    fn scene_preview_option() {
        assert!(!Cli::try_parse_from(["moonbase-bridge"]).unwrap().no_scene_preview);
        let cli = Cli::try_parse_from(["moonbase-bridge", "--no-scene-preview"]).unwrap();
        assert!(cli.no_scene_preview);
    }

    #[test]
    fn hotkey_options() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--hotkeys-file", "/tmp/h.json", "--no-hotkeys"]).unwrap();
        assert_eq!(cli.hotkeys_file, Some(PathBuf::from("/tmp/h.json")));
        assert!(cli.no_hotkeys);
        let cli = Cli::try_parse_from(["moonbase-bridge"]).unwrap();
        assert_eq!(cli.hotkeys_file, None);
        assert!(!cli.no_hotkeys);
    }

    #[test]
    fn repeated_origins_and_port() {
        let cli = Cli::try_parse_from([
            "moonbase-bridge",
            "--port",
            "9",
            "--origin",
            "https://studio.example",
            "--origin",
            "http://127.0.0.1:3000",
        ])
        .unwrap();
        assert_eq!(cli.port, 9);
        assert_eq!(
            cli.origins,
            vec!["https://studio.example".to_owned(), "http://127.0.0.1:3000".to_owned()]
        );
    }

    #[test]
    fn recording_dir_is_read_from_the_flag() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--recording-dir", "/srv/recordings"]).unwrap();
        assert_eq!(cli.recording_dir, Some(PathBuf::from("/srv/recordings")));
    }

    #[test]
    fn ffmpeg_path() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--ffmpeg", "/opt/ffmpeg/bin/ffmpeg"]).unwrap();
        assert_eq!(cli.ffmpeg, Some(PathBuf::from("/opt/ffmpeg/bin/ffmpeg")));
    }

    #[test]
    fn simulate_output_flag() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--simulate-output"]).unwrap();
        assert!(cli.simulate_output);
    }

    #[test]
    fn av_sync_test_flag() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--av-sync-test"]).unwrap();
        assert!(cli.av_sync_test);
    }

    #[test]
    fn audio_test_tone_flag() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--audio-test-tone"]).unwrap();
        assert!(cli.audio_test_tone);
    }

    #[test]
    fn no_monitor_flag() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--no-monitor"]).unwrap();
        assert!(cli.no_monitor);
    }

    #[test]
    fn tray_flags() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--no-tray", "--no-update-check", "--tray-hidden"]).unwrap();
        assert!(cli.no_tray);
        assert!(cli.no_update_check);
        assert!(cli.tray_hidden);
        let cli = Cli::try_parse_from(["moonbase-bridge", "--no-update-check"]).unwrap();
        assert!(!cli.no_tray && cli.no_update_check && !cli.tray_hidden);
    }

    #[test]
    fn tray_flags_are_in_the_help_except_the_hidden_one() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--no-tray"));
        assert!(help.contains("--no-update-check"));
        assert!(!help.contains("--tray-hidden"));
    }

    #[test]
    fn accepts_log_options() {
        let cli = Cli::try_parse_from(["moonbase-bridge", "--log-dir", "/tmp/logs", "--log-filter", "debug"]).unwrap();
        assert_eq!(cli.log_dir, Some(PathBuf::from("/tmp/logs")));
        assert_eq!(cli.log_filter, "debug");
    }
}
