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

/// The audio mixer document: a host mic `mic-1` and a muted guest mic `mic-2`.
pub(crate) fn fixture() -> Value {
    read("audio-mixer.json")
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
