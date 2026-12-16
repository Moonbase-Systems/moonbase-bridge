//! The name of a recording file. The project name is text from the document, so it is never
//! trusted as it is.

/// Characters of the project name that stay in the file name.
const MAX_NAME_CHARS: usize = 80;
/// The same limit in bytes, for file systems that count bytes (255 on ext4). The whole name adds
/// the stamp and the extension.
const MAX_NAME_BYTES: usize = 150;
/// What an empty name becomes.
const FALLBACK: &str = "MoonBase";
/// Collisions tried before the last candidate is given back. `-n` in the `ffmpeg` arguments is
/// the guard that really prevents an overwrite.
const MAX_COPIES: u32 = 9_999;

/// Names Windows keeps for devices, with or without an extension.
const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// `{project}-{stamp}.mkv`, or `{project}-{stamp}-2.mkv`, `-3`, ... when `taken` says the name is
/// in use. `taken` gets the whole file name.
///
/// `stamp` comes from Bridge (`YYYYMMDD-HHMMSS`). The project name loses path separators,
/// characters Windows refuses, control and direction-changing characters, and dots and spaces at
/// both ends; it is cut to [`MAX_NAME_CHARS`] characters, and a name Windows keeps for a device
/// gets a `_` in front.
pub fn file_name(project: &str, stamp: &str, taken: impl Fn(&str) -> bool) -> String {
    let stem = format!("{}-{}", clean_project(project), clean(stamp));
    let name = format!("{stem}.mkv");
    if !taken(&name) {
        return name;
    }
    let mut candidate = name;
    for copy in 2..=MAX_COPIES {
        candidate = format!("{stem}-{copy}.mkv");
        if !taken(&candidate) {
            break;
        }
    }
    candidate
}

fn clean_project(project: &str) -> String {
    let mut name = clean(project);
    name = trim_edges(&name).to_owned();
    name = name.chars().take(MAX_NAME_CHARS).collect();
    while name.len() > MAX_NAME_BYTES {
        name.pop();
    }
    // Cutting can leave a space or a dot at the end.
    let name = trim_edges(&name);
    if name.is_empty() {
        return FALLBACK.to_owned();
    }
    if reserved(name) {
        return format!("_{name}");
    }
    name.to_owned()
}

/// Replaces what no file name may hold on Windows, and what hides or reorders text.
fn clean(text: &str) -> String {
    text.chars()
        .map(|character| {
            let bad = matches!(character, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || character.is_control()
                || matches!(character, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
            if bad { '-' } else { character }
        })
        .collect()
}

fn trim_edges(text: &str) -> &str {
    text.trim_matches(|character| character == '.' || character == ' ')
}

/// `CON`, `COM1` and the like, in any case, also before an extension.
fn reserved(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim_end().to_uppercase();
    if RESERVED.contains(&base.as_str()) {
        return true;
    }
    let numbered = |prefix: &str| {
        base.strip_prefix(prefix).is_some_and(|rest| {
            matches!(
                rest,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    };
    numbered("COM") || numbered("LPT")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const STAMP: &str = "20261216-143012";

    fn free(project: &str) -> String {
        file_name(project, STAMP, |_| false)
    }

    #[test]
    fn a_plain_name_gets_the_stamp_and_the_extension() {
        assert_eq!(free("Wywiad"), "Wywiad-20261216-143012.mkv");
        assert_eq!(free("Wywiad z Żółwiem"), "Wywiad z Żółwiem-20261216-143012.mkv");
    }

    #[test]
    fn a_path_cannot_come_out_of_a_name() {
        for (project, want) in [
            ("../../x", "-..-x"),
            ("..\\..\\Windows\\x", "-..-Windows-x"),
            ("/etc/passwd", "-etc-passwd"),
            ("C:\\Users\\x", "C--Users-x"),
            ("\\\\server\\share", "--server-share"),
            ("a<b>c:d\"e|f?g*h", "a-b-c-d-e-f-g-h"),
        ] {
            let name = free(project);
            assert_eq!(name, format!("{want}-{STAMP}.mkv"), "{project}");
            assert!(!name.contains(['/', '\\', ':']), "{name}");
        }
    }

    #[test]
    fn control_and_direction_characters_go() {
        assert_eq!(free("a\nb\tc\0d"), "a-b-c-d-20261216-143012.mkv");
        assert_eq!(free("fdp.\u{202E}gnp"), "fdp.-gnp-20261216-143012.mkv");
        assert_eq!(free("a\u{200B}b\u{FEFF}"), "a-b--20261216-143012.mkv");
    }

    #[test]
    fn dots_and_spaces_are_trimmed_at_both_ends() {
        assert_eq!(free(" . Wywiad. . "), "Wywiad-20261216-143012.mkv");
        assert_eq!(free("..."), "MoonBase-20261216-143012.mkv");
    }

    #[test]
    fn empty_names_become_moonbase() {
        assert_eq!(free(""), "MoonBase-20261216-143012.mkv");
        assert_eq!(free("   "), "MoonBase-20261216-143012.mkv");
    }

    #[test]
    fn windows_device_names_get_an_underscore() {
        for project in [
            "CON", "con", "Prn", "AUX", "nul", "COM1", "lpt9", "COM²", "CON.txt", "con .",
        ] {
            let name = free(project);
            assert!(name.starts_with('_'), "{project} -> {name}");
        }
        for project in ["CONSOLE", "COM10", "COM0", "LPT", "Concert"] {
            assert!(!free(project).starts_with('_'), "{project}");
        }
        assert_eq!(free("CON"), "_CON-20261216-143012.mkv");
    }

    #[test]
    fn emoji_stay_and_long_names_are_cut() {
        assert_eq!(free("Live 🎙️ show"), "Live 🎙️ show-20261216-143012.mkv");
        let long = free(&"ż".repeat(300));
        assert_eq!(
            long,
            format!("{}-{STAMP}.mkv", "ż".repeat(75)),
            "150 bytes, not 80 characters"
        );
        let ascii = free(&"a".repeat(300));
        assert_eq!(ascii, format!("{}-{STAMP}.mkv", "a".repeat(80)));
        let emoji = free(&"🎙".repeat(300));
        assert_eq!(emoji, format!("{}-{STAMP}.mkv", "🎙".repeat(37)));
        // A cut that ends on a space does not leave it there.
        let spaced = free(&format!("{} {}", "a".repeat(79), "b".repeat(10)));
        assert_eq!(spaced, format!("{}-{STAMP}.mkv", "a".repeat(79)));
    }

    #[test]
    fn a_name_in_use_gets_the_next_number() {
        let used = ["P-20261216-143012.mkv", "P-20261216-143012-2.mkv"];
        assert_eq!(
            file_name("P", STAMP, |name| used.contains(&name)),
            "P-20261216-143012-3.mkv"
        );
        assert_eq!(
            file_name("P", STAMP, |name| name == "P-20261216-143012-2.mkv"),
            "P-20261216-143012.mkv",
            "the first name is free"
        );
    }

    #[test]
    fn a_name_that_is_always_taken_still_ends() {
        assert_eq!(file_name("P", STAMP, |_| true), "P-20261216-143012-9999.mkv");
    }
}
