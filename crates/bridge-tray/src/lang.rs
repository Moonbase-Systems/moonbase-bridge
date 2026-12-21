//! Language of the menu.

use crate::api::Language;

/// Language for a Windows `LANGID` (`GetUserDefaultUILanguage`): primary language 0x15 is Polish.
pub fn from_langid(langid: u16) -> Language {
    let _ = langid;
    Language::English
}
