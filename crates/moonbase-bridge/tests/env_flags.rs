//! Scripts and the installer check turn flags on with `MOONBASE_BRIDGE_...=1`. Clap's plain
//! bool parser takes only `true` or `false`, and Bridge used to refuse to start with `1`.

use std::process::Command;

const FLAGS: [&str; 8] = [
    "MOONBASE_BRIDGE_SIMULATE_OUTPUT",
    "MOONBASE_BRIDGE_TEST_PATTERN",
    "MOONBASE_BRIDGE_AUDIO_TEST_TONE",
    "MOONBASE_BRIDGE_AV_SYNC_TEST",
    "MOONBASE_BRIDGE_NO_MONITOR",
    "MOONBASE_BRIDGE_NO_TRAY",
    "MOONBASE_BRIDGE_NO_UPDATE_CHECK",
    "MOONBASE_BRIDGE_TRAY_HIDDEN",
];

/// Runs Bridge with the variable set and a bad log filter, so it stops right after parsing.
fn run(var: &str, value: &str) -> (Option<i32>, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    let out = Command::new(env!("CARGO_BIN_EXE_moonbase-bridge"))
        .env(var, value)
        .arg("--log-dir")
        .arg(dir.path())
        .args(["--log-filter", "a[b="])
        .output()
        .expect("bridge runs");
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn every_env_flag_takes_one_zero_and_words() {
    for var in FLAGS {
        for value in ["1", "0", "true", "false", "yes", "off"] {
            let (code, stderr) = run(var, value);
            assert!(
                stderr.contains("invalid log filter"),
                "{var}={value} was refused: {stderr}"
            );
            assert_eq!(code, Some(1), "{var}={value}: {stderr}");
        }
    }
}

#[test]
fn a_bad_env_value_is_still_refused() {
    let (code, stderr) = run("MOONBASE_BRIDGE_NO_TRAY", "maybe");
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("MOONBASE_BRIDGE_NO_TRAY") || stderr.contains("invalid value"),
        "{stderr}"
    );
}
