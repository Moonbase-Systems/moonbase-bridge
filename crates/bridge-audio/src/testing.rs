//! Helpers for the tests of this crate: Studio's fixture and a Program view of an edited copy.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use bridge_contract::{ProjectBlob, SceneId};
use bridge_project::parse;
use bridge_session::{LoadedProject, ProgramView};
use serde_json::Value;

pub(crate) const HOST_SOURCE: &str = "00000000-0000-4000-8000-000000000003";
pub(crate) const GUEST_SOURCE: &str = "00000000-0000-4000-8000-000000000006";

fn read(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../bridge-project/tests/fixtures/studio")
        .join(name);
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

/// The audio mixer document as Studio wrote it: a host mic `mic-1` and a muted guest mic
/// `mic-2`, with five effects on the host channel, a limiter on the master and a compressor on
/// the overlay bus.
pub(crate) fn fixture_with_effects() -> Value {
    read("audio-mixer.json")
}

/// The same document without any effect, so tests of routing, gains and timing hear the plain
/// mix, and filter tails do not break their exact-silence checks.
pub(crate) fn fixture() -> Value {
    let mut doc = fixture_with_effects();
    let mixer = mixer(&mut doc);
    for channel in mixer["channels"].as_array_mut().expect("channels") {
        channel["effects"] = Value::Array(Vec::new());
    }
    mixer["master"]["effects"] = Value::Array(Vec::new());
    mixer["overlay"]["effects"] = Value::Array(Vec::new());
    doc
}

/// A document without audio sources.
pub(crate) fn empty() -> Value {
    read("empty.json")
}

/// What Program shows for `doc` at `revision`: its first scene.
pub(crate) fn view(doc: &Value, revision: u64) -> ProgramView {
    let Value::Object(map) = doc.clone() else {
        panic!("the document is not an object");
    };
    let parsed = parse(&ProjectBlob(map)).expect("parse");
    let scene_id = parsed
        .project
        .scenes
        .first()
        .map(|scene| SceneId::from(scene.id.as_ref()));
    ProgramView {
        project: Some(Arc::new(LoadedProject {
            revision,
            project: parsed.project,
            issues: parsed.issues,
        })),
        scene_id,
    }
}

/// The mixer part of a document, to edit.
pub(crate) fn mixer(doc: &mut Value) -> &mut Value {
    &mut doc["project"]["audioMixer"]
}

/// The video source, its asset and its element of Studio's all-elements document, as ids.
pub(crate) const VIDEO_SOURCE: &str = "00000000-0000-4000-8000-000000000011";
/// The id of the element that shows [`VIDEO_SOURCE`], and of a second one that [`with_video`] adds.
pub(crate) const VIDEO_ELEMENT: &str = "00000000-0000-4000-8000-000000000012";
pub(crate) const VIDEO_ELEMENT_2: &str = "00000000-0000-4000-8000-0000000000f2";

/// Adds the video asset, the video source and one element that shows it to the first scene of
/// `doc`, and lists the source in channel `channel`. The asset is stored, with a digest.
pub(crate) fn with_video(doc: &mut Value, channel: usize) {
    let all = read("elements-all.json");
    let find = |list: &str, id: &str| -> Value {
        all["project"][list]
            .as_array()
            .expect("list")
            .iter()
            .find(|item| item["id"] == id)
            .expect("item")
            .clone()
    };
    let mut asset = find("assets", "00000000-0000-4000-8000-000000000004");
    asset["location"] = serde_json::json!({ "kind": "storageKey", "key": "video" });
    asset["metadata"]["sha256"] = serde_json::json!("cd".repeat(32));
    let source = find("sources", VIDEO_SOURCE);
    let element = all["project"]["scenes"][0]["elements"]
        .as_array()
        .expect("elements")
        .iter()
        .find(|element| element["id"] == VIDEO_ELEMENT)
        .expect("element")
        .clone();
    let project = &mut doc["project"];
    project["assets"].as_array_mut().expect("assets").push(asset);
    project["sources"].as_array_mut().expect("sources").push(source);
    project["scenes"][0]["elements"]
        .as_array_mut()
        .expect("elements")
        .push(element);
    project["audioMixer"]["channels"][channel]["sourceIds"]
        .as_array_mut()
        .expect("sourceIds")
        .push(serde_json::json!(VIDEO_SOURCE));
}

/// The browser source of `elements-all.json`, and the element that shows it.
pub(crate) const PAGE_SOURCE: &str = "00000000-0000-4000-8000-000000000017";
pub(crate) const PAGE_ELEMENT: &str = "00000000-0000-4000-8000-000000000018";

/// Adds the web page of `elements-all.json` to the first scene, with its source in a channel.
pub(crate) fn with_page(doc: &mut Value, channel: usize) {
    let all = read("elements-all.json");
    let find = |list: &Value, id: &str| -> Value {
        list.as_array()
            .expect("list")
            .iter()
            .find(|item| item["id"] == id)
            .expect("item")
            .clone()
    };
    let source = find(&all["project"]["sources"], PAGE_SOURCE);
    let element = find(&all["project"]["scenes"][0]["elements"], PAGE_ELEMENT);
    let project = &mut doc["project"];
    let mut push = |list: &str, item: Value| project[list].as_array_mut().expect("list").push(item);
    push("sources", source);
    project["scenes"][0]["elements"]
        .as_array_mut()
        .expect("elements")
        .push(element);
    project["audioMixer"]["channels"][channel]["sourceIds"]
        .as_array_mut()
        .expect("sourceIds")
        .push(serde_json::json!(PAGE_SOURCE));
}

/// A second element of the first scene that shows the same video, with its own settings.
pub(crate) fn show_video_again(doc: &mut Value) {
    let mut element = doc["project"]["scenes"][0]["elements"]
        .as_array()
        .expect("elements")
        .iter()
        .find(|element| element["id"] == VIDEO_ELEMENT)
        .expect("the video element")
        .clone();
    element["id"] = serde_json::json!(VIDEO_ELEMENT_2);
    element["settings"]["startTime"] = serde_json::json!(3);
    doc["project"]["scenes"][0]["elements"]
        .as_array_mut()
        .expect("elements")
        .push(element);
}

/// Sets `visibility` of the element `id` in the first scene.
pub(crate) fn set_visible(doc: &mut Value, id: &str, visible: bool) {
    for element in doc["project"]["scenes"][0]["elements"]
        .as_array_mut()
        .expect("elements")
    {
        if element["id"] == id {
            element["visibility"] = serde_json::json!(visible);
        }
    }
}

/// `count` more video sources, each with its own file and its own visible element in the first
/// scene, listed first in channel 0, before its microphone.
pub(crate) fn with_many_videos(doc: &mut Value, count: usize) {
    with_video(doc, 0);
    let project = &mut doc["project"];
    let asset = project["assets"]
        .as_array()
        .expect("assets")
        .last()
        .expect("asset")
        .clone();
    let source = project["sources"]
        .as_array()
        .expect("sources")
        .last()
        .expect("source")
        .clone();
    let element = project["scenes"][0]["elements"]
        .as_array()
        .expect("elements")
        .last()
        .expect("element")
        .clone();
    let mut ids = Vec::new();
    for number in 0..count {
        let (mut asset, mut source, mut element) = (asset.clone(), source.clone(), element.clone());
        asset["id"] = serde_json::json!(format!("video-asset-{number}"));
        asset["metadata"]["sha256"] = serde_json::json!(format!("{number:02x}").repeat(32));
        source["id"] = serde_json::json!(format!("video-source-{number}"));
        source["assetId"] = serde_json::json!(format!("video-asset-{number}"));
        element["id"] = serde_json::json!(format!("video-element-{number}"));
        element["sourceId"] = serde_json::json!(format!("video-source-{number}"));
        ids.push(serde_json::json!(format!("video-source-{number}")));
        project["assets"].as_array_mut().expect("assets").push(asset);
        project["sources"].as_array_mut().expect("sources").push(source);
        project["scenes"][0]["elements"]
            .as_array_mut()
            .expect("elements")
            .push(element);
    }
    // The first video that `with_video` listed goes too: all of them come before the microphone.
    let list = project["audioMixer"]["channels"][0]["sourceIds"]
        .as_array_mut()
        .expect("sourceIds");
    list.retain(|id| id != VIDEO_SOURCE);
    list.splice(0..0, ids);
}
