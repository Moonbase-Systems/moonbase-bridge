//! English texts and the lookup for both languages.
//!
//! Texts are looked up by key. A text may contain `{version}`, `{percent}` and `{port}`;
//! [`fill`] replaces them.

use crate::api::Language;
use crate::text_pl::polish;

/// Every key; both languages must have a text for each (checked by a test).
pub const KEYS: &[&str] = &[
    "header",
    "header.zip",
    "status.starting",
    "status.running.connected",
    "status.running.disconnected",
    "status.live.stream",
    "status.live.record",
    "status.live.both",
    "status.stopping",
    "status.failed.port",
    "status.failed.other",
    "stop_stream",
    "stop_recording",
    "open_studio",
    "check",
    "checking",
    "up_to_date",
    "check_failed",
    "install",
    "install_downloaded",
    "downloading",
    "installing",
    "get_from_site",
    "whats_new",
    "open_logs",
    "autostart",
    "restart",
    "quit",
    "confirm.live",
    "refuse.install",
    "notice.update_found.title",
    "notice.update_found.text",
    "notice.up_to_date.text",
    "notice.check_failed.text",
    "notice.download_failed.title",
    "notice.download_failed.text",
    "notice.verify_failed.title",
    "notice.verify_failed.text",
    "notice.deferred.title",
    "notice.deferred.text",
    "notice.install_failed.title",
    "notice.install_failed.text",
    "notice.already_running.title",
    "notice.already_running.text",
    "notice.start_failed.title",
    "notice.start_failed.port",
    "notice.start_failed.other",
    "autostart.linux",
    "notice.update_found.linux",
    "notice.already_running.linux",
    "confirm.menu.info",
    "confirm.menu.quit",
    "confirm.menu.restart",
    "confirm.menu.notice",
];

/// Text for `key` in `language`; empty when the key is unknown.
pub fn lookup(language: Language, key: &str) -> &'static str {
    match language {
        Language::Polish => polish(key),
        Language::English => english(key),
    }
    .unwrap_or("")
}

/// Text for `key` with `{name}` placeholders replaced from `values`.
pub fn fill(language: Language, key: &str, values: &[(&str, &str)]) -> String {
    let mut text = lookup(language, key).to_owned();
    for (name, value) in values {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

/// Cuts `text` to at most `max` UTF-16 units, never inside a surrogate pair.
pub fn cut_utf16(text: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

/// English text for `key`.
pub fn english(key: &str) -> Option<&'static str> {
    Some(match key {
        "header" => "MoonBase Bridge {version}",
        "header.zip" => "MoonBase Bridge {version} (zip version)",
        "status.starting" => "Starting…",
        "status.running.connected" => "Running on port {port} · Studio connected",
        "status.running.disconnected" => "Running on port {port} · Studio not connected",
        "status.live.stream" => "Live: streaming",
        "status.live.record" => "Live: recording",
        "status.live.both" => "Live: streaming and recording",
        "status.stopping" => "Shutting down…",
        "status.failed.port" => "Not running: port {port} is in use",
        "status.failed.other" => "Not running: start failed",
        "stop_stream" => "Stop stream",
        "stop_recording" => "Stop recording",
        "open_studio" => "Open MoonBase Studio",
        "check" => "Check for updates",
        "checking" => "Checking for updates…",
        "up_to_date" => "You have the latest version",
        "check_failed" => "Could not check for updates",
        "install" => "Install update {version}",
        "install_downloaded" => "Install downloaded update {version}",
        "downloading" => "Downloading {version}… {percent}%",
        "installing" => "Installing {version}…",
        "get_from_site" => "Get version {version} from the website",
        "whats_new" => "What's new in {version}",
        "open_logs" => "Open logs folder",
        "autostart" => "Start with Windows",
        "restart" => "Restart",
        "quit" => "Quit",
        "confirm.live" => "A stream or recording is in progress. Quitting Bridge cuts it off at once.\n\nQuit anyway?",
        "refuse.install" => {
            "A stream or recording is in progress. Stop it in MoonBase Studio, then install the update."
        }
        "notice.update_found.title" => "Bridge update available",
        "notice.update_found.text" => {
            "Version {version} is ready. Click the MoonBase Bridge icon in the tray to download it."
        }
        "notice.up_to_date.text" => "MoonBase Bridge {version} is up to date.",
        "notice.check_failed.text" => "Check your internet connection and try again in a moment.",
        "notice.download_failed.title" => "Could not download the update",
        "notice.download_failed.text" => "Downloading version {version} failed. Try again in a moment.",
        "notice.verify_failed.title" => "The downloaded file is damaged",
        "notice.verify_failed.text" => {
            "The file for version {version} does not match its checksum and was deleted. Try downloading it again."
        }
        "notice.deferred.title" => "Update waits for the end of the stream",
        "notice.deferred.text" => {
            "Version {version} is downloaded. Install it from the tray menu when your stream or recording ends."
        }
        "notice.install_failed.title" => "Could not install the update",
        "notice.install_failed.text" => {
            "The installer did not start. Bridge is still running. Try again or get the version from the website."
        }
        "notice.already_running.title" => "MoonBase Bridge is already running",
        "notice.already_running.text" => "MoonBase Bridge is already running — its icon is here, in the tray.",
        "notice.start_failed.title" => "MoonBase Bridge did not start",
        "notice.start_failed.port" => {
            "Port {port} is in use by another program. Close it or start Bridge on another port."
        }
        "notice.start_failed.other" => "An error occurred while starting. Details are in the logs folder.",
        "autostart.linux" => "Start at login",
        "notice.update_found.linux" => {
            "Version {version} is out. Open the menu of the MoonBase Bridge icon to get it from the website."
        }
        "notice.already_running.linux" => "MoonBase Bridge is already running.",
        "confirm.menu.info" => "A stream or recording is in progress",
        "confirm.menu.quit" => "Cut it off and quit",
        "confirm.menu.restart" => "Cut it off and restart",
        "confirm.menu.notice" => {
            "A stream or recording is in progress. To cut it off, open the menu again and confirm there."
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_have_every_key() {
        for key in KEYS {
            assert!(english(key).is_some(), "English: {key}");
            assert!(polish(key).is_some(), "Polish: {key}");
        }
    }

    #[test]
    fn placeholders_match_between_languages() {
        for key in KEYS {
            for name in ["{version}", "{percent}", "{port}"] {
                assert_eq!(
                    english(key).is_some_and(|t| t.contains(name)),
                    polish(key).is_some_and(|t| t.contains(name)),
                    "{key} {name}"
                );
            }
        }
    }

    #[test]
    fn unknown_key_is_empty() {
        assert_eq!(lookup(Language::English, "nope"), "");
        assert_eq!(lookup(Language::Polish, "nope"), "");
        assert!(english("nope").is_none());
    }

    #[test]
    fn fill_replaces_every_placeholder() {
        let text = fill(
            Language::English,
            "downloading",
            &[("version", "0.1.2"), ("percent", "45")],
        );
        assert_eq!(text, "Downloading 0.1.2… 45%");
    }

    #[test]
    fn cut_never_splits_a_surrogate_pair() {
        assert_eq!(cut_utf16("abc", 2), "ab");
        assert_eq!(cut_utf16("ab😀", 3), "ab");
        assert_eq!(cut_utf16("ab😀", 4), "ab😀");
        assert_eq!(cut_utf16("żółć", 4), "żółć");
    }
}
