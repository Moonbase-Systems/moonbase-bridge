//! The values a plugin gets: the stored ones of the document, cleaned against its manifest, so
//! the plugin always has a complete, valid set.

use bridge_contract::{PluginField, PluginManifest};
use serde_json::{Map, Value};

/// Every field of the manifest with a valid value. The key of a general field is its `id`, of a
/// tool's field `toolId.fieldId`. A missing or wrong stored value takes the default, a number
/// outside its range is clamped, a slider value moves to the grid, unknown keys are dropped.
#[must_use]
pub fn clean_values(manifest: &PluginManifest, stored: Option<&Map<String, Value>>) -> Map<String, Value> {
    let general = manifest.fields.iter().map(|field| (field.id().to_owned(), field));
    let tools = manifest.tools.iter().flat_map(|tool| {
        tool.fields
            .iter()
            .map(move |field| (format!("{}.{}", tool.id, field.id()), field))
    });
    general
        .chain(tools)
        .map(|(key, field)| {
            let value = clean(field, stored.and_then(|stored| stored.get(&key)));
            (key, value)
        })
        .collect()
}

fn clean(field: &PluginField, stored: Option<&Value>) -> Value {
    match field {
        PluginField::Toggle { default, .. } => Value::Bool(stored.and_then(Value::as_bool).unwrap_or(*default)),
        PluginField::Slider {
            min,
            max,
            step,
            default,
            ..
        } => number(snap(finite(stored).unwrap_or(*default), *min, *max, *step)),
        PluginField::Number { min, max, default, .. } => number(finite(stored).unwrap_or(*default).clamp(*min, *max)),
        PluginField::Select { options, default, .. } => Value::from(
            stored
                .and_then(Value::as_str)
                .filter(|value| options.iter().any(|option| option.value == *value))
                .unwrap_or(default),
        ),
    }
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|value| value.is_finite())
}

/// The point of the grid `min + k * step` inside `min..=max` nearest to `value`.
fn snap(value: f64, min: f64, max: f64, step: f64) -> f64 {
    let mut steps = ((value.clamp(min, max) - min) / step).round();
    if min + steps * step > max + step * 1e-6 {
        steps -= 1.0;
    }
    let snapped = min + steps * step;
    // `0.1 * 3` is not `0.3`: cut the noise of the arithmetic off.
    if snapped.abs() < 1e12 {
        ((snapped * 1e9).round() / 1e9).clamp(min, max)
    } else {
        snapped
    }
}

/// A whole number is written without a fraction: `3000`, not `3000.0`.
fn number(value: f64) -> Value {
    #[expect(clippy::cast_possible_truncation, reason = "whole and far inside `i64`")]
    if value.fract() == 0.0 && value.abs() < 9e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn manifest() -> PluginManifest {
        let mut value: Value = serde_json::from_str(include_str!(
            "../../bridge-contract/tests/plugin-examples/manifest.json"
        ))
        .expect("json");
        value["fields"] = json!([
            { "id": "minShotMs", "type": "slider", "name": "S", "min": 500, "max": 20000, "step": 100, "default": 3000 },
            { "id": "gain", "type": "slider", "name": "G", "min": 0, "max": 1, "step": 0.3, "default": 0 },
            { "id": "hold", "type": "number", "name": "H", "min": 0, "max": 10, "default": 1.5 },
            { "id": "style", "type": "select", "name": "St", "default": "calm",
              "options": [{ "value": "calm", "name": "C" }, { "value": "lively", "name": "L" }] }
        ]);
        crate::manifest::parse_manifest(value.to_string().as_bytes()).expect("valid")
    }

    fn cleaned(stored: &Value) -> Value {
        Value::Object(clean_values(&manifest(), stored.as_object()))
    }

    #[test]
    fn nothing_stored_gives_every_default() {
        let expected = json!({
            "minShotMs": 3000, "gain": 0, "hold": 1.5, "style": "calm", "face.enabled": true, "face.weight": 3
        });
        assert_eq!(Value::Object(clean_values(&manifest(), None)), expected);
    }

    #[test]
    fn numbers_are_clamped_and_moved_to_the_grid() {
        let value = cleaned(&json!({ "minShotMs": 3149, "gain": 0.65, "hold": 99, "face.weight": -1 }));
        assert_eq!(value["minShotMs"], json!(3100));
        assert_eq!(value["gain"], json!(0.6));
        assert_eq!(value["hold"], json!(10));
        assert_eq!(value["face.weight"], json!(0));
        // The grid does not reach `max`: stay on the last point inside.
        assert_eq!(cleaned(&json!({ "gain": 5 }))["gain"], json!(0.9));
        assert_eq!(cleaned(&json!({ "minShotMs": 1e300 }))["minShotMs"], json!(20000));
    }

    #[test]
    fn wrong_types_unknown_options_and_unknown_keys() {
        let value = cleaned(&json!({
            "minShotMs": "4000", "style": "wild", "face.enabled": 1, "gone": true, "face.gone": 1
        }));
        assert_eq!(value["minShotMs"], json!(3000));
        assert_eq!(value["style"], json!("calm"));
        assert_eq!(value["face.enabled"], json!(true));
        assert_eq!(value.as_object().expect("object").len(), 6);
        assert_eq!(cleaned(&json!({ "style": "lively" }))["style"], json!("lively"));
    }
}
