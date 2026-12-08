//! Program Output pixels: shapes, background, blend modes, opacity, and groups.
//!
//! Probes read single pixels at points well inside or outside an outline, so they hold on any
//! adapter. Without a GPU adapter (no lavapipe or WARP) the tests skip with a message, unless
//! `BRIDGE_REQUIRE_GPU` is set, as in CI.

use bridge_contract::ProjectBlob;
use bridge_project::Project;
use bridge_render::{Compositor, Frame, Gpu, MetadataSizes, Size, layout};
use serde_json::{Value, json};

const WIDTH: f64 = 200.0;
const HEIGHT: f64 = 100.0;

fn transform(x: f64, y: f64, width: f64, height: f64) -> Value {
    json!({
        "x": x, "y": y, "width": width, "height": height,
        "scaleX": 1, "scaleY": 1, "rotation": 0, "anchorX": 0.5, "anchorY": 0.5,
        "flipX": false, "flipY": false, "keepAspectRatio": false
    })
}

/// A shape element; `settings` overrides the defaults of a blue rectangle.
fn shape(id: u32, [x, y, width, height]: [f64; 4], settings: &Value) -> Value {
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

/// The Studio fixture with every element type, reduced to one scene and a small frame.
fn project(background: Value, elements: Vec<Value>, groups: &[Value]) -> Project {
    let mut document: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/elements-all.json"
    ))
    .expect("json");
    let project = &mut document["project"];
    project["settings"]["outputProfile"]["width"] = json!(WIDTH);
    project["settings"]["outputProfile"]["height"] = json!(HEIGHT);
    let shape_source = project["sources"]
        .as_array()
        .and_then(|sources| sources.iter().find(|source| source["type"] == "shape"))
        .expect("shape source")["id"]
        .clone();
    let elements = elements
        .into_iter()
        .map(|mut element| {
            element["sourceId"] = shape_source.clone();
            element
        })
        .collect::<Vec<_>>();
    let scene = &mut project["scenes"][0];
    scene["background"] = background;
    scene["elements"] = json!(elements);
    scene["groups"] = json!(groups);
    project["scenes"] = json!([scene.clone()]);
    let Value::Object(map) = document else { unreachable!() };
    bridge_project::parse(&ProjectBlob(map)).expect("project").project
}

fn gpu() -> Option<Gpu> {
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

fn render(project: &Project) -> Option<Frame> {
    let size = Size::new(WIDTH, HEIGHT);
    let mut compositor = Compositor::new(gpu()?, size);
    let scene = &project.scenes[0];
    Some(
        compositor
            .render(&layout(project, scene, size, &MetadataSizes))
            .expect("frame"),
    )
}

#[track_caller]
fn assert_pixel(frame: &Frame, x: u32, y: u32, want: [u8; 4]) {
    let got = frame.pixel(x, y);
    let off = got
        .iter()
        .zip(want)
        .map(|(got, want)| got.abs_diff(want))
        .max()
        .unwrap_or(0);
    assert!(off <= 2, "pixel ({x}, {y}) is {got:?}, want {want:?}");
}

#[test]
fn empty_scene_is_opaque_black() {
    let Some(frame) = render(&project(json!({ "kind": "none" }), vec![], &[])) else {
        return;
    };
    assert_eq!((frame.width, frame.height), (200, 100));
    assert_pixel(&frame, 0, 0, [0, 0, 0, 255]);
    assert_pixel(&frame, 199, 99, [0, 0, 0, 255]);
}

#[test]
fn background_color_and_rectangle() {
    let rect = shape(10, [20.0, 20.0, 60.0, 40.0], &json!({}));
    let Some(frame) = render(&project(
        json!({ "kind": "color", "color": "#ff0000" }),
        vec![rect],
        &[],
    )) else {
        return;
    };
    assert_pixel(&frame, 5, 5, [255, 0, 0, 255]);
    assert_pixel(&frame, 50, 40, [0, 0, 255, 255]);
    assert_pixel(&frame, 21, 21, [0, 0, 255, 255]);
    assert_pixel(&frame, 18, 40, [255, 0, 0, 255]);
    assert_pixel(&frame, 82, 40, [255, 0, 0, 255]);
}

#[test]
fn ellipse_triangle_and_rounded_corner() {
    let ellipse = shape(10, [0.0, 0.0, 100.0, 100.0], &json!({ "shapeType": "ellipse" }));
    let triangle = shape(
        11,
        [100.0, 0.0, 100.0, 100.0],
        &json!({ "shapeType": "triangle", "fillColor": "#00ff00" }),
    );
    let Some(frame) = render(&project(json!({ "kind": "none" }), vec![ellipse, triangle], &[])) else {
        return;
    };
    // Ellipse: center filled, box corner empty.
    assert_pixel(&frame, 50, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 50, 3, [0, 0, 255, 255]);
    assert_pixel(&frame, 8, 8, [0, 0, 0, 255]);
    // Triangle (w/2, 0), (w, h), (0, h): apex at the top, base at the bottom.
    assert_pixel(&frame, 150, 90, [0, 255, 0, 255]);
    assert_pixel(&frame, 150, 5, [0, 255, 0, 255]);
    assert_pixel(&frame, 110, 10, [0, 0, 0, 255]);
    assert_pixel(&frame, 190, 10, [0, 0, 0, 255]);

    let rounded = shape(10, [0.0, 0.0, 100.0, 100.0], &json!({ "cornerRadius": 30 }));
    let Some(frame) = render(&project(json!({ "kind": "none" }), vec![rounded], &[])) else {
        return;
    };
    assert_pixel(&frame, 2, 2, [0, 0, 0, 255]);
    assert_pixel(&frame, 50, 1, [0, 0, 255, 255]);
    assert_pixel(&frame, 12, 12, [0, 0, 255, 255]);
}

#[test]
fn stroke_is_centered_on_the_outline() {
    let rect = shape(
        10,
        [50.0, 25.0, 100.0, 50.0],
        &json!({ "fillColor": "#0000ff", "strokeColor": "#ffffff", "strokeWidth": 10 }),
    );
    let Some(frame) = render(&project(json!({ "kind": "none" }), vec![rect], &[])) else {
        return;
    };
    // Outline at x = 50: the stroke covers 45..55.
    assert_pixel(&frame, 46, 50, [255, 255, 255, 255]);
    assert_pixel(&frame, 53, 50, [255, 255, 255, 255]);
    assert_pixel(&frame, 60, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 42, 50, [0, 0, 0, 255]);
}

#[test]
fn linear_and_radial_gradients() {
    let stops = json!([{ "offset": 0, "color": "#000000" }, { "offset": 1, "color": "#ffffff" }]);
    let linear = shape(
        10,
        [0.0, 0.0, 100.0, 100.0],
        &json!({ "gradient": { "type": "linear", "angle": 0, "stops": stops } }),
    );
    let radial = shape(
        11,
        [100.0, 0.0, 100.0, 100.0],
        &json!({ "gradient": { "type": "radial", "angle": 0, "stops": stops } }),
    );
    let Some(frame) = render(&project(
        json!({ "kind": "color", "color": "#ff0000" }),
        vec![linear, radial],
        &[],
    )) else {
        return;
    };
    // 0° runs left to right; the pixel center at x + 0.5 sets t.
    assert_pixel(&frame, 0, 50, [1, 1, 1, 255]);
    assert_pixel(&frame, 49, 50, [126, 126, 126, 255]);
    assert_pixel(&frame, 99, 50, [254, 254, 254, 255]);
    // Radial: black in the middle (the pixel center is 0.7 px off it), white at the edge midpoints and beyond.
    assert_pixel(&frame, 150, 50, [4, 4, 4, 255]);
    assert_pixel(&frame, 101, 50, [247, 247, 247, 255]);
    assert_pixel(&frame, 101, 1, [255, 255, 255, 255]);
}

#[test]
fn opacity_and_blend_modes() {
    let mut half = shape(10, [0.0, 0.0, 50.0, 100.0], &json!({ "fillColor": "#ffffff" }));
    half["appearance"]["opacity"] = json!(0.5);
    let mut add = shape(11, [50.0, 0.0, 50.0, 100.0], &json!({ "fillColor": "#404040" }));
    add["appearance"]["blendMode"] = json!("add");
    let mut multiply = shape(12, [100.0, 0.0, 50.0, 100.0], &json!({ "fillColor": "#808080" }));
    multiply["appearance"]["blendMode"] = json!("multiply");
    let mut screen = shape(13, [150.0, 0.0, 50.0, 100.0], &json!({ "fillColor": "#808080" }));
    screen["appearance"]["blendMode"] = json!("screen");
    let background = json!({ "kind": "color", "color": "#804020" });
    let Some(frame) = render(&project(background, vec![half, add, multiply, screen], &[])) else {
        return;
    };
    // Background (128, 64, 32).
    assert_pixel(&frame, 25, 50, [192, 160, 144, 255]);
    assert_pixel(&frame, 75, 50, [192, 128, 96, 255]);
    assert_pixel(&frame, 125, 50, [64, 32, 16, 255]);
    assert_pixel(&frame, 175, 50, [192, 160, 144, 255]);
}

#[test]
fn group_moves_and_fades_its_members() {
    let mut member = shape(10, [0.0, 0.0, 40.0, 40.0], &json!({ "fillColor": "#ffffff" }));
    member["parentGroupId"] = json!("00000000-0000-4000-8000-000000000050");
    let group = json!({
        "id": "00000000-0000-4000-8000-000000000050",
        "name": "Group",
        "type": "group",
        "elementIds": [member["id"]],
        "transform": transform(100.0, 50.0, 200.0, 100.0),
        "appearance": { "opacity": 0.5 }
    });
    let Some(frame) = render(&project(json!({ "kind": "none" }), vec![member], &[group])) else {
        return;
    };
    assert_pixel(&frame, 120, 70, [128, 128, 128, 255]);
    assert_pixel(&frame, 20, 20, [0, 0, 0, 255]);
}

#[test]
fn rows_without_256_byte_alignment_read_back_unpadded() {
    // 1366 px is 5464 B per row; the GPU copy pads it to 5632 B. The rectangle runs past the
    // bottom-right corner, so the last pixel is fully inside it.
    let rect = shape(10, [1300.0, 700.0, 100.0, 100.0], &json!({ "fillColor": "#00ff00" }));
    let project = project(json!({ "kind": "color", "color": "#ff0000" }), vec![rect], &[]);
    let size = Size::new(1366.0, 768.0);
    let Some(gpu) = gpu() else { return };
    let mut compositor = Compositor::new(gpu, size);
    let frame = compositor
        .render(&layout(&project, &project.scenes[0], size, &MetadataSizes))
        .expect("frame");
    assert_eq!(frame.data.len(), 1366 * 768 * 4);
    assert_pixel(&frame, 1365, 0, [255, 0, 0, 255]);
    assert_pixel(&frame, 0, 1, [255, 0, 0, 255]);
    assert_pixel(&frame, 1365, 767, [0, 255, 0, 255]);
    assert_pixel(&frame, 1299, 767, [255, 0, 0, 255]);
}
