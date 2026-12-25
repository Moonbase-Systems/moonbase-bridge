//! Language of the menu from the locale variables.

use std::ffi::OsString;

use crate::api::Language;

/// Polish when the first non-empty of `LC_ALL`, `LC_MESSAGES` and `LANG` names it.
pub fn from_env() -> Language {
    from_values(["LC_ALL", "LC_MESSAGES", "LANG"].map(std::env::var_os))
}

fn from_values(values: impl IntoIterator<Item = Option<OsString>>) -> Language {
    let locale = values.into_iter().flatten().find(|value| !value.is_empty());
    let polish = locale.is_some_and(|value| {
        let value = value.to_string_lossy();
        let language = value.split(['_', '.', '@']).next().unwrap_or_default();
        language == "pl"
    });
    if polish { Language::Polish } else { Language::English }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(values: [&str; 3]) -> Language {
        from_values(values.map(|value| Some(OsString::from(value))))
    }

    #[test]
    fn the_first_set_variable_decides() {
        assert_eq!(of(["", "", "pl_PL.UTF-8"]), Language::Polish);
        assert_eq!(of(["en_US.UTF-8", "", "pl_PL.UTF-8"]), Language::English);
        assert_eq!(of(["", "pl", "en_GB"]), Language::Polish);
        assert_eq!(of(["C", "", ""]), Language::English);
        assert_eq!(from_values([None, None, None]), Language::English);
        assert_eq!(of(["", "", "plt_MG"]), Language::English);
    }
}
