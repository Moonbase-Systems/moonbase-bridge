//! Language of the menu.

use crate::api::Language;

/// Primary language id of Polish (`LANG_POLISH`).
const LANG_POLISH: u16 = 0x15;

/// Language for a Windows `LANGID` (`GetUserDefaultUILanguage`): primary language 0x15 is Polish.
///
/// The primary language is the low 10 bits; the sublanguage above it does not matter.
pub fn from_langid(langid: u16) -> Language {
    if langid & 0x03ff == LANG_POLISH {
        Language::Polish
    } else {
        Language::English
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polish_in_every_sublanguage() {
        assert_eq!(from_langid(0x0415), Language::Polish);
        assert_eq!(from_langid(0x0015), Language::Polish);
        assert_eq!(from_langid(0x0815), Language::Polish);
        assert_eq!(from_langid(0xfc15), Language::Polish);
    }

    #[test]
    fn everything_else_is_english() {
        for langid in [0x0409, 0x0809, 0x0407, 0x0419, 0x0000, 0x0014, 0x0016, 0x0415 ^ 0x0100] {
            assert_eq!(from_langid(langid), Language::English, "{langid:#06x}");
        }
    }
}
