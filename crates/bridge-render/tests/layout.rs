//! The layout matches what the Studio preview computes for the same documents.
//!
//! `tests/fixtures/layout/*.json` come from `pnpm bridge:fixtures` in `moonbase-studio-web`: the
//! preview's own `applyPlacement` and Pixi containers, read back with `toGlobal`. The documents
//! are the Studio fixtures in `bridge-project`. Regenerate both together.

mod common;

use std::fs;
use std::path::PathBuf;

use bridge_contract::{ProjectBlob, SceneId};
use bridge_project::BlendMode;
use bridge_render::{Background, DrawItem, MediaSizes, MetadataSizes, Size, layout};
use serde::Deserialize;
use serde_json::Value;

/// Studio rounds to six decimals. The check is far tighter than one output pixel.
const TOLERANCE: f64 = 0.01;

#[derive(Debug, Deserialize)]
struct Fixture {
    frame: FixtureSize,
    scenes: Vec<FixtureScene>,
}

#[derive(Debug, Deserialize)]
struct FixtureSize {
    width: f64,
    height: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FixtureScene {
    scene_id: String,
    background: Value,
    items: Vec<FixtureItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FixtureItem {
    element_id: String,
    opacity: f64,
    blend_mode: String,
    corner_radius: f64,
    #[serde(rename = "box")]
    corners: Vec<[f64; 2]>,
    content: Option<FixtureContent>,
}

#[derive(Debug, Deserialize)]
struct FixtureContent {
    corners: Vec<[f64; 2]>,
    uv: [f64; 4],
}

fn dir(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir("tests/fixtures/layout"))
        .expect("layout fixtures")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_ascii_lowercase().ends_with(".json"))
        .collect();
    names.sort();
    names
}

fn blend_name(blend: BlendMode) -> &'static str {
    match blend {
        BlendMode::Normal | BlendMode::Unknown => "normal",
        BlendMode::Multiply => "multiply",
        BlendMode::Screen => "screen",
        BlendMode::Add => "add",
    }
}

fn assert_close(what: &str, got: &[(f64, f64)], want: &[[f64; 2]]) {
    assert_eq!(got.len(), want.len(), "{what}: corner count");
    for (index, (got, want)) in got.iter().zip(want).enumerate() {
        let off = (got.0 - want[0]).abs().max((got.1 - want[1]).abs());
        assert!(
            off <= TOLERANCE,
            "{what}: corner {index} is {got:?}, Studio has {want:?} (off by {off})"
        );
    }
}

fn check_item(what: &str, item: &DrawItem<'_>, want: &FixtureItem) {
    assert_eq!(item.element.id.as_ref(), want.element_id, "{what}: element order");
    assert!((item.opacity - want.opacity).abs() < 1e-6, "{what}: opacity");
    assert_eq!(blend_name(item.blend), want.blend_mode, "{what}: blend mode");
    assert!(
        (item.corner_radius - want.corner_radius).abs() < 1e-9,
        "{what}: corner radius"
    );
    assert_close(&format!("{what} box"), &item.box_corners(), &want.corners);
    match (&item.content, &want.content) {
        (None, None) => {}
        (Some(content), Some(expected)) => {
            let corners = content.rect.corners().map(|point| item.transform.apply(point));
            assert_close(&format!("{what} content"), &corners, &expected.corners);
            let uv = [content.uv.x, content.uv.y, content.uv.width, content.uv.height];
            for (got, want) in uv.iter().zip(expected.uv) {
                assert!(
                    (got - want).abs() < 1e-6,
                    "{what}: uv {uv:?}, Studio has {:?}",
                    expected.uv
                );
            }
        }
        (got, want) => panic!("{what}: content {got:?}, Studio has {want:?}"),
    }
}

fn check_background(what: &str, got: &Background<'_>, want: &Value) {
    match (got, want["kind"].as_str()) {
        (Background::None, Some("none")) => {}
        (Background::Color(color), Some("color")) => assert_eq!(Some(*color), want["color"].as_str(), "{what}"),
        (Background::Image { asset_id, rect, .. }, Some("image")) => {
            assert_eq!(Some(asset_id.as_ref()), want["assetId"].as_str(), "{what}");
            let got = rect.map(|rect| [rect.x, rect.y, rect.width, rect.height]);
            let want: Option<[f64; 4]> = serde_json::from_value(want["rect"].clone()).expect("rect");
            match (got, want) {
                (None, None) => {}
                (Some(got), Some(want)) => {
                    for (got, want) in got.iter().zip(want) {
                        assert!((got - want).abs() <= TOLERANCE, "{what}: {got} vs {want}");
                    }
                }
                other => panic!("{what}: background rect {other:?}"),
            }
        }
        (got, _) => panic!("{what}: background {got:?}, Studio has {want}"),
    }
}

#[test]
fn layout_matches_the_studio_preview() {
    let names = names();
    assert!(!names.is_empty(), "no layout fixtures: run `just project-fixtures`");
    for name in names {
        let document: Value = serde_json::from_str(
            &fs::read_to_string(dir("../bridge-project/tests/fixtures/studio").join(&name))
                .unwrap_or_else(|error| panic!("{name}: project fixture: {error}")),
        )
        .expect("project json");
        let Value::Object(map) = document else {
            panic!("{name} is not an object");
        };
        let project = bridge_project::parse(&ProjectBlob(map))
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .project;
        let expected: Fixture =
            serde_json::from_str(&fs::read_to_string(dir("tests/fixtures/layout").join(&name)).expect("layout"))
                .unwrap_or_else(|error| panic!("{name}: layout fixture: {error}"));
        let frame = Size::new(expected.frame.width, expected.frame.height);
        assert_eq!(project.scenes.len(), expected.scenes.len(), "{name}: scene count");

        for want in &expected.scenes {
            let scene = project
                .scene(&SceneId::from(want.scene_id.as_str()))
                .unwrap_or_else(|| panic!("{name}: scene {}", want.scene_id));
            let list = layout(&project, scene, frame, &MetadataSizes);
            let what = format!("{name} scene {}", scene.name);
            check_background(&what, &list.background, &want.background);
            assert_eq!(
                list.items.len(),
                want.items.len(),
                "{what}: item count {:?}",
                list.items
                    .iter()
                    .map(|item| item.element.id.as_ref())
                    .collect::<Vec<_>>()
            );
            for (item, want) in list.items.iter().zip(&want.items) {
                check_item(&format!("{what} element {}", item.element.name), item, want);
            }
        }
    }
}

/// Every live element reports this size, as a texture of the last frame would.
struct LastFrame(Size);

impl MediaSizes for LastFrame {
    fn element(&self, _: &bridge_project::Project, _: &bridge_project::SceneElement) -> Option<Size> {
        Some(self.0)
    }

    fn asset(&self, _: &bridge_project::Project, _: &bridge_project::AssetId) -> Option<Size> {
        None
    }
}

/// A scene with one camera element of the fixture's camera source, cropped 25% left and 50% bottom.
fn camera_project() -> bridge_project::Project {
    let mut element = common::shape(1, [0.0, 0.0, 200.0, 100.0], &serde_json::json!({}));
    element["type"] = serde_json::json!("camera");
    element["sourceId"] = serde_json::json!("00000000-0000-4000-8000-000000000005");
    element["crop"] = serde_json::json!({ "left": 0.25, "right": 0, "top": 0, "bottom": 0.5 });
    element["settings"] = serde_json::json!({
        "fitMode": "fill", "cornerRadius": 0, "maskSourceId": null, "mirror": false, "preferredAspectRatio": null
    });
    let scene = common::scene(1, serde_json::json!({ "kind": "none" }), vec![element], &[]);
    common::project_with(vec![scene])
}

#[test]
fn a_camera_crop_reaches_the_uv() {
    let project = camera_project();
    let list = layout(
        &project,
        &project.scenes[0],
        Size::new(200.0, 100.0),
        &LastFrame(Size::new(1280.0, 720.0)),
    );
    assert_eq!(list.items.len(), 1);
    let item = &list.items[0];
    let content = item.content.expect("content");
    assert!(item.live, "a camera shows live frames");
    let rect = [content.rect.x, content.rect.y, content.rect.width, content.rect.height];
    for (got, want) in rect.iter().zip([0.0, 0.0, 200.0, 100.0]) {
        assert!(
            (got - want).abs() < 1e-9,
            "fill stretches the cropped part over the box: {rect:?}"
        );
    }
    let uv = [content.uv.x, content.uv.y, content.uv.width, content.uv.height];
    for (got, want) in uv.iter().zip([0.25, 0.0, 0.75, 0.5]) {
        assert!((got - want).abs() < 1e-9, "uv {uv:?}");
    }
}

#[test]
fn a_live_element_without_a_frame_has_no_content() {
    let project = camera_project();
    let list = layout(&project, &project.scenes[0], Size::new(200.0, 100.0), &MetadataSizes);
    assert!(list.items[0].content.is_none());
    assert!(list.items[0].live);
}
