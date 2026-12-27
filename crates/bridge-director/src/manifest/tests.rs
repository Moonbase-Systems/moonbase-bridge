use serde_json::json;

use super::*;

const LINUX: &str = "linux-x86_64";

/// A change of the example manifest, and how the message about it starts.
type Case<'a> = (&'a dyn Fn(&mut Value), &'a str);

fn example() -> Value {
    let text = include_str!("../../../bridge-contract/tests/plugin-examples/manifest.json");
    serde_json::from_str(text).expect("json")
}

fn parse(value: &Value) -> Checked<PluginManifest> {
    parse_manifest(value.to_string().as_bytes())
}

/// The message of the manifest after `change`.
fn fault(change: impl FnOnce(&mut Value)) -> String {
    let mut value = example();
    change(&mut value);
    let error = parse(&value).expect_err("invalid");
    assert_eq!(error.code, "manifest_invalid", "{}", error.message);
    error.message
}

/// A folder with `manifest` and the given files.
fn folder(manifest: &Value, files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("dir");
    fs::write(dir.path().join(MANIFEST_FILE), manifest.to_string()).expect("manifest");
    for file in files {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, "").expect("file");
    }
    dir
}

fn with_program(program: &str) -> Value {
    let mut value = example();
    value["run"][LINUX]["program"] = json!(program);
    value
}

#[test]
fn the_example_of_the_standard_is_valid() {
    let manifest = parse(&example()).expect("valid");
    assert_eq!(manifest.id, "moonbase.podcast");
    assert_eq!(manifest.inputs.frames, PluginFrames::Width { width: 320 });
    assert!(manifest.inputs.levels);
    assert_eq!(manifest.inputs.audio.sample_rate(), Some(16_000));
    assert_eq!(manifest.tools[0].fields.len(), 2);
}

#[test]
fn audio_is_off_without_the_key_or_with_false_and_takes_two_rates() {
    for (audio, rate) in [
        (None, None),
        (Some(json!(false)), None),
        (Some(json!({ "sampleRate": 16000 })), Some(16_000)),
        (Some(json!({ "sampleRate": 48000, "future": 1 })), Some(48_000)),
    ] {
        let mut value = example();
        let inputs = value["inputs"].as_object_mut().expect("inputs");
        inputs.remove("audio");
        if let Some(audio) = audio {
            inputs.insert("audio".to_owned(), audio);
        }
        assert_eq!(parse(&value).expect("valid").inputs.audio.sample_rate(), rate);
    }
}

#[test]
fn a_byte_order_mark_and_unknown_keys_are_accepted() {
    let mut value = example();
    value["future"] = json!({ "x": 1 });
    value["fields"][0]["future"] = json!(1);
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(value.to_string().as_bytes());
    parse_manifest(&bytes).expect("valid");
}

#[test]
fn another_api_is_reported_as_unsupported() {
    let mut value = example();
    value["api"] = json!(2);
    value["id"] = json!("NOT VALID");
    assert_eq!(parse(&value).expect_err("api").code, "api_unsupported");
    assert!(fault(|value| value["api"] = json!("1")).starts_with("api:"));
}

#[test]
fn ids_follow_their_patterns() {
    for id in ["a", "moonbase.podcast", "a-b_c.1", "9"] {
        assert!(is_plugin_id(id), "{id}");
    }
    let long = "a".repeat(65);
    for id in ["", "A", "a..b", ".a", "a.", "a b", "../x", "ą", long.as_str()] {
        assert!(!is_plugin_id(id), "{id}");
    }
    for id in ["a", "minShotMs", "a_1"] {
        assert!(is_field_id(id), "{id}");
    }
    for id in ["", "1a", "_a", "a.b", "a-b"] {
        assert!(!is_field_id(id), "{id}");
    }
}

#[test]
fn faults_name_their_path() {
    let cases: [Case; 19] = [
        (
            &|v| v["tools"][0]["fields"][1]["min"] = json!("0"),
            "tools[0].fields[1].min: expected a number",
        ),
        (&|v| v["name"] = json!(""), "name: empty"),
        (
            &|v| v["name"] = json!({ "en": "x".repeat(81) }),
            "name.en: at most 80 characters",
        ),
        (
            &|v| v["description"] = json!("x".repeat(401)),
            "description: at most 400 characters",
        ),
        (&|v| v["version"] = json!(1), "version: expected a string"),
        (
            &|v| v["fields"][0]["default"] = json!(3050),
            "fields[0].default: not on the grid",
        ),
        (
            &|v| v["fields"][0]["default"] = json!(100),
            "fields[0].default: outside min..max",
        ),
        (
            &|v| v["fields"][0]["step"] = json!(0),
            "fields[0].step: must be above 0",
        ),
        (
            &|v| v["fields"][0]["type"] = json!("color"),
            "fields[0].type: unknown type `color`",
        ),
        (
            &|v| v["fields"][0]["unit"] = json!("123456789"),
            "fields[0].unit: at most 8",
        ),
        (
            &|v| v["tools"][0]["fields"][1]["id"] = json!("enabled"),
            "tools[0].fields[1].id: `enabled` is used twice",
        ),
        (
            &|v| v["inputs"]["frames"] = json!(true),
            "inputs.frames: expected false",
        ),
        (
            &|v| v["inputs"]["frames"] = json!({ "width": 63 }),
            "inputs.frames.width:",
        ),
        (&|v| v["inputs"]["audio"] = json!(true), "inputs.audio: expected false"),
        (
            &|v| v["inputs"]["audio"] = json!({}),
            "inputs.audio.sampleRate: missing",
        ),
        (
            &|v| v["inputs"]["audio"] = json!({ "sampleRate": 44100 }),
            "inputs.audio.sampleRate: expected 16000 or 48000",
        ),
        (
            &|v| v["signals"]["face_visible"] = json!({}),
            "signals.face_visible.name: missing",
        ),
        (
            &|v| v["run"][LINUX]["args"] = json!(vec!["a"; 33]),
            "run.linux-x86_64.args: at most 32",
        ),
        (
            &|v| {
                v["fields"] = json!([{ "id": "s", "type": "select", "name": "S", "default": "c",
                    "options": [{ "value": "a", "name": "A" }, { "value": "b", "name": "B" }] }]);
            },
            "fields[0].default: not one of the options",
        ),
    ];
    for (change, expected) in cases {
        let message = fault(|value| change(value));
        assert!(message.starts_with(expected), "{message} / {expected}");
    }
}

#[test]
fn limits_of_lists_hold() {
    let field = |index: usize| json!({ "id": format!("f{index}"), "type": "toggle", "name": "F", "default": true });
    let many: Vec<Value> = (0..33).map(field).collect();
    assert!(fault(|v| v["fields"] = json!(many)).starts_with("fields: at most 32"));
    assert!(fault(|v| v["tools"][0]["fields"] = json!(many)).starts_with("tools[0].fields: at most 32"));
    let tools: Vec<Value> = (0..33)
        .map(|index| json!({ "id": format!("t{index}"), "name": "T", "fields": [] }))
        .collect();
    assert!(fault(|v| v["tools"] = json!(tools)).starts_with("tools: at most 32"));
    let one = json!([{ "id": "s", "type": "select", "name": "S", "default": "a",
        "options": [{ "value": "a", "name": "A" }] }]);
    assert!(fault(|v| v["fields"] = one).starts_with("fields[0].options: at least 2"));
}

#[test]
fn a_homepage_that_is_not_https_is_dropped() {
    let mut value = example();
    value["homepage"] = json!("javascript:alert(1)");
    assert_eq!(parse(&value).expect("valid").homepage, None);
}

#[test]
fn programs_outside_the_folder_are_refused() {
    for program in [
        "../evil",
        "bin/../../evil",
        "/bin/sh",
        "C:/Windows/cmd.exe",
        "c:evil",
        "\\\\server\\share\\x",
        "bin\\x",
        "a//b",
        "",
        "x:stream",
    ] {
        let dir = folder(&with_program(program), &[]);
        let error = load_folder(dir.path(), LINUX).expect_err(program);
        assert!(
            error.message.starts_with("run.linux-x86_64.program:"),
            "{program}: {}",
            error.message
        );
    }
}

#[test]
fn the_rules_of_paths_hold_for_every_platform() {
    let mut value = example();
    value["run"]["windows-x86_64"]["program"] = json!("..\\evil.exe");
    let dir = folder(&value, &["moonbase-director-podcast"]);
    let error = load_folder(dir.path(), LINUX).expect_err("windows entry");
    assert!(
        error.message.starts_with("run.windows-x86_64.program:"),
        "{}",
        error.message
    );
}

#[test]
fn a_folder_with_its_program_loads_and_a_missing_one_does_not() {
    let dir = folder(&with_program("bin/run"), &["bin/run"]);
    let loaded = load_folder(dir.path(), LINUX).expect("valid");
    let (program, args) = loaded.program.expect("program");
    assert_eq!(program, dir.path().join("bin/run"));
    assert!(args.is_empty());
    assert_eq!(load_folder(dir.path(), "linux-aarch64").expect("valid").program, None);

    let dir = folder(&with_program("bin/run"), &[]);
    let error = load_folder(dir.path(), LINUX).expect_err("missing");
    assert!(
        error.message.starts_with("run.linux-x86_64.program: bin/run"),
        "{}",
        error.message
    );
    let dir = folder(&with_program("bin"), &["bin/run"]);
    assert!(
        load_folder(dir.path(), LINUX)
            .expect_err("a folder")
            .message
            .ends_with("not a file")
    );
}

#[test]
fn a_missing_or_huge_manifest_is_invalid() {
    let dir = tempfile::tempdir().expect("dir");
    assert_eq!(
        load_folder(dir.path(), LINUX).expect_err("none").code,
        "manifest_invalid"
    );
    let huge = vec![b' '; usize::try_from(MAX_MANIFEST_BYTES).expect("fits") + 1];
    fs::write(dir.path().join(MANIFEST_FILE), huge).expect("write");
    assert!(
        load_folder(dir.path(), LINUX)
            .expect_err("huge")
            .message
            .contains("larger than")
    );
    fs::write(dir.path().join(MANIFEST_FILE), "{").expect("write");
    assert!(
        load_folder(dir.path(), LINUX)
            .expect_err("cut")
            .message
            .contains("not JSON")
    );
    fs::remove_file(dir.path().join(MANIFEST_FILE)).expect("remove");
    fs::create_dir(dir.path().join(MANIFEST_FILE)).expect("dir");
    assert!(
        load_folder(dir.path(), LINUX)
            .expect_err("a folder")
            .message
            .ends_with("not a file")
    );
}

#[cfg(unix)]
#[test]
fn links_out_of_the_folder_are_refused() {
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().expect("outside");
    fs::write(outside.path().join("tool"), "").expect("tool");
    fs::write(outside.path().join(MANIFEST_FILE), with_program("run").to_string()).expect("manifest");

    let dir = folder(&with_program("run"), &[]);
    symlink(outside.path().join("tool"), dir.path().join("run")).expect("link");
    let error = load_folder(dir.path(), LINUX).expect_err("program");
    assert!(
        error.message.ends_with("a link out of the plugin folder"),
        "{}",
        error.message
    );

    let dir = folder(&with_program("sub/tool"), &[]);
    symlink(outside.path(), dir.path().join("sub")).expect("link");
    assert!(load_folder(dir.path(), LINUX).is_err());

    let dir = tempfile::tempdir().expect("dir");
    symlink(outside.path().join(MANIFEST_FILE), dir.path().join(MANIFEST_FILE)).expect("link");
    assert!(
        load_folder(dir.path(), LINUX)
            .expect_err("manifest")
            .message
            .ends_with("a link out of the plugin folder")
    );

    // A link that stays inside is fine.
    let dir = folder(&with_program("run"), &["real"]);
    symlink(dir.path().join("real"), dir.path().join("run")).expect("link");
    load_folder(dir.path(), LINUX).expect("inside");
}
