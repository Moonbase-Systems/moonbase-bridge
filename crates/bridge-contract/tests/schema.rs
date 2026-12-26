//! The committed JSON Schema must match `schema_for!` of the contract types.

use std::fs;
use std::path::PathBuf;

use bridge_contract::{
    AssetList, CLIENT_COMMANDS, CONTRACT_VERSION, ClientFrame, HealthResponse, HostMessage, PluginManifest,
    PluginMessage, ServerFrame,
};
use schemars::{JsonSchema, schema_for};
use serde_json::{Value, json};

fn schema_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema")
}

fn generated(schema: schemars::Schema, name: &str, description: &str) -> Value {
    let mut value = serde_json::to_value(schema).expect("schema json");
    let object = value.as_object_mut().expect("schema object");
    object.insert(
        "$id".to_owned(),
        json!(format!("bridge-contract://{name}/{CONTRACT_VERSION}")),
    );
    object.insert("description".to_owned(), json!(description));
    value
}

fn check(file_name: &str, schema: &Value) {
    let path = schema_dir().join(file_name);
    if std::env::var_os("UPDATE_SCHEMA").is_some() {
        fs::create_dir_all(schema_dir()).expect("schema directory");
        let pretty = serde_json::to_string_pretty(schema).expect("pretty schema");
        fs::write(&path, format!("{pretty}\n")).unwrap_or_else(|error| {
            panic!("write {}: {error}", path.display());
        });
        return;
    }

    let text = fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!("missing {} — run `just schema`", path.display());
    });
    let committed: Value = serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!("parse {}: {error}", path.display());
    });
    pretty_assertions::assert_eq!(committed, *schema, "{file_name} is stale — run `just schema`");
}

/// `type` constants of every variant in a frame schema, in declaration order.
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

/// `parse_client_frame` answers `unknown_command` for anything outside `CLIENT_COMMANDS`,
/// so a `ClientFrame` variant missing from the list would reject a valid command.
#[test]
fn client_commands_match_client_frame() {
    let schema = serde_json::to_value(schema_for!(ClientFrame)).expect("schema json");
    pretty_assertions::assert_eq!(frame_types(&schema), CLIENT_COMMANDS.to_vec());
}

#[test]
fn client_frame_schema() {
    check(
        "client-frame.json",
        &generated(
            schema_for!(ClientFrame),
            "client-frame",
            &format!("Commands Studio sends to Bridge. Contract {CONTRACT_VERSION}."),
        ),
    );
}

#[test]
fn server_frame_schema() {
    check(
        "server-frame.json",
        &generated(
            schema_for!(ServerFrame),
            "server-frame",
            &format!("Frames Bridge sends to Studio. Contract {CONTRACT_VERSION}."),
        ),
    );
}

#[test]
fn health_schema() {
    check(
        "health.json",
        &generated(
            schema_for!(HealthResponse),
            "health",
            &format!("Body of GET /health. Contract {CONTRACT_VERSION}."),
        ),
    );
}

#[test]
fn asset_list_schema() {
    check(
        "asset-list.json",
        &generated(
            schema_for!(AssetList),
            "asset-list",
            &format!("Body of POST /assets/missing, request and response. Contract {CONTRACT_VERSION}."),
        ),
    );
}

/// One line on the pipe of a director plugin, in either direction. Only for the schema.
#[derive(JsonSchema)]
#[serde(untagged)]
#[expect(dead_code, reason = "only its schema is used")]
enum PluginLine {
    /// Bridge to the plugin.
    FromBridge(HostMessage),
    /// The plugin to Bridge.
    FromPlugin(PluginMessage),
}

#[test]
fn director_manifest_schema() {
    check(
        "director-manifest.json",
        &generated(
            schema_for!(PluginManifest),
            "director-manifest",
            &format!("manifest.json of a director plugin, API 1. Contract {CONTRACT_VERSION}."),
        ),
    );
}

#[test]
fn director_plugin_messages_schema() {
    check(
        "director-plugin-messages.json",
        &generated(
            schema_for!(PluginLine),
            "director-plugin-messages",
            &format!("Lines between Bridge and a director plugin, API 1. Contract {CONTRACT_VERSION}."),
        ),
    );
}
