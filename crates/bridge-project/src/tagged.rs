//! Deserialization helpers shared by every tagged union in the document.
//!
//! Serde's internally tagged enums cannot keep an unknown tag as data, and they lose the path
//! of an error inside a variant. Each union here reads the JSON value, looks at the tag, and
//! parses a known variant strictly. An unknown tag becomes the union's `Unknown` variant.
//!
//! A failure inside a nested value is reported as [`NESTED`] + inner path + [`NESTED`] +
//! message. [`crate::ParseError`] joins those pieces back into one path.

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// Separator between an inner path and the rest of an error message.
pub(crate) const NESTED: char = '\u{1f}';

/// Deserializes `T` from `value` and keeps the path of a failure inside `value`.
pub(crate) fn nested<T: DeserializeOwned, E: serde::de::Error>(value: &Value) -> Result<T, E> {
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path().to_string();
        let inner = error.into_inner().to_string();
        if path == "." {
            E::custom(inner)
        } else {
            E::custom(format!("{NESTED}{path}{NESTED}{inner}"))
        }
    })
}

/// Reads a union tagged by `tag`.
///
/// `known` parses the variant for a tag it recognizes and returns `None` otherwise. `unknown`
/// builds the fallback from the tag.
pub(crate) fn deserialize_tagged<'de, D, T>(
    deserializer: D,
    tag: &'static str,
    known: impl FnOnce(&str, &Value) -> Option<Result<T, D::Error>>,
    unknown: impl FnOnce(String) -> T,
) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let Some(name) = value.get(tag).and_then(Value::as_str) else {
        return Err(D::Error::missing_field(tag));
    };
    match known(name, &value) {
        Some(result) => result,
        None => Ok(unknown(name.to_owned())),
    }
}

/// Builds a union with an `Unknown { kind }` fallback.
///
/// ```ignore
/// tagged_union!(Background, "kind", {
///     "color" => Color(ColorBackground),
///     "blur" => Blur(Blur) in parameters,
///     "none" => None,
/// });
/// ```
///
/// `in field` reads the payload from that field of the object. A variant without a payload
/// ignores everything but the tag.
macro_rules! tagged_union {
    ($name:ident, $tag:literal, { $($lit:literal => $variant:ident $(($payload:ty) $(in $field:ident)?)?),* $(,)? }) => {
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::tagged::deserialize_tagged(
                    deserializer,
                    $tag,
                    |name, value| match name {
                        $($lit => Some(tagged_union!(@parse D, value, $name, $variant $(, $payload $(, $field)?)?)),)*
                        _ => None,
                    },
                    |kind| $name::Unknown { kind },
                )
            }
        }
    };
    (@parse $d:ident, $value:ident, $name:ident, $variant:ident, $payload:ty, $field:ident) => {{
        #[derive(::serde::Deserialize)]
        struct Wrapper {
            $field: $payload,
        }
        $crate::tagged::nested::<Wrapper, $d::Error>($value).map(|wrapper| $name::$variant(wrapper.$field))
    }};
    (@parse $d:ident, $value:ident, $name:ident, $variant:ident, $payload:ty) => {
        $crate::tagged::nested::<$payload, $d::Error>($value).map($name::$variant)
    };
    (@parse $d:ident, $value:ident, $name:ident, $variant:ident) => {{
        let _ = $value;
        Ok($name::$variant)
    }};
}

pub(crate) use tagged_union;

/// Splits a message produced by [`nested`] into path segments and the final text.
pub(crate) fn split_nested(message: &str) -> (Vec<&str>, &str) {
    let mut segments = Vec::new();
    let mut rest = message;
    while let Some(after) = rest.strip_prefix(NESTED) {
        let Some((path, tail)) = after.split_once(NESTED) else {
            break;
        };
        segments.push(path);
        rest = tail;
    }
    (segments, rest)
}

/// Joins path segments the way `serde_path_to_error` prints them: `a.b[0].c`.
pub(crate) fn join_path<'a>(segments: impl IntoIterator<Item = &'a str>) -> String {
    let mut path = String::new();
    for segment in segments {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if !path.is_empty() && !segment.starts_with('[') {
            path.push('.');
        }
        path.push_str(segment);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_nested_paths() {
        let message = format!("{NESTED}scenes[0]{NESTED}{NESTED}settings.fitMode{NESTED}unknown variant");
        let (segments, rest) = split_nested(&message);
        assert_eq!(segments, ["scenes[0]", "settings.fitMode"]);
        assert_eq!(rest, "unknown variant");
        assert_eq!(join_path(segments), "scenes[0].settings.fitMode");
    }

    #[test]
    fn index_segments_join_without_a_dot() {
        assert_eq!(
            join_path(["project", "scenes", "[2]", "elements"]),
            "project.scenes[2].elements"
        );
    }
}
