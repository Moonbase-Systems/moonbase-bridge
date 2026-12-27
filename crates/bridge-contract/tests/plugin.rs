//! The plugin standard's lines and manifest match the schemas for plugin authors and survive a
//! serde round-trip. `tests/plugin-examples/` follows `docs/director-plugins.md`.

use std::fs;
use std::path::PathBuf;

use bridge_contract::{HostMessage, PluginManifest, PluginMessage};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn read(dir: &str, name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(dir).join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// Deserialize and serialize again. Numbers are compared as numbers: `3` and `3.0` are the same
/// to a plugin.
fn round_trip<T: Serialize + DeserializeOwned>(value: &Value, name: &str) {
    let typed: T = serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{name}: {error}"));
    let back = serde_json::to_value(&typed).unwrap_or_else(|error| panic!("{name}: {error}"));
    pretty_assertions::assert_eq!(floats(&back), floats(value), "{name} round-trip");
}

fn floats(value: &Value) -> Value {
    match value {
        Value::Number(number) => number.as_f64().map_or_else(|| value.clone(), Value::from),
        Value::Array(items) => items.iter().map(floats).collect(),
        Value::Object(map) => map.iter().map(|(key, value)| (key.clone(), floats(value))).collect(),
        _ => value.clone(),
    }
}

fn check(validator: &jsonschema::Validator, name: &str, value: &Value) {
    if let Err(error) = validator.validate(value) {
        panic!("{name} does not match the schema: {error}");
    }
}

#[test]
fn plugin_messages_match_and_round_trip() {
    let schema = read("../../schema", "director-plugin-messages.json");
    let validator = jsonschema::validator_for(&schema).expect("schema");
    for name in [
        "hello",
        "stage",
        "settings",
        "state",
        "levels",
        "cut-result",
        "cut-result-ok",
        "next-cancelled",
    ] {
        let value = read("tests/plugin-examples", &format!("{name}.json"));
        check(&validator, name, &value);
        round_trip::<HostMessage>(&value, name);
    }
    for name in ["ready", "status", "next", "next-withdrawn", "cut"] {
        let value = read("tests/plugin-examples", &format!("{name}.json"));
        check(&validator, name, &value);
        round_trip::<PluginMessage>(&value, name);
    }
}

#[test]
fn the_manifest_of_the_standard_is_accepted() {
    let schema = read("../../schema", "director-manifest.json");
    let validator = jsonschema::validator_for(&schema).expect("schema");
    let value = read("tests/plugin-examples", "manifest.json");
    check(&validator, "manifest", &value);
    let manifest: PluginManifest = serde_json::from_value(value).expect("parses");
    assert_eq!(manifest.id, "moonbase.podcast");
    assert_eq!(manifest.inputs.frames.width(), Some(320));
    assert_eq!(manifest.inputs.audio.sample_rate(), Some(16_000));
}
