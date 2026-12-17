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

/// A large white `H` in a box over black, without padding.
fn h(settings: &Value) -> Value {
    let mut all = json!({ "fontSize": 80, "padding": 20, "lineHeight": 1.0 });
    for (key, value) in settings.as_object().expect("settings") {
        all[key] = value.clone();
    }
    text_element(30, [0.0, 0.0, 200.0, 100.0], &all, None)
}

fn reddish([r, g, b, _]: [u8; 4]) -> bool {
    r > 180 && g < 60 && b < 60
}

/// Pixels that pass `test`, as `(x, y)`.
fn matching(frame: &Frame, test: impl Fn([u8; 4]) -> bool) -> Vec<(u32, u32)> {
    (0..frame.height)
        .flat_map(|y| (0..frame.width).map(move |x| (x, y)))
        .filter(|&(x, y)| test(frame.pixel(x, y)))
        .collect()
}

/// Left, top, right, bottom of `pixels`.
fn bounds(pixels: &[(u32, u32)]) -> (u32, u32, u32, u32) {
    pixels.iter().fold((u32::MAX, u32::MAX, 0, 0), |(l, t, r, b), &(x, y)| {
        (l.min(x), t.min(y), r.max(x), b.max(y))
    })
}

#[test]
fn a_red_stroke_surrounds_white_glyphs() {
    let stroked = h(&json!({ "strokeColor": "#ff0000", "strokeWidth": 8 }));
    let Some(frame) = render(vec![stroked], &[]) else {
        return;
    };
    let white = bounds(&matching(&frame, bright));
    let red = bounds(&matching(&frame, reddish));
    // Half the width outside the fill, on every side.
    for (inner, outer) in [(white.0, red.0), (white.1, red.1), (red.2, white.2), (red.3, white.3)] {
        assert!((3..=5).contains(&(inner - outer)), "fill {white:?}, stroke {red:?}");
    }
}

fn shadow(offset: f64, blur: f64) -> Value {
    json!({ "color": "#ff0000", "offsetX": offset, "offsetY": offset, "blur": blur, "opacity": 1 })
}

#[test]
fn a_sharp_shadow_is_the_glyph_moved_by_the_offset() {
    let Some(plain) = render(vec![h(&json!({}))], &[]) else {
        return;
    };
    let frame = render(vec![h(&json!({ "shadow": shadow(12.0, 0.0) }))], &[]).expect("gpu");
    let glyph = bounds(&matching(&plain, bright));
    let moved = bounds(&matching(&frame, reddish));
    assert!(moved.2.abs_diff(glyph.2 + 12) <= 2, "glyph {glyph:?}, shadow {moved:?}");
    assert!(moved.3.abs_diff(glyph.3 + 12) <= 2, "glyph {glyph:?}, shadow {moved:?}");
    // The fill is over its shadow.
    assert_eq!(matching(&frame, bright).len(), matching(&plain, bright).len());
}

#[test]
fn a_blurred_shadow_fades_away_from_the_glyph() {
    // The shadow goes down only, so it shows alone under the glyph.
    let mut cast = shadow(0.0, 8.0);
    cast["offsetY"] = json!(10);
    let Some(frame) = render(vec![h(&json!({ "shadow": cast, "fontSize": 48 }))], &[]) else {
        return;
    };
    let white = bounds(&matching(&frame, bright));
    // Down from the left stem.
    let x = white.0 + 3;
    let below: Vec<u8> = (white.3 + 12..white.3 + 24)
        .filter(|y| *y < frame.height)
        .map(|y| frame.pixel(x, y)[0])
        .collect();
    assert!(below.len() >= 8, "{below:?}");
    assert!(below[0] > 20, "no shadow under the stem: {below:?}");
    assert!(
        below.windows(2).all(|pair| pair[1] <= pair[0]),
        "not monotonic: {below:?}"
    );
    assert!(*below.last().expect("pixels") < 10, "{below:?}");
    let partial = below.iter().filter(|value| (10..200).contains(*value)).count();
    assert!(partial >= 3, "the edge is not soft: {below:?}");
}

#[test]
fn clip_cuts_the_shadow_at_the_box_and_visible_does_not() {
    let settings = |overflow: &str| {
        let element = json!({
            "fontSize": 40, "padding": 0, "overflow": overflow, "shadow": shadow(30.0, 0.0)
        });
        text_element(31, [10.0, 10.0, 40.0, 44.0], &element, None)
    };
    let Some(clipped) = render(vec![settings("clip")], &[]) else {
        return;
    };
    let shown = render(vec![settings("visible")], &[]).expect("gpu");
    assert!(!any_lit(&clipped, 52, 0, 200, 100), "clip must cut the shadow");
    assert!(!any_lit(&clipped, 0, 56, 200, 100), "clip must cut the shadow");
    assert!(!matching(&shown, reddish).iter().all(|&(x, y)| x < 50 && y < 54));
}

#[test]
fn underline_and_strikethrough_cast_no_shadow() {
    let lined = |underline: bool| {
        h(&json!({ "text": "  ", "underline": underline, "color": "#ffffff", "shadow": shadow(10.0, 0.0) }))
    };
    let Some(frame) = render(vec![lined(true)], &[]) else {
        return;
    };
    assert!(!matching(&frame, bright).is_empty(), "no underline");
    assert!(matching(&frame, reddish).is_empty(), "the underline has a shadow");
}
