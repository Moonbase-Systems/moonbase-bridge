//! `MixPlan` on the document Studio writes for the audio mixer.
//!
//! The fixture comes from `pnpm bridge:fixtures`. Each case starts from it and changes one
//! thing, so the tests follow the format when Studio regenerates it.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use bridge_audio::{Chain, EffectParams, MixPlan, PlanIssue, SYSTEM_DEVICE_ID, SourceInput, db_to_gain};
use bridge_contract::{DeviceId, ProjectBlob, SceneId, SourceId};
use bridge_project::{ChannelId, EffectId, parse};
use bridge_session::{LoadedProject, ProgramView};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/audio-mixer.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

/// The plan for `scene` (an id), or for no Program scene.
fn plan(doc: &Value, scene: Option<&str>) -> MixPlan {
    let Value::Object(map) = doc.clone() else {
        panic!("document is not an object");
    };
    let parsed = parse(&ProjectBlob(map)).expect("parse");
    let view = ProgramView {
        project: Some(Arc::new(LoadedProject {
            revision: 1,
            project: parsed.project,
            issues: parsed.issues,
        })),
        scene_id: scene.map(SceneId::from),
    };
    MixPlan::from_view(&view).expect("a plan")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

/// Id of `audioMixer.channels[index]`.
fn channel_id(doc: &Value, index: usize) -> String {
    text(&doc["project"]["audioMixer"]["channels"][index]["id"]).to_owned()
}

fn scene_id(doc: &Value, index: usize) -> String {
    text(&doc["project"]["scenes"][index]["id"]).to_owned()
}

/// Adds a scene that shows only the `audioVisual` of one channel, and returns its id.
fn second_scene(doc: &mut Value, id: &str, channel_index: usize) -> String {
    let mut scene = doc["project"]["scenes"][0].clone();
    scene["id"] = json!(id);
    let element = scene["elements"][channel_index].clone();
    scene["elements"] = json!([element]);
    doc["project"]["scenes"].as_array_mut().expect("scenes").push(scene);
    id.to_owned()
}

fn mixer(doc: &mut Value) -> &mut Value {
    &mut doc["project"]["audioMixer"]
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} is not {b}");
}

fn first_scene(doc: &Value) -> String {
    scene_id(doc, 0)
}

#[test]
fn no_document_has_no_plan() {
    assert_eq!(MixPlan::from_view(&ProgramView::default()), None);
}

#[test]
fn gains_are_linear_as_in_studio() {
    let doc = fixture();
    let plan = plan(&doc, Some(&first_scene(&doc)));
    let [host, guest] = plan.channels.as_slice() else {
        panic!("two channels");
    };
    close(guest.trim, db_to_gain(3.0));
    close(guest.fader, db_to_gain(-6.0));
    close(guest.pan, -0.5);
    close(guest.mute, 0.0);
    close(guest.sync_offset_ms, 40.0);
    close(host.mute, 1.0);
    close(host.trim, 1.0);
    close(host.fader, 1.0);
    close(plan.master.volume, 0.8);
    close(plan.master.mute, 1.0);
    close(plan.overlay.fader, db_to_gain(-3.0));
}

#[test]
fn db_to_gain_matches_studio() {
    close(db_to_gain(0.0), 1.0);
    close(db_to_gain(-60.0), 0.001);
    close(db_to_gain(20.0 * 2f64.log10()), 2.0);
}

#[test]
fn values_are_clamped_to_studio_ranges() {
    let mut doc = fixture();
    let host = &mut mixer(&mut doc)["channels"][0];
    host["faderDb"] = json!(20);
    host["trimDb"] = json!(-40);
    host["pan"] = json!(3);
    mixer(&mut doc)["master"]["volume"] = json!(2);
    let plan = plan(&doc, Some(&first_scene(&doc)));
    close(plan.channels[0].fader, db_to_gain(12.0));
    close(plan.channels[0].trim, db_to_gain(-24.0));
    close(plan.channels[0].pan, 1.0);
    close(plan.master.volume, 1.0);
}

#[test]
fn routes_by_the_program_scene_not_the_first() {
    let mut doc = fixture();
    let second = second_scene(&mut doc, "scene-guest", 1);
    let plan = plan(&doc, Some(&second));
    let [host, guest] = plan.channels.as_slice() else {
        panic!("two channels");
    };
    close(host.program_send, 0.0);
    assert!(!host.enabled_in_scene);
    close(guest.program_send, 1.0);
    assert!(guest.enabled_in_scene);
}

#[test]
fn a_global_channel_plays_in_every_scene_and_without_scenes() {
    let mut doc = fixture();
    let second = second_scene(&mut doc, "scene-guest", 1);
    mixer(&mut doc)["channels"][0]["global"] = json!(true);

    let plan_b = plan(&doc, Some(&second));
    assert!(plan_b.channels[0].enabled_in_scene);
    close(plan_b.channels[0].program_send, 1.0);

    let without = plan(&doc, None);
    assert!(without.channels[0].enabled_in_scene);
    assert!(!without.channels[1].enabled_in_scene);
}

#[test]
fn a_hidden_audio_visual_does_not_enable_its_channel() {
    let mut doc = fixture();
    doc["project"]["scenes"][0]["elements"][0]["visibility"] = json!(false);
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert!(!plan.channels[0].enabled_in_scene);
    close(plan.channels[0].program_send, 0.0);
    close(plan.channels[0].monitor_send, 0.0);
}

#[test]
fn solo_in_scene_takes_other_channels_off_the_monitor_not_the_program() {
    let mut doc = fixture();
    mixer(&mut doc)["channels"][1]["solo"] = json!(true);
    mixer(&mut doc)["channels"][0]["monitoring"] = json!("monitor-and-output");
    let plan = plan(&doc, Some(&first_scene(&doc)));
    close(plan.channels[0].monitor_send, 0.0);
    close(plan.channels[0].program_send, 1.0);
    close(plan.channels[1].monitor_send, 1.0);
}

#[test]
fn solo_outside_the_scene_does_not_count() {
    let mut doc = fixture();
    // The scene shows only the host. The soloed guest is not in it.
    let only_host = second_scene(&mut doc, "scene-host", 0);
    mixer(&mut doc)["channels"][1]["solo"] = json!(true);
    mixer(&mut doc)["channels"][0]["monitoring"] = json!("monitor-and-output");
    let plan = plan(&doc, Some(&only_host));
    assert!(!plan.channels[1].enabled_in_scene);
    close(plan.channels[0].monitor_send, 1.0);
}

#[test]
fn mute_comes_before_the_sends() {
    let doc = fixture();
    let plan = plan(&doc, Some(&first_scene(&doc)));
    // The guest is muted in the fixture, and still has its program send.
    close(plan.channels[1].mute, 0.0);
    close(plan.channels[1].program_send, 1.0);
}

#[test]
fn overlay_bus_follows_channel_solo_and_its_own() {
    let mut doc = fixture();
    let scene = first_scene(&doc);
    // The fixture's bus has solo and monitor-and-output. A channel solo does not take it off.
    mixer(&mut doc)["channels"][0]["solo"] = json!(true);
    let both = plan(&doc, Some(&scene));
    close(both.overlay.program_send, 1.0);
    close(both.overlay.monitor_send, 1.0);

    mixer(&mut doc)["overlay"]["solo"] = json!(false);
    let channel_only = plan(&doc, Some(&scene));
    close(channel_only.overlay.program_send, 1.0);
    close(channel_only.overlay.monitor_send, 0.0);

    mixer(&mut doc)["overlay"]["monitoring"] = json!("monitor");
    let monitor_only = plan(&doc, Some(&scene));
    close(monitor_only.overlay.program_send, 0.0);
}

#[test]
fn disabled_effects_drop_out_and_order_stays() {
    let mut doc = fixture();
    let ids: Vec<String> = mixer(&mut doc)["channels"][0]["effects"]
        .as_array()
        .expect("effects")
        .iter()
        .map(|effect| text(&effect["id"]).to_owned())
        .collect();
    // high-pass, eq-band, noise-gate, compressor, limiter
    mixer(&mut doc)["channels"][0]["effects"][2]["enabled"] = json!(false);
    let plan = plan(&doc, Some(&first_scene(&doc)));
    let got: Vec<&str> = plan.channels[0]
        .effects
        .iter()
        .map(|effect| effect.id.as_ref())
        .collect();
    assert_eq!(got, [&ids[0], &ids[1], &ids[3], &ids[4]]);
    assert!(matches!(plan.channels[0].effects[0].params, EffectParams::HighPass(_)));
    assert_eq!(plan.master.effects.len(), 1);
    assert!(matches!(plan.master.effects[0].params, EffectParams::Limiter(_)));
    assert_eq!(plan.overlay.effects.len(), 1);
    assert!(matches!(plan.overlay.effects[0].params, EffectParams::Compressor(_)));
    assert!(plan.issues.is_empty());
}

#[test]
fn an_unknown_effect_is_skipped_and_reported() {
    let mut doc = fixture();
    let host = ChannelId::from(channel_id(&doc, 0).as_str());
    let effects = mixer(&mut doc)["channels"][0]["effects"]
        .as_array_mut()
        .expect("effects");
    effects.insert(
        1,
        json!({ "id": "fx-reverb", "name": "Reverb", "enabled": true, "type": "reverb", "parameters": {} }),
    );
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(plan.channels[0].effects.len(), 5);
    assert!(
        plan.channels[0]
            .effects
            .iter()
            .all(|effect| effect.id.as_ref() != "fx-reverb")
    );
    assert_eq!(
        plan.issues,
        [PlanIssue::UnknownEffect {
            chain: Chain::Channel(host),
            effect_id: EffectId::from("fx-reverb"),
            kind: "reverb".to_owned(),
        }]
    );
}

#[test]
fn an_unknown_eq_filter_is_skipped() {
    let mut doc = fixture();
    let host = ChannelId::from(channel_id(&doc, 0).as_str());
    let eq_id = text(&mixer(&mut doc)["channels"][0]["effects"][1]["id"]).to_owned();
    mixer(&mut doc)["channels"][0]["effects"][1]["parameters"]["filter"] = json!("bandpass");
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(plan.channels[0].effects.len(), 4);
    assert_eq!(
        plan.issues,
        [PlanIssue::UnknownEqFilter {
            chain: Chain::Channel(host),
            effect_id: EffectId::from(eq_id.as_str()),
        }]
    );
}

fn device(id: &str) -> SourceInput {
    SourceInput::Device(DeviceId::from(id))
}

#[test]
fn a_source_outside_every_channel_is_not_an_input() {
    let mut doc = fixture();
    doc["project"]["sources"]
        .as_array_mut()
        .expect("sources")
        .push(json!({ "id": "src-extra", "name": "Spare", "type": "audio", "deviceId": "mic-3" }));
    let plan = plan(&doc, Some(&first_scene(&doc)));
    let inputs: Vec<&SourceInput> = plan.inputs().map(|source| &source.input).collect();
    assert_eq!(inputs, [&device("mic-1"), &device("mic-2")]);
}

#[test]
fn a_non_audio_source_in_a_channel_is_ignored() {
    let mut doc = fixture();
    doc["project"]["sources"]
        .as_array_mut()
        .expect("sources")
        .push(json!({ "id": "src-cam", "name": "Cam", "type": "camera" }));
    let host = ChannelId::from(channel_id(&doc, 0).as_str());
    mixer(&mut doc)["channels"][0]["sourceIds"]
        .as_array_mut()
        .expect("sourceIds")
        .push(json!("src-cam"));
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(plan.channels[0].sources.len(), 1);
    assert_eq!(
        plan.issues,
        [PlanIssue::NotAudio {
            channel_id: host,
            source_id: SourceId::from("src-cam"),
        }]
    );
}

#[test]
fn source_inputs_by_device_id() {
    let scene_of = |doc: &Value| first_scene(doc);
    let host_input = |doc: &Value| {
        plan(doc, Some(&scene_of(doc))).channels[0]
            .sources
            .first()
            .map(|s| s.input.clone())
    };

    let mut doc = fixture();
    doc["project"]["sources"][0]["deviceId"] = json!("system");
    assert_eq!(host_input(&doc), Some(SourceInput::System));
    assert_eq!(SYSTEM_DEVICE_ID, "system");

    doc["project"]["sources"][0]["deviceId"] = json!("moonbase:browser-tab");
    assert_eq!(host_input(&doc), Some(SourceInput::BrowserTab));

    // A file, without a device.
    let asset = doc["project"]["assets"][0]["id"].clone();
    let source = doc["project"]["sources"][0].as_object_mut().expect("source");
    source.remove("deviceId");
    source.insert("assetId".to_owned(), asset.clone());
    assert_eq!(
        host_input(&doc),
        Some(SourceInput::File(bridge_project::AssetId::from(text(&asset))))
    );

    // Both: the device wins.
    doc["project"]["sources"][0]["deviceId"] = json!("mic-1");
    assert_eq!(host_input(&doc), Some(device("mic-1")));

    // Neither: no input.
    let source = doc["project"]["sources"][0].as_object_mut().expect("source");
    source.remove("deviceId");
    source.remove("assetId");
    assert_eq!(host_input(&doc), None);
}

#[test]
fn a_source_in_two_channels_stays_in_the_first() {
    let mut doc = fixture();
    let host_source = mixer(&mut doc)["channels"][0]["sourceIds"][0].clone();
    let guest = ChannelId::from(channel_id(&doc, 1).as_str());
    mixer(&mut doc)["channels"][1]["sourceIds"]
        .as_array_mut()
        .expect("sourceIds")
        .push(host_source.clone());
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(plan.channels[0].sources.len(), 1);
    assert_eq!(plan.channels[1].sources.len(), 1);
    assert_eq!(plan.channels[0].sources[0].source_id.as_ref(), text(&host_source));
    assert_ne!(plan.channels[1].sources[0].source_id.as_ref(), text(&host_source));
    assert_eq!(
        plan.issues,
        [PlanIssue::SourceInTwoChannels {
            channel_id: guest,
            source_id: SourceId::from(text(&host_source)),
        }]
    );
}

#[test]
fn an_unknown_monitoring_routes_as_off() {
    let mut doc = fixture();
    mixer(&mut doc)["channels"][0]["monitoring"] = json!("sidechain");
    let plan = plan(&doc, Some(&first_scene(&doc)));
    close(plan.channels[0].program_send, 1.0);
    close(plan.channels[0].monitor_send, 0.0);
}

#[test]
fn a_negative_sync_offset_is_an_issue_and_a_positive_one_is_not() {
    let mut doc = fixture();
    mixer(&mut doc)["channels"][0]["syncOffsetMs"] = json!(-100);
    mixer(&mut doc)["channels"][1]["syncOffsetMs"] = json!(250);
    let host = ChannelId::from(channel_id(&doc, 0).as_str());
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(plan.issues, [PlanIssue::NegativeSyncOffset(host)]);
    close(plan.channels[0].sync_offset_ms, -100.0);
    close(plan.channels[1].sync_offset_ms, 250.0);
}

// --- Video and animation layers ---------------------------------------------------------------

const VIDEO_SOURCE: &str = "00000000-0000-4000-8000-000000000011";
const VIDEO_ELEMENT: &str = "00000000-0000-4000-8000-000000000012";
const IMAGE_SOURCE: &str = "00000000-0000-4000-8000-000000000009";
const ANIMATION_SOURCE: &str = "00000000-0000-4000-8000-000000000022";

/// Studio's all-elements document with one channel, not `global`, that lists `sources` and has
/// no `audioVisual` element: only a visual source can turn it on.
fn layers(sources: &[&str]) -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/elements-all.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
    let project = &mut doc["project"];
    let channel = &mut project["audioMixer"]["channels"][0];
    channel["sourceIds"] = json!(sources);
    channel["global"] = json!(false);
    project["scenes"][0]["elements"]
        .as_array_mut()
        .expect("elements")
        .retain(|element| element["type"] != "audioVisual");
    doc
}

fn set_visibility(doc: &mut Value, element: &str, visible: bool) {
    for candidate in doc["project"]["scenes"][0]["elements"]
        .as_array_mut()
        .expect("elements")
    {
        if candidate["id"] == element {
            candidate["visibility"] = json!(visible);
        }
    }
}

fn first_channel(plan: &MixPlan) -> &bridge_audio::ChannelPlan {
    &plan.channels[0]
}

#[test]
fn a_video_in_a_channel_is_an_input_and_a_visible_layer_turns_the_channel_on() {
    let doc = layers(&[VIDEO_SOURCE]);
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(
        first_channel(&plan)
            .sources
            .iter()
            .map(|source| &source.input)
            .collect::<Vec<_>>(),
        [&SourceInput::Video(SourceId::from(VIDEO_SOURCE))]
    );
    assert!(first_channel(&plan).enabled_in_scene);
    close(first_channel(&plan).program_send, 1.0);
    assert_eq!(plan.issues, []);
}

#[test]
fn a_web_page_in_a_channel_is_an_input_and_a_visible_layer_turns_the_channel_on() {
    const PAGE_SOURCE: &str = "00000000-0000-4000-8000-000000000017";
    const PAGE_ELEMENT: &str = "00000000-0000-4000-8000-000000000018";
    let mut doc = layers(&[PAGE_SOURCE]);
    let shown = plan(&doc, Some(&first_scene(&doc)));
    let inputs: Vec<_> = shown.inputs().map(|source| &source.input).collect();
    assert_eq!(inputs, [&SourceInput::Page(SourceId::from(PAGE_SOURCE))]);
    assert!(first_channel(&shown).enabled_in_scene);
    assert_eq!(shown.issues, []);
    set_visibility(&mut doc, PAGE_ELEMENT, false);
    let hidden = plan(&doc, Some(&first_scene(&doc)));
    assert!(!first_channel(&hidden).enabled_in_scene);
}

#[test]
fn a_hidden_video_layer_does_not_turn_its_channel_on() {
    let mut doc = layers(&[VIDEO_SOURCE]);
    set_visibility(&mut doc, VIDEO_ELEMENT, false);
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert!(!first_channel(&plan).enabled_in_scene);
    close(first_channel(&plan).program_send, 0.0);
    close(first_channel(&plan).monitor_send, 0.0);
    // It is still an input: all sources are opened when their channel plays (D5).
    assert_eq!(first_channel(&plan).sources.len(), 1);
}

#[test]
fn a_video_layer_on_another_scene_does_not_turn_the_channel_on_in_this_one() {
    let mut doc = layers(&[VIDEO_SOURCE]);
    let mut other = doc["project"]["scenes"][0].clone();
    other["id"] = json!("scene-without-video");
    other["elements"] = json!([]);
    doc["project"]["scenes"].as_array_mut().expect("scenes").push(other);
    let plan = plan(&doc, Some("scene-without-video"));
    assert!(!first_channel(&plan).enabled_in_scene);
    // And the first scene still does.
    let first = self::plan(&doc, Some(&first_scene(&doc)));
    assert!(first_channel(&first).enabled_in_scene);
}

#[test]
fn two_elements_of_one_source_are_one_input() {
    let mut doc = layers(&[VIDEO_SOURCE]);
    let mut again = doc["project"]["scenes"][0]["elements"]
        .as_array()
        .expect("elements")
        .iter()
        .find(|element| element["id"] == VIDEO_ELEMENT)
        .expect("element")
        .clone();
    again["id"] = json!("second-element");
    doc["project"]["scenes"][0]["elements"]
        .as_array_mut()
        .expect("elements")
        .push(again);
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(plan.inputs().count(), 1);
}

#[test]
fn an_image_and_a_picture_sequence_are_still_not_audio() {
    // The image source, and the animation that is a GIF.
    for source in [IMAGE_SOURCE, ANIMATION_SOURCE] {
        let doc = layers(&[source]);
        let plan = plan(&doc, Some(&first_scene(&doc)));
        assert_eq!(plan.inputs().count(), 0, "{source}");
        assert_eq!(
            plan.issues,
            [PlanIssue::NotAudio {
                channel_id: ChannelId::from(channel_id(&doc, 0).as_str()),
                source_id: SourceId::from(source),
            }]
        );
        assert!(!first_channel(&plan).enabled_in_scene, "{source}");
    }
}

#[test]
fn an_animation_that_is_a_video_file_is_an_input() {
    let mut doc = layers(&[ANIMATION_SOURCE]);
    for source in doc["project"]["sources"].as_array_mut().expect("sources") {
        if source["id"] == ANIMATION_SOURCE {
            source["mediaKind"] = json!("video");
        }
    }
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(
        first_channel(&plan)
            .sources
            .iter()
            .map(|source| &source.input)
            .collect::<Vec<_>>(),
        [&SourceInput::Video(SourceId::from(ANIMATION_SOURCE))]
    );
    assert!(first_channel(&plan).enabled_in_scene);
    assert_eq!(plan.issues, []);
}

#[test]
fn a_video_in_two_channels_stays_in_the_first() {
    let mut doc = layers(&[VIDEO_SOURCE]);
    let mut second = doc["project"]["audioMixer"]["channels"][0].clone();
    second["id"] = json!("second-channel");
    doc["project"]["audioMixer"]["channels"]
        .as_array_mut()
        .expect("channels")
        .push(second);
    let plan = plan(&doc, Some(&first_scene(&doc)));
    assert_eq!(plan.channels[0].sources.len(), 1);
    assert_eq!(plan.channels[1].sources.len(), 0);
    assert_eq!(
        plan.issues,
        [PlanIssue::SourceInTwoChannels {
            channel_id: ChannelId::from("second-channel"),
            source_id: SourceId::from(VIDEO_SOURCE),
        }]
    );
}

fn video_sound() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/video-sound.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

const CLIP_SOURCE: &str = "00000000-0000-4000-8000-000000000006";
const CLIP_ELEMENT: &str = "00000000-0000-4000-8000-000000000008";

#[test]
fn the_video_sound_fixture_mixes_the_clip_and_not_the_silent_one() {
    let doc = video_sound();
    for scene in 0..2 {
        let plan = plan(&doc, Some(&scene_id(&doc, scene)));
        assert_eq!(plan.issues, [], "scene {scene}");
        let [channel] = plan.channels.as_slice() else {
            panic!("one channel");
        };
        // The one input is the clip, which is in a channel; the silent one is in none.
        assert_eq!(
            channel.sources.iter().map(|source| &source.input).collect::<Vec<_>>(),
            [&SourceInput::Video(SourceId::from(CLIP_SOURCE))]
        );
        assert!(channel.enabled_in_scene, "scene {scene}: its layer is visible");
        close(channel.program_send, 1.0);
        close(channel.fader, db_to_gain(-6.0));
        close(channel.trim, db_to_gain(2.0));
        close(channel.mute, 1.0);
    }
}

#[test]
fn the_clip_of_the_video_sound_fixture_is_off_while_its_layer_is_hidden_or_gone() {
    let mut doc = video_sound();
    set_visibility(&mut doc, CLIP_ELEMENT, false);
    let plan_hidden = plan(&doc, Some(&scene_id(&doc, 0)));
    assert!(!first_channel(&plan_hidden).enabled_in_scene);
    close(first_channel(&plan_hidden).program_send, 0.0);
    // Scene 2 still shows the clip.
    assert!(first_channel(&plan(&doc, Some(&scene_id(&doc, 1)))).enabled_in_scene);
    // No Program scene: only global channels play, and this one is not.
    assert!(!first_channel(&plan(&doc, None)).enabled_in_scene);
}
