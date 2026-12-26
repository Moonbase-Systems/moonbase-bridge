//! Helpers shared by the GPU tests.

#![allow(dead_code, reason = "each test crate uses a different part")]

use bridge_contract::ProjectBlob;
use bridge_project::Project;
use bridge_render::{Frame, Gpu};
use serde_json::{Value, json};
use sha2::Digest;
use std::fmt::Write as _;

pub(crate) const WIDTH: f64 = 200.0;
pub(crate) const HEIGHT: f64 = 100.0;

pub(crate) fn transform(x: f64, y: f64, width: f64, height: f64) -> Value {
    json!({
        "x": x, "y": y, "width": width, "height": height,
        "scaleX": 1, "scaleY": 1, "rotation": 0, "anchorX": 0.5, "anchorY": 0.5,
        "flipX": false, "flipY": false, "keepAspectRatio": false
    })
}

/// A shape element; `settings` overrides the defaults of a blue rectangle.
pub(crate) fn shape(id: u32, [x, y, width, height]: [f64; 4], settings: &Value) -> Value {
    let mut all = json!({
        "shapeType": "rectangle", "fillColor": "#0000ff", "fillOpacity": 1,
        "strokeColor": null, "strokeWidth": 0, "cornerRadius": 0, "gradient": null
    });
    for (key, value) in settings.as_object().expect("settings") {
        all[key] = value.clone();
    }
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": format!("Shape {id}"),
        "parentGroupId": null,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "shape",
        "sourceId": "00000000-0000-4000-8000-000000000999",
        "settings": all
    })
}

/// A scene with the given id suffix, background, elements, and groups.
pub(crate) fn scene(id: u32, background: Value, elements: Vec<Value>, groups: &[Value]) -> Value {
    let mut scene = json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": format!("Scene {id}"),
        "settings": { "defaultTransitionId": null },
        "groups": groups
    });
    scene["background"] = background;
    scene["elements"] = Value::Array(elements);
    scene
}

/// The Studio fixture with every element type, with these scenes and a small frame.
pub(crate) fn project_with(scenes: Vec<Value>) -> Project {
    parse(document_with(scenes))
}

/// [`project_with`] as JSON, to change before [`parse`].
pub(crate) fn document_with(scenes: Vec<Value>) -> Value {
    let mut document: Value = serde_json::from_str(include_str!(
        "../../../bridge-project/tests/fixtures/studio/elements-all.json"
    ))
    .expect("json");
    let project = &mut document["project"];
    project["settings"]["outputProfile"]["width"] = json!(WIDTH);
    project["settings"]["outputProfile"]["height"] = json!(HEIGHT);
    project["settings"]["outputProfile"]["frameRate"] = json!(30);
    let shape_source = project["sources"]
        .as_array()
        .and_then(|sources| sources.iter().find(|source| source["type"] == "shape"))
        .expect("shape source")["id"]
        .clone();
    let mut scenes = scenes;
    for scene in &mut scenes {
        for element in scene["elements"].as_array_mut().expect("elements") {
            if element["type"] == "shape" {
                element["sourceId"] = shape_source.clone();
            }
        }
    }
    project["scenes"] = json!(scenes);
    document
}

/// The document as Bridge reads it.
pub(crate) fn parse(document: Value) -> Project {
    let Value::Object(map) = document else { unreachable!() };
    bridge_project::parse(&ProjectBlob(map)).expect("project").project
}

/// The fixture's image source, which shows [`IMAGE_ASSET`].
pub(crate) const IMAGE_SOURCE: &str = "00000000-0000-4000-8000-000000000009";
/// The fixture's image asset.
pub(crate) const IMAGE_ASSET: &str = "00000000-0000-4000-8000-000000000003";

/// An `image` element showing the fixture's image source.
pub(crate) fn picture(id: u32, [x, y, width, height]: [f64; 4], fit: &str, radius: f64, smoothing: bool) -> Value {
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": format!("Picture {id}"),
        "parentGroupId": null,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "image",
        "sourceId": IMAGE_SOURCE,
        "settings": { "fitMode": fit, "cornerRadius": radius, "maskSourceId": null, "smoothing": smoothing }
    })
}

/// Points the fixture's image asset at `sha256` with this pixel size.
pub(crate) fn set_image_asset(document: &mut Value, sha256: &str, width: u32, height: u32) {
    let assets = document["project"]["assets"].as_array_mut().expect("assets");
    let asset = assets
        .iter_mut()
        .find(|asset| asset["id"] == IMAGE_ASSET)
        .expect("image asset");
    asset["metadata"] = json!({ "mimeType": "image/png", "width": width, "height": height, "sha256": sha256 });
}

/// Writes `pixels` (RGBA rows) as a PNG named by its SHA-256 into `dir`. Returns the digest.
pub(crate) fn store_png(dir: &std::path::Path, width: u32, height: u32, pixels: &[u8]) -> String {
    let mut png = Vec::new();
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut png),
        pixels,
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )
    .expect("png");
    store(dir, &png)
}

/// Writes a GIF of `frames` (RGBA rows, `width` by `height` each) named by its SHA-256 into
/// `dir`. Returns the digest.
pub(crate) fn store_gif(dir: &std::path::Path, width: u32, height: u32, frames: &[&[u8]]) -> String {
    let mut gif = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
        for pixels in frames {
            let frame = image::RgbaImage::from_raw(width, height, pixels.to_vec()).expect("frame size");
            encoder.encode_frame(image::Frame::new(frame)).expect("gif frame");
        }
    }
    store(dir, &gif)
}

pub(crate) fn store(dir: &std::path::Path, bytes: &[u8]) -> String {
    let digest = sha2::Sha256::digest(bytes).iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    });
    std::fs::write(dir.join(&digest), bytes).expect("write file");
    digest
}

/// One scene with these parts.
pub(crate) fn project(background: Value, elements: Vec<Value>, groups: &[Value]) -> Project {
    project_with(vec![scene(2, background, elements, groups)])
}

pub(crate) fn gpu() -> Option<Gpu> {
    match Gpu::new() {
        Ok(gpu) => Some(gpu),
        Err(error) if std::env::var_os("BRIDGE_REQUIRE_GPU").is_none() => {
            #[expect(clippy::print_stderr, reason = "tells why the test did nothing")]
            {
                eprintln!("skipping: {error}");
            }
            None
        }
        Err(error) => panic!("BRIDGE_REQUIRE_GPU is set: {error}"),
    }
}

#[track_caller]
pub(crate) fn assert_pixel(frame: &Frame, x: u32, y: u32, want: [u8; 4]) {
    let got = frame.pixel(x, y);
    let off = got
        .iter()
        .zip(want)
        .map(|(got, want)| got.abs_diff(want))
        .max()
        .unwrap_or(0);
    assert!(off <= 2, "pixel ({x}, {y}) is {got:?}, want {want:?}");
}
