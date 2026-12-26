//! `bridge-project` on documents Studio writes.
//!
//! `tests/fixtures/studio/` comes from `pnpm bridge:fixtures` in moonbase-studio-web
//! (`just project-fixtures`). The other cases start from those files and change one thing, so
//! they follow the format when Studio regenerates the fixtures.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use bridge_contract::{DeviceId, ErrorCode, ErrorPayload, ProjectBlob, SourceId};
use bridge_project::{
    AUTO_ENCODER, AssetId, AudioEffectKind, BackdropBlur, CameraShot, CaptureTarget, ChromaKeyMode,
    DEFAULT_AUDIO_BITRATE_KBPS, DirectorSettings, Duotone, EffectKind, ElementKind, Feather, FitMode, Glow, IdKind,
    LumaKey, Lut, MediaKind, MissingRef, Monitoring, OverlayBus, ParseError, PersonId, Pixelate, SceneBackground,
    SourceKind, StreamService, StreamVideoSettings, TargetMode, TransitionKind, Vignette, parse,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/studio")
}

fn studio_names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(fixtures_dir())
        .expect("fixtures directory")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .expect("utf-8 name")
                .to_owned()
        })
        .collect();
    names.sort();
    names
}

fn load(name: &str) -> Value {
    let path = fixtures_dir().join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {name}: {error}"))
}

fn blob(value: Value) -> ProjectBlob {
    match value {
        Value::Object(map) => ProjectBlob(map),
        other => panic!("not an object: {other}"),
    }
}

fn rejected(value: Value) -> ParseError {
    parse(&blob(value)).expect_err("document should be rejected")
}

fn structure_path(error: &ParseError) -> &str {
    match error {
        ParseError::Structure { path, .. } => path,
        other => panic!("expected a structure error, got {other:?}"),
    }
}

#[test]
fn every_studio_fixture_parses_without_issues() {
    let names = studio_names();
    assert!(names.len() >= 10, "run `just project-fixtures`: {names:?}");
    for name in names {
        let parsed = parse(&blob(load(&name))).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(parsed.issues, Vec::new(), "{name}");
    }
}

#[test]
fn elements_keep_their_order_and_type() {
    let parsed = parse(&blob(load("elements-all.json"))).expect("parse");
    let kinds: Vec<&str> = parsed.project.scenes[0]
        .elements
        .iter()
        .map(|element| match &element.kind {
            ElementKind::Camera(_) => "camera",
            ElementKind::Screen(_) => "screen",
            ElementKind::Image(_) => "image",
            ElementKind::Video(_) => "video",
            ElementKind::Text(_) => "text",
            ElementKind::Shape(_) => "shape",
            ElementKind::Browser(_) => "browser",
            ElementKind::AudioVisual(_) => "audioVisual",
            ElementKind::Animation(_) => "animation",
            ElementKind::Overlay(_) => "overlay",
            ElementKind::Unknown { .. } => "unknown",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "camera",
            "screen",
            "image",
            "video",
            "text",
            "shape",
            "browser",
            "audioVisual",
            "animation",
            "overlay"
        ]
    );

    let camera = &parsed.project.scenes[0].elements[0];
    let source = parsed
        .project
        .source(camera.source_id().expect("camera source"))
        .expect("source");
    let SourceKind::Camera(camera_source) = &source.kind else {
        panic!("camera element draws {:?}", source.kind);
    };
    assert_eq!(
        camera_source.device_id.as_ref().map(AsRef::as_ref),
        Some("camera-device-1")
    );
}

#[test]
fn reads_the_output_frame_rate_as_a_fraction() {
    let parsed = parse(&blob(load("fractional-fps.json"))).expect("parse");
    let profile = &parsed.project.settings.output_profile;
    assert!((profile.frame_rate - 29.97).abs() < f64::EPSILON);
    assert!((profile.width - 1920.0).abs() < f64::EPSILON);
}

#[test]
fn reads_every_effect_transition_and_background() {
    let effects = parse(&blob(load("effects.json"))).expect("effects");
    let list = &effects.project.scenes[0].elements[0].effects;
    assert_eq!(list.len(), 7);
    assert!(
        list.iter()
            .all(|effect| !matches!(effect.kind, EffectKind::Unknown { .. }))
    );
    assert!(!list[6].enabled);

    let transitions = parse(&blob(load("transitions.json"))).expect("transitions");
    assert!(matches!(transitions.project.transitions[0].kind, TransitionKind::Cut));
    assert!(
        transitions
            .project
            .transitions
            .iter()
            .all(|transition| !matches!(transition.kind, TransitionKind::Unknown { .. }))
    );
    let default = transitions.project.scenes[0]
        .settings
        .default_transition_id
        .as_ref()
        .expect("default transition");
    assert!(transitions.project.transition(default).is_some());

    let backgrounds = parse(&blob(load("backgrounds.json"))).expect("backgrounds");
    let kinds: Vec<&SceneBackground> = backgrounds
        .project
        .scenes
        .iter()
        .map(|scene| &scene.background)
        .collect();
    assert!(matches!(kinds[0], SceneBackground::None));
    assert!(matches!(kinds[1], SceneBackground::Color(_)));
    assert!(matches!(kinds[2], SceneBackground::Image(_)));

    let mixer = parse(&blob(load("audio-mixer.json"))).expect("audio mixer");
    let channel = &mixer.project.audio_mixer.channels[0];
    assert_eq!(channel.effects.len(), 5);
    assert!(
        channel
            .effects
            .iter()
            .all(|effect| !matches!(effect.kind, AudioEffectKind::Unknown { .. }))
    );
    assert_eq!(mixer.project.audio_mixer.master.effects.len(), 1);
}

#[test]
fn the_video_sound_fixture_has_video_clips_and_a_channel_that_lists_one() {
    let parsed = parse(&blob(load("video-sound.json"))).expect("video sound");
    let project = &parsed.project;
    assert_eq!(parsed.issues, Vec::new());
    let kinds: Vec<(String, bool)> = project
        .sources
        .iter()
        .map(|source| match &source.kind {
            SourceKind::Animation(animation) => (source.name.clone(), animation.media_kind == MediaKind::Video),
            other => panic!("not an animation: {other:?}"),
        })
        .collect();
    assert_eq!(kinds, [("Clip".to_owned(), true), ("Silent clip".to_owned(), true)]);
    // One channel, for the first clip only: the second has no sound to mix.
    let [channel] = project.audio_mixer.channels.as_slice() else {
        panic!("one channel");
    };
    assert_eq!(channel.source_ids, [project.sources[0].id.clone()]);
    assert!(!channel.global, "a visible layer turns it on");
    assert!((channel.trim_db - 2.0).abs() < 1e-9 && (channel.fader_db + 6.0).abs() < 1e-9);
    assert_eq!(project.scenes.len(), 2);
}

/// Fields Bridge keeps as raw JSON, and maps keyed by id. Whatever is inside them stays, new fields included.
const RAW: [&str; 5] = ["content", "typography", "animations", "analyses", "values"];

/// Adds a field Bridge does not know to every object in `value`.
fn add_future_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if !RAW.contains(&key.as_str()) {
                    add_future_fields(child);
                }
            }
            map.insert("zzFuture".to_owned(), json!({ "x": 1 }));
        }
        Value::Array(items) => items.iter_mut().for_each(add_future_fields),
        _ => {}
    }
}

#[test]
fn unknown_fields_change_nothing() {
    for name in studio_names() {
        let plain = parse(&blob(load(&name))).expect("plain");
        let mut future = load(&name);
        add_future_fields(&mut future);
        let parsed = parse(&blob(future)).unwrap_or_else(|error| panic!("{name} with new fields: {error}"));
        assert_eq!(parsed, plain, "{name}");
    }
}

#[test]
fn unknown_types_are_kept_in_place() {
    let mut doc = load("elements-all.json");
    doc["project"]["scenes"][0]["elements"][1]["type"] = json!("hologram");
    doc["project"]["sources"][0]["type"] = json!("satellite");
    doc["project"]["scenes"][0]["background"] = json!({ "kind": "video", "assetId": "a" });
    doc["project"]["scenes"][0]["elements"][0]["settings"]["fitMode"] = json!("stretch-smart");
    let parsed = parse(&blob(doc)).expect("unknown types are accepted");
    let elements = &parsed.project.scenes[0].elements;
    assert_eq!(elements.len(), 10);
    assert_eq!(
        elements[1].kind,
        ElementKind::Unknown {
            kind: "hologram".to_owned()
        }
    );
    assert!(matches!(elements[2].kind, ElementKind::Image(_)));
    let ElementKind::Camera(camera) = &elements[0].kind else {
        panic!("element 0 is {:?}", elements[0].kind);
    };
    assert_eq!(camera.settings.fit.fit_mode, FitMode::Unknown);
    assert!(matches!(parsed.project.sources[0].kind, SourceKind::Unknown { .. }));
    assert!(matches!(
        parsed.project.scenes[0].background,
        SceneBackground::Unknown { .. }
    ));

    let mut effects = load("effects.json");
    effects["project"]["scenes"][0]["elements"][0]["effects"][0]["type"] = json!("glitch");
    let parsed = parse(&blob(effects)).expect("unknown effect");
    assert!(matches!(
        parsed.project.scenes[0].elements[0].effects[0].kind,
        EffectKind::Unknown { .. }
    ));

    let mut transitions = load("transitions.json");
    transitions["project"]["transitions"][1]["type"] = json!("wipe");
    let parsed = parse(&blob(transitions)).expect("unknown transition");
    assert!(matches!(
        parsed.project.transitions[1].kind,
        TransitionKind::Unknown { .. }
    ));
}

#[test]
fn reads_the_effects_of_wave_a_and_fills_their_defaults() {
    let mut document = load("effects.json");
    let effect = |kind: &str, parameters: serde_json::Value| {
        json!({
            "id": "00000000-0000-4000-9000-000000000001",
            "name": kind, "enabled": true, "type": kind, "parameters": parameters
        })
    };
    let key = json!({ "keyColor": "#00ff00", "similarity": 0.4, "smoothness": 0.1, "spill": 0.1 });
    let mut color_key = key.clone();
    color_key["mode"] = json!("color");
    document["project"]["scenes"][0]["elements"][0]["effects"] = json!([
        effect("chroma-key", key),
        effect("chroma-key", color_key),
        effect("luma-key", json!({})),
        effect("pixelate", json!({})),
        effect("vignette", json!({ "size": 1 })),
        effect("feather", json!({})),
        effect("glow", json!({})),
    ]);
    let parsed = parse(&blob(document)).expect("parse");
    let kinds: Vec<_> = parsed.project.scenes[0].elements[0]
        .effects
        .iter()
        .map(|effect| effect.kind.clone())
        .collect();
    assert!(matches!(&kinds[0], EffectKind::ChromaKey(key) if key.mode == ChromaKeyMode::Chroma));
    assert!(matches!(&kinds[1], EffectKind::ChromaKey(key) if key.mode == ChromaKeyMode::Color));
    assert_eq!(kinds[2], EffectKind::LumaKey(LumaKey::default()));
    assert_eq!(kinds[3], EffectKind::Pixelate(Pixelate { size: 12.0 }));
    assert_eq!(
        kinds[4],
        EffectKind::Vignette(Vignette {
            strength: 0.5,
            size: 1.0,
            softness: 0.5
        })
    );
    assert_eq!(kinds[5], EffectKind::Feather(Feather { amount: 24.0 }));
    assert_eq!(kinds[6], EffectKind::Glow(Glow::default()));
}

#[test]
fn reads_the_effects_of_wave_b_and_fills_their_defaults() {
    let mut document = load("effects.json");
    let effect = |kind: &str, parameters: serde_json::Value| {
        json!({
            "id": "00000000-0000-4000-9000-000000000001",
            "name": kind, "enabled": true, "type": kind, "parameters": parameters
        })
    };
    let asset = "00000000-0000-4000-8000-000000000003";
    document["project"]["scenes"][0]["elements"][0]["effects"] = json!([
        effect("lut", json!({})),
        effect("lut", json!({ "assetId": asset, "intensity": 0.5 })),
        effect("duotone", json!({})),
        effect(
            "duotone",
            json!({ "shadowColor": "#000000", "highlightColor": "#ffffff", "amount": 0.25 })
        ),
        effect("backdrop-blur", json!({})),
        effect("backdrop-blur", json!({ "radius": 8 })),
    ]);
    let parsed = parse(&blob(document)).expect("parse");
    let kinds: Vec<_> = parsed.project.scenes[0].elements[0]
        .effects
        .iter()
        .map(|effect| effect.kind.clone())
        .collect();
    assert_eq!(kinds[0], EffectKind::Lut(Lut::default()));
    assert_eq!(
        kinds[1],
        EffectKind::Lut(Lut {
            asset_id: Some(AssetId::from(asset)),
            intensity: 0.5
        })
    );
    assert_eq!(kinds[2], EffectKind::Duotone(Duotone::default()));
    assert_eq!(
        kinds[3],
        EffectKind::Duotone(Duotone {
            shadow_color: "#000000".to_owned(),
            highlight_color: "#ffffff".to_owned(),
            amount: 0.25
        })
    );
    assert_eq!(kinds[4], EffectKind::BackdropBlur(BackdropBlur { radius: 24.0 }));
    assert_eq!(kinds[5], EffectKind::BackdropBlur(BackdropBlur { radius: 8.0 }));
}

#[test]
fn a_bad_known_element_rejects_the_document_with_its_path() {
    let mut doc = load("elements-all.json");
    doc["project"]["scenes"][0]["elements"][2]
        .as_object_mut()
        .expect("element")
        .remove("transform");
    let error = rejected(doc);
    assert_eq!(structure_path(&error), "project.scenes[0].elements[2]");
    assert!(error.to_string().contains("transform"), "{error}");

    let mut doc = load("effects.json");
    doc["project"]["scenes"][0]["elements"][0]["effects"][2]["parameters"]["radius"] = json!("wide");
    let error = rejected(doc);
    assert_eq!(
        structure_path(&error),
        "project.scenes[0].elements[0].effects[2].parameters.radius"
    );

    let mut doc = load("elements-all.json");
    doc["project"]["scenes"][0]["elements"][4]["settings"]["fontSize"] = json!("big");
    let error = rejected(doc);
    assert_eq!(
        structure_path(&error),
        "project.scenes[0].elements[4].settings.fontSize"
    );

    let mut doc = load("sources-all.json");
    doc["project"]["sources"][0]["settings"]["frameRate"] = json!(true);
    let error = rejected(doc);
    assert_eq!(structure_path(&error), "project.sources[0].settings.frameRate");
}

#[test]
fn duplicate_ids_are_rejected_and_a_project_without_scenes_is_not() {
    let mut doc = load("backgrounds.json");
    let first = doc["project"]["scenes"][0]["id"].clone();
    doc["project"]["scenes"][1]["id"] = first.clone();
    assert_eq!(
        rejected(doc),
        ParseError::DuplicateId {
            kind: IdKind::Scene,
            id: first.as_str().expect("id").to_owned()
        }
    );

    let mut doc = load("groups.json");
    let first = doc["project"]["scenes"][0]["elements"][0]["id"].clone();
    doc["project"]["scenes"][0]["elements"][2]["id"] = first;
    assert!(matches!(
        rejected(doc),
        ParseError::DuplicateId {
            kind: IdKind::Element,
            ..
        }
    ));

    let mut doc = load("empty.json");
    doc["project"]["scenes"] = json!([]);
    let parsed = parse(&blob(doc)).expect("Studio creates projects without scenes");
    assert!(parsed.project.first_scene().is_none());
}

#[test]
fn only_supported_format_versions_are_read() {
    for version in [json!(7), json!(3), json!("5"), json!(4.5)] {
        let mut doc = load("empty.json");
        doc["formatVersion"] = version.clone();
        assert_eq!(rejected(doc), ParseError::UnsupportedFormat { found: version });
    }

    let mut doc = load("empty.json");
    doc.as_object_mut().expect("object").remove("formatVersion");
    let payload = ErrorPayload::from(rejected(doc));
    assert_eq!(payload.code, ErrorCode::InvalidProject);
    let details = payload.details.expect("details");
    assert_eq!(details["formatVersion"], Value::Null);
    assert_eq!(details["supported"], json!([4, 5, 6]));
}

#[test]
fn a_dangling_reference_is_an_issue_not_an_error() {
    let mut doc = load("elements-all.json");
    doc["project"]["scenes"][0]["elements"][0]["sourceId"] = json!("gone");
    let parsed = parse(&blob(doc)).expect("accepted");
    assert_eq!(parsed.issues.len(), 1);
    assert_eq!(parsed.issues[0].missing, MissingRef::Source(SourceId::from("gone")));
    assert!(parsed.issues[0].to_string().contains("gone"));
}

#[test]
fn structure_errors_carry_the_path_for_studio() {
    let mut doc = load("empty.json");
    doc["project"]["settings"]["outputProfile"]["width"] = json!("wide");
    let payload = ErrorPayload::from(rejected(doc));
    assert_eq!(payload.code, ErrorCode::InvalidProject);
    assert_eq!(
        payload.details.expect("details")["path"],
        "project.settings.outputProfile.width"
    );
}

#[test]
fn a_large_project_parses() {
    let mut doc = load("elements-all.json");
    let scene = doc["project"]["scenes"][0].clone();
    let elements = scene["elements"].as_array().expect("elements").clone();
    let mut scenes = Vec::new();
    for s in 0..50 {
        let mut copy = scene.clone();
        copy["id"] = json!(format!("scene-{s}"));
        let mut list = Vec::new();
        for e in 0..50 {
            let mut element = elements[e % elements.len()].clone();
            element["id"] = json!(format!("element-{s}-{e}"));
            list.push(element);
        }
        copy["elements"] = Value::Array(list);
        scenes.push(copy);
    }
    doc["project"]["scenes"] = Value::Array(scenes);

    let start = Instant::now();
    let parsed = parse(&blob(doc)).expect("large project");
    let elapsed = start.elapsed();
    assert_eq!(parsed.project.scenes.len(), 50);
    // No threshold: the number is for comparing runs (`cargo nextest run --no-capture`).
    println!("50 scenes x 50 elements parsed in {elapsed:?}");
}

#[test]
fn capture_frame_rate_defaults_to_30_and_reads_15_and_60() {
    let parsed = parse(&blob(load("empty.json"))).expect("parse");
    assert!((parsed.project.settings.capture.frame_rate - 30.0).abs() < f64::EPSILON);

    let mut at_60 = load("empty.json");
    at_60["project"]["settings"]["capture"] = json!({ "frameRate": 60 });
    let parsed = parse(&blob(at_60)).expect("parse");
    assert!((parsed.project.settings.capture.frame_rate - 60.0).abs() < f64::EPSILON);

    let mut at_15 = load("empty.json");
    at_15["project"]["settings"]["capture"] = json!({ "frameRate": 15 });
    let parsed = parse(&blob(at_15)).expect("parse");
    assert!((parsed.project.settings.capture.frame_rate - 15.0).abs() < f64::EPSILON);

    let mut rejected = load("empty.json");
    rejected["project"]["settings"]["capture"] = json!({ "frameRate": 24 });
    assert!(parse(&blob(rejected)).is_err());
}

#[test]
fn output_settings_default_when_studio_omits_them() {
    let parsed = parse(&blob(load("empty.json"))).expect("parse");
    let output = &parsed.project.settings.output;
    assert_eq!(output.destination, None);
    assert_eq!(output.video, StreamVideoSettings::default());
    assert_eq!(output.video.encoder, AUTO_ENCODER);
    assert!((output.audio.bitrate_kbps - DEFAULT_AUDIO_BITRATE_KBPS).abs() < f64::EPSILON);
}

#[test]
fn reads_the_rtmp_destination_and_encoding() {
    let mut doc = load("empty.json");
    doc["project"]["settings"]["output"] = json!({
        "destination": { "service": "youtube", "url": "rtmp://a.rtmp.youtube.com/live2", "streamKey": "abcd-1234" },
        "video": { "bitrateKbps": 6000, "encoder": "h264_nvenc", "keyframeIntervalSec": 2 },
        "audio": { "bitrateKbps": 128 }
    });
    let output = parse(&blob(doc)).expect("parse").project.settings.output;
    let destination = output.destination.expect("destination");
    assert_eq!(destination.service, StreamService::Youtube);
    assert_eq!(destination.url, "rtmp://a.rtmp.youtube.com/live2");
    assert_eq!(destination.stream_key, "abcd-1234");
    assert!((output.video.bitrate_kbps - 6000.0).abs() < f64::EPSILON);
    assert_eq!(output.video.encoder, "h264_nvenc");
    assert!((output.audio.bitrate_kbps - 128.0).abs() < f64::EPSILON);
}

#[test]
fn an_unknown_stream_service_is_kept() {
    let mut doc = load("empty.json");
    doc["project"]["settings"]["output"]["destination"] =
        json!({ "service": "kick", "url": "rtmps://ingest.example/app", "streamKey": "" });
    let output = parse(&blob(doc)).expect("parse").project.settings.output;
    assert_eq!(output.destination.expect("destination").service, StreamService::Unknown);
}

#[test]
fn a_bad_bitrate_rejects_the_document() {
    let mut doc = load("empty.json");
    doc["project"]["settings"]["output"]["video"] = json!({ "bitrateKbps": "fast" });
    let payload = ErrorPayload::from(rejected(doc));
    assert_eq!(
        payload.details.expect("details")["path"],
        "project.settings.output.video.bitrateKbps"
    );
}

#[test]
fn reads_the_stream_settings_studio_writes() {
    let output = parse(&blob(load("output-rtmp.json")))
        .expect("parse")
        .project
        .settings
        .output;
    let destination = output.destination.expect("destination");
    assert_eq!(destination.service, StreamService::Youtube);
    assert_eq!(destination.url, "rtmp://a.rtmp.youtube.com/live2");
    assert_eq!(destination.stream_key, "fixture-key-1234");
    assert_eq!(output.video.encoder, "h264_nvenc");
    assert!((output.video.bitrate_kbps - 6000.0).abs() < f64::EPSILON);
    assert!((output.audio.bitrate_kbps - 128.0).abs() < f64::EPSILON);
}

#[test]
fn a_window_source_keeps_its_title() {
    let project = parse(&blob(load("sources-all.json"))).expect("sources-all").project;
    let window = project
        .sources
        .iter()
        .find(|source| source.name == "Window")
        .expect("window source");
    let SourceKind::Screen(screen) = &window.kind else {
        panic!("not a screen source: {:?}", window.kind);
    };
    let settings = screen.settings.as_ref().expect("settings");
    assert_eq!(settings.capture_target, Some(CaptureTarget::Window));
    assert_eq!(
        settings.window_title.as_deref(),
        Some("Moonbase Studio - Google Chrome")
    );
    assert_eq!(
        screen.display_id.as_deref(),
        Some("window:chrome.exe:Chrome_WidgetWin_1:0x1A2B3C")
    );
}

#[test]
fn reads_the_overlay_bus_and_the_monitor_device() {
    let project = parse(&blob(load("audio-mixer.json"))).expect("audio-mixer").project;
    let bus = &project.audio_mixer.overlay;
    assert!((bus.fader_db - -3.0).abs() < f64::EPSILON);
    assert!(bus.solo);
    assert!(!bus.muted);
    assert_eq!(bus.monitoring, Monitoring::MonitorAndOutput);
    assert_eq!(bus.effects.len(), 1);
    assert!(matches!(bus.effects[0].kind, AudioEffectKind::Compressor(_)));

    let sound = &bus.sounds[0];
    assert_eq!(sound.name, "Sting");
    assert!((sound.volume_db - -6.0).abs() < f64::EPSILON);
    assert!(sound.looping);
    assert!(!sound.muted);
    assert!((sound.start_time_sec - 0.5).abs() < f64::EPSILON);
    assert_eq!(sound.end_time_sec, Some(2.0));
    assert!((sound.playback_rate - 1.25).abs() < f64::EPSILON);
    assert!(project.asset(&sound.asset_id).is_some());

    assert_eq!(
        project.settings.audio.monitor_device_id,
        Some(DeviceId::from("speakers-1"))
    );
}

#[test]
fn a_document_without_the_overlay_bus_reads_the_studio_default() {
    let mut doc = load("empty.json");
    doc["project"]["audioMixer"]
        .as_object_mut()
        .expect("audioMixer")
        .remove("overlay");
    let project = parse(&blob(doc)).expect("accepted").project;
    assert_eq!(project.audio_mixer.overlay, OverlayBus::default());
    assert_eq!(project.settings.audio.monitor_device_id, None);
}

#[test]
fn an_overlay_sound_takes_the_studio_defaults() {
    let mut doc = load("audio-mixer.json");
    let asset = doc["project"]["assets"][0]["id"].clone();
    doc["project"]["audioMixer"]["overlay"]["sounds"] = json!([{ "id": "s-1", "name": "Bare", "assetId": asset }]);
    let project = parse(&blob(doc)).expect("accepted").project;
    let sound = &project.audio_mixer.overlay.sounds[0];
    assert!(!sound.looping);
    assert!(!sound.muted);
    assert!((sound.playback_rate - 1.0).abs() < f64::EPSILON);
    assert!(sound.volume_db.abs() < f64::EPSILON);
    assert!(sound.start_time_sec.abs() < f64::EPSILON);
    assert_eq!(sound.end_time_sec, None);
}

#[test]
fn an_unknown_overlay_monitoring_is_kept() {
    let mut doc = load("audio-mixer.json");
    doc["project"]["audioMixer"]["overlay"]["monitoring"] = json!("sidechain");
    let project = parse(&blob(doc)).expect("accepted").project;
    assert_eq!(project.audio_mixer.overlay.monitoring, Monitoring::Unknown);
}

#[test]
fn an_overlay_sound_with_a_missing_asset_is_an_issue() {
    let mut doc = load("audio-mixer.json");
    doc["project"]["audioMixer"]["overlay"]["sounds"][0]["assetId"] = json!("gone");
    let parsed = parse(&blob(doc)).expect("accepted");
    assert_eq!(parsed.issues.len(), 1);
    assert_eq!(
        parsed.issues[0].missing,
        MissingRef::Asset(bridge_project::AssetId::from("gone"))
    );
    assert!(parsed.issues[0].location.starts_with("overlay sound"));
}

/// Studio no longer writes the alert fields (and the browser `zoom`, whose default Bridge keeps). A document that still has them parses to the same
/// project as one without them: Bridge reads none of them.
#[test]
fn an_old_document_with_the_removed_overlay_fields_parses_equal_to_a_new_one() {
    let new = load("audio-mixer.json");
    let mut old = new.clone();
    let overlay = &mut old["project"]["audioMixer"]["overlay"];
    overlay["triggers"] = json!([{ "id": "t-1", "event": "shown", "soundId": "s-1" }]);
    overlay["maxInstances"] = json!(16);
    overlay["sceneChangePolicy"] = json!("stop-scene-sounds");
    for sound in overlay["sounds"].as_array_mut().expect("sounds") {
        sound["enabled"] = json!(false);
        sound["maxInstances"] = json!(1);
        sound["cooldownMs"] = json!(500);
        sound["restartPolicy"] = json!("queue");
    }
    let parse_overlay = |doc: Value| parse(&blob(doc)).expect("accepted").project.audio_mixer.overlay;
    assert!(
        !new["project"]["audioMixer"]["overlay"]["sounds"]
            .as_array()
            .expect("sounds")
            .is_empty()
    );
    assert_eq!(parse_overlay(old), parse_overlay(new));
}

/// `elements-all.json` as format 5 with a small studio (a 6 x 4 m room) around its camera source.
fn with_studio() -> Value {
    let mut doc = load("elements-all.json");
    doc["formatVersion"] = json!(5);
    let camera = doc["project"]["sources"][0]["id"].clone();
    let channel = doc["project"]["audioMixer"]["channels"][0]["id"].clone();
    doc["project"]["studio"] = json!({
        "room": { "width": 6, "depth": 4 },
        "cameras": [{
            "id": "cam-1", "name": "Wide", "sourceId": camera,
            "position": { "x": 3, "z": 0.3 }, "height": 1.5, "rotationDeg": 90, "fovDeg": 70,
            "shot": "wide", "priority": 3,
            "target": { "mode": "auto", "personIds": ["p-1"] }
        }],
        "people": [{ "id": "p-1", "name": "Host", "position": { "x": 3, "z": 2.5 }, "rotationDeg": 270 }],
        "microphones": [{
            "id": "m-1", "name": "Host mic", "channelId": channel, "personId": "p-1",
            "position": { "x": 3, "z": 2.2 }
        }]
    });
    doc["project"]["scenes"][0]["settings"]["director"] = json!({ "enabled": true });
    doc["project"]["settings"]["director"] = json!({ "analyses": { "speaker": { "enabled": true, "weight": 1 } } });
    doc
}

#[test]
fn format_4_and_5_read_the_same_without_a_studio() {
    let v4 = parse(&blob(load("empty.json"))).expect("v4");
    let mut doc = load("empty.json");
    doc["formatVersion"] = json!(5);
    let v5 = parse(&blob(doc)).expect("v5");
    assert_eq!(v4, v5);
    assert!(v5.project.studio.is_none());
    assert_eq!(v5.project.settings.director, DirectorSettings::default());
    assert!(v5.project.scenes.iter().all(|scene| !scene.settings.director.enabled));
}

#[test]
fn a_format_4_document_still_reads() {
    for name in studio_names() {
        let mut doc = load(&name);
        doc["formatVersion"] = json!(4);
        let parsed = parse(&blob(doc)).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(parsed.issues, Vec::new(), "{name}");
    }
}

#[test]
fn reads_the_virtual_studio() {
    let parsed = parse(&blob(with_studio())).expect("parses");
    assert_eq!(parsed.issues, Vec::new());
    let studio = parsed.project.studio.expect("studio");
    let [camera] = studio.cameras.as_slice() else {
        panic!("one camera");
    };
    assert_eq!(camera.shot, CameraShot::Wide);
    assert_eq!(camera.priority, 3);
    assert_eq!(camera.target.mode, TargetMode::Auto);
    assert_eq!(camera.target.person_ids, [PersonId::from("p-1")]);
    assert_eq!(studio.people.len(), 1);
    assert_eq!(studio.microphones[0].person_id, Some(PersonId::from("p-1")));
    assert!((studio.room.width - 6.0).abs() < 1e-9 && (studio.room.depth - 4.0).abs() < 1e-9);
    assert!(parsed.project.scenes[0].settings.director.enabled);
}

#[test]
fn reads_the_director_settings() {
    let mut doc = load("empty.json");
    doc["formatVersion"] = json!(5);
    doc["project"]["settings"]["director"] = json!({
        "minShotMs": 4000, "switchMargin": 0.2, "speakerHoldMs": 500, "speechThresholdDb": -35,
        "analyses": { "speaker": { "enabled": true, "weight": 1.5 } }
    });
    let settings = parse(&blob(doc)).expect("parses").project.settings.director;
    assert!((settings.min_shot_ms - 4000.0).abs() < 1e-9);
    assert!((settings.switch_margin - 0.2).abs() < 1e-9);
    assert!((settings.speaker_hold_ms - 500.0).abs() < 1e-9);
    assert!((settings.speech_threshold_db + 35.0).abs() < 1e-9);
    assert!(settings.analyses["speaker"].enabled);
    assert!((settings.analyses["speaker"].weight - 1.5).abs() < 1e-9);

    let mut doc = load("empty.json");
    doc["formatVersion"] = json!(5);
    doc["project"]["settings"]["director"] = json!({ "minShotMs": 4000 });
    let settings = parse(&blob(doc)).expect("parses").project.settings.director;
    let defaults = DirectorSettings::default();
    assert!((settings.min_shot_ms - 4000.0).abs() < 1e-9);
    assert_eq!(
        DirectorSettings {
            min_shot_ms: defaults.min_shot_ms,
            ..settings
        },
        defaults
    );
}

#[test]
fn an_unknown_shot_and_target_mode_are_kept() {
    let mut doc = with_studio();
    doc["project"]["studio"]["cameras"][0]["shot"] = json!("dolly");
    doc["project"]["studio"]["cameras"][0]["target"]["mode"] = json!("tracking");
    let studio = parse(&blob(doc)).expect("accepted").project.studio.expect("studio");
    assert_eq!(studio.cameras[0].shot, CameraShot::Unknown);
    assert_eq!(studio.cameras[0].target.mode, TargetMode::Unknown);
}

#[test]
fn dangling_studio_references_are_issues() {
    let mut doc = with_studio();
    doc["project"]["studio"]["cameras"][0]["sourceId"] = json!("gone");
    doc["project"]["studio"]["cameras"][0]["target"]["personIds"] = json!(["nobody"]);
    doc["project"]["studio"]["microphones"][0]["channelId"] = json!("gone");
    doc["project"]["studio"]["microphones"][0]["personId"] = json!("nobody");
    let parsed = parse(&blob(doc)).expect("accepted");
    let missing: Vec<&MissingRef> = parsed.issues.iter().map(|issue| &issue.missing).collect();
    assert_eq!(missing.len(), 4, "{:?}", parsed.issues);
    assert!(matches!(missing[0], MissingRef::Source(id) if id.as_ref() == "gone"));
    assert!(matches!(missing[1], MissingRef::Person(id) if id.as_ref() == "nobody"));
    assert!(matches!(missing[2], MissingRef::Channel(id) if id.as_ref() == "gone"));
    assert!(matches!(missing[3], MissingRef::Person(id) if id.as_ref() == "nobody"));
}

#[test]
fn duplicate_studio_ids_are_rejected() {
    let mut doc = with_studio();
    let person = doc["project"]["studio"]["people"][0].clone();
    doc["project"]["studio"]["people"]
        .as_array_mut()
        .expect("array")
        .push(person);
    assert!(matches!(
        rejected(doc),
        ParseError::DuplicateId {
            kind: IdKind::Person,
            ..
        }
    ));

    let mut doc = with_studio();
    let camera = doc["project"]["studio"]["cameras"][0].clone();
    doc["project"]["studio"]["cameras"]
        .as_array_mut()
        .expect("array")
        .push(camera);
    assert!(matches!(
        rejected(doc),
        ParseError::DuplicateId {
            kind: IdKind::StudioCamera,
            ..
        }
    ));
}

#[test]
fn a_bad_studio_field_rejects_the_document_with_its_path() {
    let mut doc = with_studio();
    doc["project"]["studio"]["cameras"][0]["fovDeg"] = json!("wide");
    assert_eq!(structure_path(&rejected(doc)), "project.studio.cameras[0].fovDeg");
}

#[test]
fn unknown_fields_in_the_studio_change_nothing() {
    let plain = parse(&blob(with_studio())).expect("plain");
    let mut future = with_studio();
    add_future_fields(&mut future);
    let parsed = parse(&blob(future)).expect("with new fields");
    assert_eq!(parsed, plain);
}

#[test]
fn scene_people_follow_visible_cameras() {
    let parsed = parse(&blob(with_studio())).expect("parses");
    let project = &parsed.project;
    let names = |project: &bridge_project::Project, scene: &bridge_contract::SceneId| -> Vec<String> {
        project
            .scene_people(scene)
            .iter()
            .map(|person| person.name.clone())
            .collect()
    };
    let scene = project.scenes[0].id.clone();
    assert_eq!(names(project, &scene), ["Host"]);

    let mut hidden = with_studio();
    let count = hidden["project"]["scenes"][0]["elements"]
        .as_array()
        .expect("elements")
        .len();
    for index in 0..count {
        hidden["project"]["scenes"][0]["elements"][index]["visibility"] = json!(false);
    }
    let hidden = parse(&blob(hidden)).expect("parses").project;
    assert!(hidden.scene_people(&scene).is_empty());

    assert!(
        project
            .scene_people(&bridge_contract::SceneId::from("unknown"))
            .is_empty()
    );
    let plain = parse(&blob(load("elements-all.json"))).expect("parses").project;
    assert!(plain.scene_people(&plain.scenes[0].id).is_empty());
}

#[test]
fn scene_people_match_the_studio_fixture() {
    let project = parse(&blob(load("studio-room.json"))).expect("parses").project;
    let people = |name: &str| -> Vec<String> {
        let scene = project.scenes.iter().find(|scene| scene.name == name).expect("scene");
        project
            .scene_people(&scene.id)
            .iter()
            .map(|person| person.name.clone())
            .collect()
    };
    assert_eq!(people("Wide"), ["Host", "Guest"]);
    assert_eq!(people("Host"), ["Host"]);
    assert_eq!(people("Guest"), ["Guest"]);
    assert!(people("Board").is_empty());
    assert!(people("Hidden camera").is_empty());

    let enabled = |name: &str| {
        project
            .scenes
            .iter()
            .find(|scene| scene.name == name)
            .expect("scene")
            .settings
            .director
            .enabled
    };
    assert!(enabled("Wide") && enabled("Host") && enabled("Guest") && enabled("Hidden camera"));
    assert!(!enabled("Board"));

    let director = &project.settings.director;
    assert!((director.min_shot_ms - 4000.0).abs() < 1e-9);
    assert!(!director.analyses["occlusion"].enabled);
    assert!(director.analyses["speaker"].enabled);

    let studio = project.studio.as_ref().expect("studio");
    assert_eq!(studio.cameras.len(), 3);
    assert_eq!(studio.people.len(), 2);
    assert_eq!(studio.microphones.len(), 2);
    for point in studio
        .people
        .iter()
        .map(|person| person.position)
        .chain(studio.cameras.iter().map(|camera| camera.position))
    {
        assert!((0.0..=studio.room.width).contains(&point.x) && (0.0..=studio.room.depth).contains(&point.z));
    }
}

#[test]
fn format_6_carries_the_director_plugin_and_its_values() {
    let parsed = parse(&blob(load("studio-room-v6.json"))).expect("parses");
    assert_eq!(parsed.issues, Vec::new());
    let director = parsed.project.settings.director;
    assert_eq!(director.plugin.as_deref(), Some("moonbase.podcast"));
    assert_eq!(director.values["moonbase.podcast"]["minShotMs"], json!(4000));
    assert_eq!(director.values["moonbase.podcast"]["face.enabled"], json!(true));
    assert!(parsed.project.studio.is_some());
    assert!(parsed.project.scenes[0].settings.director.enabled);
}

#[test]
fn format_6_takes_null_for_no_plugin() {
    let mut doc = load("studio-room-v6.json");
    doc["project"]["settings"]["director"] = json!({ "plugin": null, "values": {} });
    let director = parse(&blob(doc)).expect("parses").project.settings.director;
    assert_eq!(director.plugin, None);
}

#[test]
fn an_older_format_has_no_director_plugin() {
    for version in [4, 5] {
        let mut doc = load("studio-room-v6.json");
        doc["formatVersion"] = json!(version);
        let director = parse(&blob(doc)).expect("parses").project.settings.director;
        assert_eq!(director.plugin, None, "format {version}");
        assert!(director.values.is_empty(), "format {version}");
    }
}

#[test]
fn a_bad_director_of_format_6_is_rejected_with_its_path() {
    let mut doc = load("studio-room-v6.json");
    doc["project"]["settings"]["director"] = json!({ "plugin": 5 });
    assert_eq!(structure_path(&rejected(doc)), "project.settings.director.plugin");
}
