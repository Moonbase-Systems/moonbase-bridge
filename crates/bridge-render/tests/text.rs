//! Text: glyphs, background, alignment, underline, overflow, and group opacity.

mod common;

use bridge_render::{Compositor, Frame, MetadataSizes, Size, layout};
use common::{HEIGHT, WIDTH, gpu, project, transform};
use serde_json::{Value, json};

const TEXT_SOURCE: &str = "00000000-0000-4000-8000-000000000013";

fn text_element(id: u32, [x, y, width, height]: [f64; 4], settings: &Value, parent: Option<&str>) -> Value {
    let mut all = json!({
        "text": "H",
        "fontFamily": "Roboto",
        "fontSize": 48,
        "fontWeight": 400,
        "fontStyle": "normal",
        "color": "#ffffff",
        "textAlign": "left",
        "verticalAlign": "top",
        "lineHeight": 1.2,
        "letterSpacing": 0,
        "wrap": true,
        "overflow": "clip",
        "maxLines": null,
        "backgroundColor": null,
        "backgroundOpacity": 0,
        "padding": 8,
        "strokeColor": null,
        "strokeWidth": 0,
        "shadow": null,
        "underline": false,
        "strikethrough": false,
        "sizing": "fixed"
    });
    for (key, value) in settings.as_object().expect("settings") {
        all[key] = value.clone();
    }
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": format!("Text {id}"),
        "parentGroupId": parent,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "text",
        "sourceId": TEXT_SOURCE,
        "settings": all
    })
}

fn render(elements: Vec<Value>, groups: &[Value]) -> Option<Frame> {
    let gpu = gpu()?;
    let mut compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let document = project(json!({ "kind": "none" }), elements, groups);
    let list = layout(&document, &document.scenes[0], Size::new(WIDTH, HEIGHT), &MetadataSizes);
    Some(compositor.render(&list).expect("frame"))
}

fn bright(pixel: [u8; 4]) -> bool {
    pixel[0] > 200 && pixel[1] > 200 && pixel[2] > 200
}

fn ink_bottom(frame: &Frame, x0: u32, y0: u32, x1: u32, y1: u32) -> Option<u32> {
    let mut bottom = None;
    for y in y0..y1 {
        for x in x0..x1 {
            if bright(frame.pixel(x, y)) {
                bottom = Some(y);
            }
        }
    }
    bottom
}

fn any_lit(frame: &Frame, x0: u32, y0: u32, x1: u32, y1: u32) -> bool {
    (y0..y1).any(|y| (x0..x1).any(|x| frame.pixel(x, y) != [0, 0, 0, 255]))
}

#[test]
fn glyphs_sit_on_a_background_inside_the_padding() {
    let element = text_element(
        20,
        [20.0, 16.0, 160.0, 70.0],
        &json!({ "backgroundColor": "#ff0000", "backgroundOpacity": 1, "padding": 12, "fontSize": 40 }),
        None,
    );
    let Some(frame) = render(vec![element], &[]) else {
        return;
    };
    assert_eq!(frame.pixel(22, 18), [255, 0, 0, 255]);
    assert!(
        ink_bottom(&frame, 20, 16, 180, 86).is_some(),
        "white glyphs should land inside the box"
    );
}

#[test]
fn right_bottom_alignment_keeps_the_top_left_empty() {
    let element = text_element(
        21,
        [20.0, 10.0, 160.0, 80.0],
        &json!({
            "textAlign": "right",
            "verticalAlign": "bottom",
            "padding": 6,
            "fontSize": 36,
            "backgroundColor": null
        }),
        None,
    );
    let Some(frame) = render(vec![element], &[]) else {
        return;
    };
    assert_eq!(frame.pixel(22, 12), [0, 0, 0, 255]);
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0;
    let mut max_y = 0;
    let mut hits = 0u32;
    for y in 10..90 {
        for x in 20..180 {
            if bright(frame.pixel(x, y)) {
                hits += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    assert!(hits > 10, "expected a glyph, found {hits} bright pixels");
    let center_x = min_x.midpoint(max_x);
    let center_y = min_y.midpoint(max_y);
    assert!(center_x > 100, "glyph center x {center_x} should sit in the right half");
    assert!(center_y > 50, "glyph center y {center_y} should sit in the bottom half");
}

#[test]
fn underline_extends_below_the_glyph() {
    let plain = text_element(
        22,
        [10.0, 10.0, 120.0, 80.0],
        &json!({ "padding": 4, "fontSize": 48, "underline": false }),
        None,
    );
    let lined = text_element(
        22,
        [10.0, 10.0, 120.0, 80.0],
        &json!({ "padding": 4, "fontSize": 48, "underline": true }),
        None,
    );
    let Some(without) = render(vec![plain], &[]) else {
        return;
    };
    let Some(with) = render(vec![lined], &[]) else { return };
    let plain_bottom = ink_bottom(&without, 10, 10, 130, 90).expect("glyph");
    let lined_bottom = ink_bottom(&with, 10, 10, 130, 90).expect("underlined glyph");
    assert!(
        lined_bottom > plain_bottom,
        "underline bottom {lined_bottom} should pass the glyph bottom {plain_bottom}"
    );
}

#[test]
fn clip_keeps_overflow_inside_the_box_and_visible_does_not() {
    let settings = json!({
        "text": "MMMMMMMMMM",
        "fontSize": 40,
        "wrap": false,
        "padding": 0,
        "textAlign": "left",
        "verticalAlign": "top"
    });
    let mut clip = settings.clone();
    clip["overflow"] = json!("clip");
    let mut visible = settings;
    visible["overflow"] = json!("visible");
    let Some(clipped) = render(vec![text_element(23, [8.0, 24.0, 40.0, 50.0], &clip, None)], &[]) else {
        return;
    };
    let Some(shown) = render(vec![text_element(23, [8.0, 24.0, 40.0, 50.0], &visible, None)], &[]) else {
        return;
    };
    assert!(!any_lit(&clipped, 60, 24, 140, 74), "clip must not paint past the box");
    assert!(any_lit(&shown, 60, 24, 140, 74), "visible text runs past the box");
}

#[test]
fn a_group_opacity_dims_the_background() {
    let element_id = "00000000-0000-4000-8000-000000000024";
    let group_id = "00000000-0000-4000-8000-000000000099";
    let element = text_element(
        24,
        [20.0, 16.0, 160.0, 70.0],
        &json!({ "backgroundColor": "#ff0000", "backgroundOpacity": 1, "padding": 12, "text": "" }),
        Some(group_id),
    );
    let group = json!({
        "id": group_id,
        "name": "Group",
        "type": "group",
        "elementIds": [element_id],
        "transform": {
            "x": 0, "y": 0, "width": 1, "height": 1,
            "scaleX": 1, "scaleY": 1, "rotation": 0, "anchorX": 0, "anchorY": 0,
            "flipX": false, "flipY": false, "keepAspectRatio": false
        },
        "appearance": { "opacity": 0.5 }
    });
    let Some(frame) = render(vec![element], &[group]) else {
        return;
    };
    let pixel = frame.pixel(30, 24);
    assert!(
        (100..160).contains(&pixel[0]) && pixel[1] < 8 && pixel[2] < 8 && pixel[3] == 255,
        "half-opacity red over black is {pixel:?}"
    );
}
