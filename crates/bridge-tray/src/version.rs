//! Version comparison by semver section 11.

use std::cmp::Ordering;

/// A parsed version, without build metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Major, minor, patch.
    pub core: [u64; 3],
    /// Dot-separated pre-release parts; empty for a release.
    pub pre: Vec<String>,
}

fn ident_chars_ok(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_numeric(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
}

fn number_ok(part: &str) -> bool {
    is_numeric(part) && (part.len() == 1 || !part.starts_with('0'))
}

/// Parses `1.2.3` or `1.2.3-rc.1+build`; a leading `v` is accepted only when `tag` is true.
pub fn parse(text: &str, tag: bool) -> Option<Version> {
    let text = if tag {
        text.strip_prefix('v').unwrap_or(text)
    } else {
        text
    };
    let (rest, build) = match text.split_once('+') {
        Some((rest, build)) => (rest, Some(build)),
        None => (text, None),
    };
    if let Some(build) = build
        && !build.split('.').all(ident_chars_ok)
    {
        return None;
    }
    let (core_text, pre_text) = match rest.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (rest, None),
    };
    let mut numbers = core_text.split('.');
    let mut core = [0_u64; 3];
    for slot in &mut core {
        let part = numbers.next()?;
        if !number_ok(part) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if numbers.next().is_some() {
        return None;
    }
    let mut pre = Vec::new();
    if let Some(pre_text) = pre_text {
        for part in pre_text.split('.') {
            if !ident_chars_ok(part) || (is_numeric(part) && !number_ok(part)) {
                return None;
            }
            pre.push(part.to_owned());
        }
    }
    Some(Version { core, pre })
}

fn compare_part(a: &str, b: &str) -> Ordering {
    match (is_numeric(a), is_numeric(b)) {
        // No leading zeros, so a longer number is a bigger one.
        (true, true) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

/// Orders two versions by semver.
pub fn compare(a: &Version, b: &Version) -> Ordering {
    a.core.cmp(&b.core).then_with(|| {
        match (a.pre.is_empty(), b.pre.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            (false, false) => {}
        }
        for (x, y) in a.pre.iter().zip(&b.pre) {
            let order = compare_part(x, y);
            if order != Ordering::Equal {
                return order;
            }
        }
        a.pre.len().cmp(&b.pre.len())
    })
}

/// True when `candidate` is newer than `current`; a pre-release `current` is offered the stable
/// release of the same or a higher number, which semver already orders above it.
pub fn is_newer(candidate: &Version, current: &Version) -> bool {
    compare(candidate, current) == Ordering::Greater
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        parse(text, false).expect("valid version")
    }

    #[test]
    fn semver_chain_is_ordered() {
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for pair in chain.windows(2) {
            assert_eq!(compare(&v(pair[0]), &v(pair[1])), Ordering::Less, "{pair:?}");
            assert_eq!(compare(&v(pair[1]), &v(pair[0])), Ordering::Greater);
            assert!(is_newer(&v(pair[1]), &v(pair[0])));
            assert!(!is_newer(&v(pair[0]), &v(pair[1])));
        }
    }

    #[test]
    fn numbers_are_numbers() {
        assert!(is_newer(&v("0.1.10"), &v("0.1.9")));
        assert!(is_newer(&v("1.0.0"), &v("0.99.99")));
        assert!(is_newer(
            &v("1.0.0-99999999999999999999999"),
            &v("1.0.0-9999999999999999999999")
        ));
    }

    #[test]
    fn equal_is_not_newer_and_build_is_ignored() {
        assert!(!is_newer(&v("0.1.1+abc"), &v("0.1.1")));
        assert_eq!(compare(&v("0.1.1+a"), &v("0.1.1+b")), Ordering::Equal);
        assert!(!is_newer(&v("0.1.1"), &v("0.1.1")));
    }

    #[test]
    fn v_prefix_only_on_tags() {
        assert_eq!(parse("v1.2.3", true), parse("1.2.3", true));
        assert!(parse("v1.2.3", false).is_none());
        assert!(parse("vv1.2.3", true).is_none());
        assert!(parse("V1.2.3", true).is_none());
    }

    #[test]
    fn rejects_bad_versions() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.x",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3-01",
            "1.2.3+",
            "1.2.3+a..b",
            "1.2.3-a_b",
            " 1.2.3",
            "1.2.3 ",
            "-1.2.3",
            "1.2.3-é",
            "99999999999999999999.0.0",
        ] {
            assert!(parse(bad, true).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn accepts_edge_forms() {
        assert_eq!(v("0.0.0").core, [0, 0, 0]);
        assert_eq!(v("1.2.3-0.a-b.0a").pre, ["0", "a-b", "0a"]);
        assert!(parse("1.2.3-rc.1+build.5", false).is_some());
    }

    #[test]
    fn running_prerelease_is_offered_the_stable() {
        assert!(is_newer(&v("0.2.0"), &v("0.2.0-rc.1")));
        assert!(!is_newer(&v("0.2.0-rc.1"), &v("0.2.0")));
    }
}
