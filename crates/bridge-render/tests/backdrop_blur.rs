//! `backdrop-blur` (`docs/element-effects.md`): the frame under the box of an element, blurred.
//!
//! Frames are 64x64: black with a white right part, so there is one sharp vertical edge. The
//! blur of such a frame is the same in every row, and `reference_axis` writes it out. Without a
//! GPU adapter the pixel tests skip, as in `gpu.rs`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "pixel arithmetic on small numbers"
)]

mod common;
mod effect_common;

use bridge_render::{Compositor, Frame, MetadataSizes, Mix, layout};
use common::{gpu, parse, shape, transform};
use effect_common::{SIDE, document, draw, effect, reference_axis, size};
use serde_json::{Value, json};

/// Standard deviation of Pixi's blur per unit of strength.
const SIGMA_PER_STRENGTH: f64 = 1.292_29;
/// The first white column.
const EDGE: u32 = 32;

/// The columns of the frame: black, then white from `edge` on.
fn columns(edge: u32) -> Vec<f64> {
    (0..SIDE).map(|x| f64::from(u8::from(x >= edge))).collect()
}

fn blurred(row: Vec<f64>, radius: f64) -> Vec<f64> {
    reference_axis(row, radius / SIGMA_PER_STRENGTH)
}

/// White from `edge` to the right side, over all the height.
fn white_from(edge: u32) -> Value {
    let x = f64::from(edge);
    shape(
        1,
        [x, 0.0, f64::from(SIDE) - x, f64::from(SIDE)],
        &json!({ "fillColor": "#ffffff" }),
    )
}

fn backdrop(radius: f64) -> Value {
    effect(21, true, "backdrop-blur", &json!({ "radius": radius }))
}

/// A shape that draws nothing itself, with a `backdrop-blur`.
fn glass(id: u32, rect: [f64; 4], radius: f64) -> Value {
    let mut element = shape(id, rect, &json!({ "fillColor": null }));
    element["effects"] = json!([backdrop(radius)]);
    element
}

fn render_on(compositor: &mut Compositor, elements: Vec<Value>, groups: &[Value]) -> Frame {
    let mut document = document(elements, json!({ "kind": "none" }));
    document["project"]["scenes"][0]["groups"] = json!(groups);
    draw(compositor, &parse(document))
}

fn render(elements: Vec<Value>) -> Option<Frame> {
    let mut compositor = Compositor::new(gpu()?, size());
    Some(render_on(&mut compositor, elements, &[]))
}

/// The gray of `frame` against `want(x, y)`, 3/255 apart at most.
#[track_caller]
fn assert_grays(frame: &Frame, what: &str, want: impl Fn(u32, u32) -> Option<f64>) {
    let mut checked = 0;
    for y in 0..frame.height {
        for x in 0..frame.width {
            let Some(want) = want(x, y) else { continue };
            let [r, g, b, a] = frame.pixel(x, y);
            let off = (f64::from(r) - 255.0 * want).abs();
            assert!(
                off <= 3.0 && r == g && g == b && a == 255,
                "{what}: ({x}, {y}) is {:?}, want {:.1}",
                [r, g, b, a],
                255.0 * want
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "{what}: nothing checked");
}

fn inside(x: u32, y: u32, [left, top, width, height]: [u32; 4]) -> bool {
    (left..left + width).contains(&x) && (top..top + height).contains(&y)
}

#[test]
fn the_frame_under_the_box_gets_the_gaussian_profile_and_the_rest_stays() {
    for radius in [2.0, 6.0, 40.0] {
        let Some(frame) = render(vec![white_from(EDGE), glass(2, [24.0, 20.0, 16.0, 24.0], radius)]) else {
            return;
        };
        let soft = blurred(columns(EDGE), radius);
        let sharp = columns(EDGE);
        assert_grays(&frame, &format!("radius {radius}"), |x, y| {
            let column = x as usize;
            Some(if inside(x, y, [24, 20, 16, 24]) {
                soft[column]
            } else {
                sharp[column]
            })
        });
    }
}

#[test]
fn a_horizontal_edge_is_blurred_along_the_other_axis() {
    let below = shape(1, [0.0, 32.0, 64.0, 32.0], &json!({ "fillColor": "#ffffff" }));
    let Some(frame) = render(vec![below, glass(2, [20.0, 24.0, 24.0, 16.0], 5.0)]) else {
        return;
    };
    let soft = blurred(columns(EDGE), 5.0);
    assert_grays(&frame, "horizontal edge", |x, y| {
        inside(x, y, [20, 24, 24, 16]).then(|| soft[y as usize])
    });
}

#[test]
fn a_radius_of_zero_changes_nothing() {
    let project = parse(document(
        vec![glass(2, [24.0, 20.0, 16.0, 24.0], 0.0)],
        json!({ "kind": "none" }),
    ));
    let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
    assert!(!list.items[0].effects.any());
    let Some(frame) = render(vec![white_from(EDGE), glass(2, [24.0, 20.0, 16.0, 24.0], 0.0)]) else {
        return;
    };
    let sharp = columns(EDGE);
    assert_grays(&frame, "radius 0", |x, _| Some(sharp[x as usize]));
}

#[test]
fn the_opacity_of_the_element_and_its_group_mix_the_blur_in() {
    let (soft, sharp) = (blurred(columns(EDGE), 6.0), columns(EDGE));
    let half =
        |x: u32, y: u32| inside(x, y, [24, 20, 16, 24]).then(|| f64::midpoint(soft[x as usize], sharp[x as usize]));
    let mut element = glass(2, [24.0, 20.0, 16.0, 24.0], 6.0);
    element["appearance"]["opacity"] = json!(0.5);
    let Some(mut compositor) = gpu().map(|gpu| Compositor::new(gpu, size())) else {
        return;
    };
    let frame = render_on(&mut compositor, vec![white_from(EDGE), element], &[]);
    assert_grays(&frame, "element opacity", half);

    let mut member = glass(2, [24.0, 20.0, 16.0, 24.0], 6.0);
    let group = "00000000-0000-4000-8000-000000000050";
    member["parentGroupId"] = json!(group);
    let group = json!({
        "id": group, "name": "Group", "type": "group", "elementIds": [member["id"]],
        "transform": transform(0.0, 0.0, 64.0, 64.0), "appearance": { "opacity": 0.5 }
    });
    let frame = render_on(&mut compositor, vec![white_from(EDGE), member], &[group]);
    assert_grays(&frame, "group opacity", half);
}

#[test]
fn rounded_corners_keep_the_frame() {
    let mut element = glass(2, [22.0, 22.0, 20.0, 20.0], 8.0);
    element["settings"]["cornerRadius"] = json!(10);
    let Some(frame) = render(vec![white_from(EDGE), element]) else {
        return;
    };
    let (soft, sharp) = (blurred(columns(EDGE), 8.0), columns(EDGE));
    // The box is a circle of radius 10 around (32, 32).
    assert_grays(&frame, "circle", |x, y| {
        let d = (f64::from(x) + 0.5 - 32.0).hypot(f64::from(y) + 0.5 - 32.0);
        if d < 9.0 {
            Some(soft[x as usize])
        } else {
            (d > 11.0).then(|| sharp[x as usize])
        }
    });
}

#[test]
fn a_rotated_box_blurs_its_own_shape() {
    let mut element = glass(2, [22.0, 22.0, 20.0, 20.0], 8.0);
    element["transform"]["rotation"] = json!(45);
    let Some(frame) = render(vec![white_from(EDGE), element]) else {
        return;
    };
    let (soft, sharp) = (blurred(columns(EDGE), 8.0), columns(EDGE));
    // A diamond around (32, 32): |dx| + |dy| below half the diagonal.
    let reach = 10.0 * 2f64.sqrt();
    assert_grays(&frame, "diamond", |x, y| {
        let d = (f64::from(x) + 0.5 - 32.0).abs() + (f64::from(y) + 0.5 - 32.0).abs();
        if d < reach - 1.5 {
            Some(soft[x as usize])
        } else {
            (d > reach + 1.5).then(|| sharp[x as usize])
        }
    });
}

#[test]
fn scale_and_flip_size_the_blurred_box() {
    let mut element = glass(2, [27.0, 27.0, 10.0, 10.0], 6.0);
    element["transform"]["scaleX"] = json!(2);
    element["transform"]["scaleY"] = json!(2);
    element["transform"]["flipX"] = json!(true);
    element["transform"]["flipY"] = json!(true);
    let Some(frame) = render(vec![white_from(EDGE), element]) else {
        return;
    };
    let (soft, sharp) = (blurred(columns(EDGE), 6.0), columns(EDGE));
    assert_grays(&frame, "scaled", |x, y| {
        let column = x as usize;
        Some(if inside(x, y, [22, 22, 20, 20]) {
            soft[column]
        } else {
            sharp[column]
        })
    });
}

#[test]
fn the_upper_of_two_boxes_blurs_what_the_lower_one_left() {
    let lower = glass(2, [16.0, 0.0, 32.0, 64.0], 5.0);
    let upper = glass(3, [26.0, 0.0, 30.0, 64.0], 7.0);
    let Some(frame) = render(vec![white_from(EDGE), lower, upper]) else {
        return;
    };
    let mut after_lower = columns(EDGE);
    after_lower[16..48].copy_from_slice(&blurred(columns(EDGE), 5.0)[16..48]);
    let after_upper = blurred(after_lower.clone(), 7.0);
    assert_grays(&frame, "two boxes", |x, _| {
        let column = x as usize;
        Some(if (26..56).contains(&x) {
            after_upper[column]
        } else {
            after_lower[column]
        })
    });
}

#[test]
fn beyond_the_frame_the_edge_pixel_repeats() {
    // A uniform frame stays as it is up to its border.
    for radius in [4.0, 200.0] {
        let Some(frame) = render(vec![white_from(0), glass(2, [0.0, 0.0, 64.0, 64.0], radius)]) else {
            return;
        };
        assert_grays(&frame, "white", |_, _| Some(1.0));
    }
    // An edge next to the border of the frame, and a box that leaves it there.
    let Some(frame) = render(vec![white_from(4), glass(2, [-10.0, 20.0, 20.0, 24.0], 6.0)]) else {
        return;
    };
    let (soft, sharp) = (blurred(columns(4), 6.0), columns(4));
    assert_grays(&frame, "partly outside", |x, y| {
        let column = x as usize;
        Some(if inside(x, y, [0, 20, 10, 24]) {
            soft[column]
        } else {
            sharp[column]
        })
    });
}

#[test]
fn a_box_outside_the_frame_does_nothing() {
    let Some(frame) = render(vec![white_from(EDGE), glass(2, [70.0, 0.0, 20.0, 64.0], 50.0)]) else {
        return;
    };
    let sharp = columns(EDGE);
    assert_grays(&frame, "outside", |x, _| Some(sharp[x as usize]));
}

#[test]
fn the_element_and_its_other_effects_go_over_the_blurred_frame() {
    // Red at half its opacity, turned gray by a color correction, so it needs a layer; and the
    // same without one.
    let gray = 0.2126;
    let correction = effect(
        5,
        true,
        "color-correction",
        &json!({ "brightness": 0, "contrast": 0, "saturation": -1, "hue": 0, "gamma": 1, "temperature": 0 }),
    );
    let soft = blurred(columns(EDGE), 6.0);
    for (effects, color) in [
        (vec![backdrop(6.0), correction.clone()], [gray; 3]),
        (vec![backdrop(6.0)], [1.0, 0.0, 0.0]),
    ] {
        let mut element = shape(2, [24.0, 20.0, 16.0, 24.0], &json!({ "fillColor": "#ff0000" }));
        element["appearance"]["opacity"] = json!(0.5);
        element["effects"] = Value::Array(effects);
        let Some(frame) = render(vec![white_from(EDGE), element]) else {
            return;
        };
        for x in 24..40_u32 {
            // Half the blur, then half the element over that.
            let under = f64::midpoint(columns(EDGE)[x as usize], soft[x as usize]);
            let got = frame.pixel(x, 32);
            for (channel, color) in color.into_iter().enumerate() {
                let want = 255.0 * f64::midpoint(color, under);
                let off = (f64::from(got[channel]) - want).abs();
                assert!(off <= 3.0, "({x}, 32): channel {channel} is {got:?}, want {want:.1}");
            }
        }
    }
}

#[test]
fn a_fade_mixes_two_frames_each_blurred_from_its_own_picture() {
    let Some(mut compositor) = gpu().map(|gpu| Compositor::new(gpu, size())) else {
        return;
    };
    let before = parse(document(vec![white_from(16)], json!({ "kind": "none" })));
    let after = parse(document(
        vec![white_from(EDGE), glass(2, [20.0, 0.0, 24.0, 64.0], 6.0)],
        json!({ "kind": "none" }),
    ));
    draw(&mut compositor, &before);
    let list = layout(&after, &after.scenes[0], size(), &compositor.media_sizes());
    let submitted = compositor
        .submit_mixed(&list, 1, Mix::Capture { held: 0.5 })
        .expect("frame")
        .pop();
    let frame = compositor.flush().expect("flush").or(submitted).expect("a frame");
    let (old, new, soft) = (columns(16), columns(EDGE), blurred(columns(EDGE), 6.0));
    assert_grays(&frame, "fade", |x, _| {
        let column = x as usize;
        let live = if (20..44).contains(&x) {
            soft[column]
        } else {
            new[column]
        };
        Some(f64::midpoint(old[column], live))
    });
}

#[test]
fn the_scene_preview_blurs_too() {
    let Some(mut compositor) = gpu().map(|gpu| Compositor::new(gpu, size())) else {
        return;
    };
    let project = parse(document(
        vec![white_from(EDGE), glass(2, [0.0, 0.0, 64.0, 64.0], 6.0)],
        json!({ "kind": "none" }),
    ));
    compositor.request_scene_preview(SIDE);
    let list = layout(&project, &project.scenes[0], size(), &compositor.media_sizes());
    assert!(compositor.draw_scene_preview(&list, 0));
    compositor.flush().expect("flush");
    let frame = compositor.take_scene_preview().expect("a preview");
    let soft = blurred(columns(EDGE), 6.0);
    assert_grays(&frame, "preview", |x, _| Some(soft[x as usize]));
}
