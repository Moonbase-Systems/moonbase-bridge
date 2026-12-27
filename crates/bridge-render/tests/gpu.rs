//! Program Output pixels: shapes, background, blend modes, opacity, and groups.
//!
//! Probes read single pixels at points well inside or outside an outline, so they hold on any
//! adapter. Without a GPU adapter (no lavapipe or WARP) the tests skip with a message, unless
//! `BRIDGE_REQUIRE_GPU` is set, as in CI.

mod common;

use bridge_project::Project;
use bridge_render::{Compositor, Frame, MetadataSizes, Size, layout};
use common::{HEIGHT, WIDTH, assert_pixel, gpu, project, shape, transform};
use serde_json::json;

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

#[test]
fn preview_is_a_smaller_copy_of_the_frame() {
    let Some(gpu) = gpu() else { return };
    let size = Size::new(WIDTH, HEIGHT);
    let mut compositor = Compositor::new(gpu, size);
    let project = project(json!({ "kind": "color", "color": "#ff0000" }), vec![], &[]);
    let list = layout(&project, &project.scenes[0], size, &MetadataSizes);
    compositor.request_preview(40);
    let _ = compositor.render(&list).expect("frame");
    let preview = compositor.take_preview().or_else(|| {
        let _ = compositor.render(&list).expect("frame");
        compositor.take_preview()
    });
    let preview = preview.expect("preview");
    assert_eq!((preview.width, preview.height), (40, 20));
    assert_pixel(&preview, 4, 4, [255, 0, 0, 255]);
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
fn a_sharp_box_covers_its_corner_pixels_whole() {
    // Hardware takes one derivative for each 2x2 block of pixels, so a corner is checked on an
    // even and on an odd column and row.
    for [left, top, width, height] in [[20, 20, 41, 31], [21, 21, 40, 30], [20, 21, 40, 31], [21, 20, 41, 30]] {
        let rect = shape(10, [left, top, width, height].map(f64::from), &json!({}));
        let Some(frame) = render(&project(json!({ "kind": "none" }), vec![rect], &[])) else {
            return;
        };
        for x in [left, left + width - 1] {
            for y in [top, top + height - 1] {
                assert_pixel(&frame, x, y, [0, 0, 255, 255]);
            }
        }
    }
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
