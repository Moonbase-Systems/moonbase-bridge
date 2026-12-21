//! English texts and the lookup for both languages.

use crate::api::Language;

/// Text for `key` in `language`; empty when the key is unknown.
pub fn lookup(language: Language, key: &str) -> &'static str {
    let _ = (language, key);
    ""
}

/// English text for `key`.
pub fn english(key: &str) -> Option<&'static str> {
    let _ = key;
    None
}
