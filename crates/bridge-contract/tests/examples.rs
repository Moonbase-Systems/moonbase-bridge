//! Every committed example matches the schema and survives a serde round-trip.

use std::fs;
use std::path::{Path, PathBuf};

use bridge_contract::{
    AssetList, CONTRACT_VERSION, ClientFrame, ClientFrameError, ErrorCode, HealthResponse, ServerFrame,
    parse_client_frame,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/examples")
}

fn load_schema(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema")
        .join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// `type` constants of every variant in a committed frame schema.
fn frame_types(schema: &Value) -> Vec<String> {
    schema["oneOf"]
        .as_array()
        .expect("frame schema has oneOf")
        .iter()
        .map(|variant| {
            variant["properties"]["type"]["const"]
                .as_str()
                .expect("variant has a const type")
                .to_owned()
        })
        .collect()
}

fn validator(schema: &Value) -> jsonschema::Validator {
    jsonschema::validator_for(schema).expect("compile schema")
}

fn assert_valid(validator: &jsonschema::Validator, value: &Value, name: &str) {
    if let Err(error) = validator.validate(value) {
        panic!("{name} does not match the schema: {error}");
    }
}

fn round_trip<T>(value: &Value, name: &str)
where
    T: Serialize + DeserializeOwned,
{
    let typed: T = serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{name} deserialize: {error}"));
    let back = serde_json::to_value(&typed).unwrap_or_else(|error| panic!("{name} serialize: {error}"));
    pretty_assertions::assert_eq!(back, *value, "{name} round-trip");
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .expect("example file name")
        .to_owned()
}

#[test]
fn examples_match_and_round_trip() {
    let client_json = load_schema("client-frame.json");
    let server_json = load_schema("server-frame.json");
    let client_frame_types = frame_types(&client_json);
    let server_frame_types = frame_types(&server_json);
    let client_schema = validator(&client_json);
    let server_schema = validator(&server_json);
    let health_schema = validator(&load_schema("health.json"));
    let asset_list_schema = validator(&load_schema("asset-list.json"));

    let mut paths: Vec<PathBuf> = fs::read_dir(examples_dir())
        .expect("examples directory")
        .map(|entry| entry.expect("example entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty());

    let mut client_types = Vec::new();
    let mut server_types = Vec::new();

    for path in &paths {
        let name = file_name(path);
        let text = fs::read_to_string(path).unwrap_or_else(|error| panic!("read {name}: {error}"));
        let value: Value = serde_json::from_str(&text).unwrap_or_else(|error| panic!("{name} is not JSON: {error}"));

        if name == "health.json" {
            assert_valid(&health_schema, &value, &name);
            round_trip::<HealthResponse>(&value, &name);
            continue;
        }
        if name == "asset-list.json" {
            assert_valid(&asset_list_schema, &value, &name);
            round_trip::<AssetList>(&value, &name);
            continue;
        }

        let frame_type = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{name} has no type"));

        if client_frame_types.iter().any(|known| known == frame_type) {
            assert_valid(&client_schema, &value, &name);
            round_trip::<ClientFrame>(&value, &name);
            parse_client_frame(text.as_bytes()).unwrap_or_else(|error| panic!("{name} did not parse: {error}"));
            client_types.push(frame_type.to_owned());
        } else {
            assert!(
                server_frame_types.iter().any(|known| known == frame_type),
                "{name} has type {frame_type}, which neither schema declares"
            );
            assert_valid(&server_schema, &value, &name);
            round_trip::<ServerFrame>(&value, &name);
            server_types.push(frame_type.to_owned());
        }
    }

    for command in &client_frame_types {
        assert!(
            client_types.iter().any(|seen| seen == command),
            "missing example for {command}"
        );
    }
    for frame_type in &server_frame_types {
        assert!(
            server_types.iter().any(|seen| seen == frame_type),
            "missing example for {frame_type}"
        );
    }
}

#[test]
fn unknown_type_is_unknown_command_and_keeps_the_id() {
    let bytes = br#"{"type":"not.a.command","id":"c-9","payload":{}}"#;
    let error = parse_client_frame(bytes).expect_err("unknown command");
    assert_eq!(error.code(), ErrorCode::UnknownCommand);
    match error {
        ClientFrameError::Rejected { id, .. } => assert_eq!(id.expect("id").as_ref(), "c-9"),
        ClientFrameError::Unreadable { message } => panic!("frame parsed as unreadable: {message}"),
    }
}

/// Studio's generator reads the version from these two examples. Both must name the version of
/// the code.
#[test]
fn the_health_and_hello_examples_name_the_current_version() {
    let read = |name: &str| -> Value {
        serde_json::from_str(&fs::read_to_string(examples_dir().join(name)).expect("example")).expect("json")
    };
    let version = serde_json::json!({ "major": CONTRACT_VERSION.major, "minor": CONTRACT_VERSION.minor });
    assert_eq!(read("health.json")["contract"], version, "health.json");
    assert_eq!(read("hello.json")["payload"]["contract"], version, "hello.json");
}

#[test]
fn media_control_reads_its_four_actions_and_rejects_others() {
    let frame = |action: &str| {
        format!(r#"{{"type":"media.control","id":"c-1","payload":{{"sourceId":"s-1","action":"{action}"}}}}"#)
    };
    for action in ["play", "pause", "stop", "restart"] {
        parse_client_frame(frame(action).as_bytes()).unwrap_or_else(|error| panic!("{action}: {error}"));
    }
    let error = parse_client_frame(frame("rewind").as_bytes()).expect_err("unknown action");
    assert_eq!(error.code(), ErrorCode::InvalidPayload);
}

#[test]
fn a_channel_level_without_live_reads_as_not_live() {
    let text = r#"{"type":"audio.levels","payload":{"channels":[{"channelId":"c","peakDb":-6.0,"rmsDb":-9.0}],
        "master":{"peakDb":-6.0,"rmsDb":-9.0},"overlay":{"peakDb":-60.0,"rmsDb":-60.0},"reductions":[]}}"#;
    let ServerFrame::AudioLevels { payload } = serde_json::from_str(text).expect("a 1.11 frame") else {
        panic!("not audio.levels");
    };
    assert!(!payload.channels[0].live);
}

/// The browser source of 1.14: one feature and two source error codes, each with an example.
#[test]
fn the_browser_source_has_its_feature_and_its_two_error_codes() {
    use bridge_contract::{FEATURE_BROWSER_SOURCE, source_error_code};
    assert_eq!(FEATURE_BROWSER_SOURCE, "browser_source");
    assert_eq!(source_error_code::PAGE_FAILED, "page_failed");
    assert_eq!(source_error_code::BROWSER_CRASHED, "browser_crashed");
    for (file, code) in [
        ("source-error-page-failed.json", source_error_code::PAGE_FAILED),
        ("source-error-browser-crashed.json", source_error_code::BROWSER_CRASHED),
    ] {
        let text = fs::read_to_string(examples_dir().join(file)).expect("example");
        let frame: ServerFrame = serde_json::from_str(&text).expect("a source.error frame");
        let ServerFrame::SourceError { payload } = frame else {
            panic!("{file} is not source.error");
        };
        assert_eq!(payload.code, code, "{file}");
    }
}
