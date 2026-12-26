//! The effects drawn from the alpha of the finished layer, under it: shadow, glow and outline
//! (`docs/element-effects.md`). The formulas are written out again here.
//!
//! The element is a 20x20 square at (22, 22) of a 64x64 frame, so its alpha is 1 there and 0
//! elsewhere, unless a step before changes it. Without a GPU adapter the pixel tests skip, as in
//! `gpu.rs`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    reason = "pixel arithmetic on small numbers"
)]

mod common;
mod effect_common;

use bridge_render::{AssetDir, Compositor, Frame, MetadataSizes, layout};
use common::{IMAGE_SOURCE, assert_pixel, gpu, parse, picture, set_image_asset, store_png};
use effect_common::{
    SIDE, SQUARE, Sample, document, effect, reference_axis, render, render_loaded, size, square, with_picture,
};
use serde_json::{Value, json};
use tokio::sync::watch;

/// A premultiplied color and its alpha.
type Pm = [f64; 4];

fn shadow(color: &str, [x, y]: [f64; 2], blur: f64, opacity: f64) -> Value {
    effect(
        10,
        true,
        "shadow",
        &json!({ "color": color, "offsetX": x, "offsetY": y, "blur": blur, "opacity": opacity }),
    )
}

fn glow(color: &str, blur: f64, strength: f64, opacity: f64) -> Value {
    effect(
        11,
        true,
        "glow",
        &json!({ "color": color, "blur": blur, "strength": strength, "opacity": opacity }),
    )
}

fn outline(color: &str, width: f64, opacity: f64) -> Value {
    effect(
        12,
        true,
        "outline",
        &json!({ "color": color, "width": width, "opacity": opacity }),
    )
}

/// The alpha of the square, at a whole pixel of the frame.
fn inside(x: i32, y: i32) -> f64 {
    f64::from(u8::from((22..42).contains(&x) && (22..42).contains(&y)))
}

/// `field` between its pixels, whose middles are at halves.
fn bilinear(field: &impl Fn(i32, i32) -> f64, x: f64, y: f64) -> f64 {
    let (x, y) = (x - 0.5, y - 0.5);
    let (left, top) = (x.floor(), y.floor());
    let (tx, ty) = (x - left, y - top);
    let at = |dx: i32, dy: i32| field(left as i32 + dx, top as i32 + dy);
    (at(0, 0) * (1.0 - tx) + at(1, 0) * tx) * (1.0 - ty) + (at(0, 1) * (1.0 - tx) + at(1, 1) * tx) * ty
}

/// The square's alpha after a Gaussian blur of `sigma`, as the text shadow's blur computes it.
fn blurred(sigma: f64) -> impl Fn(i32, i32) -> f64 {
    // The square grown by more than the blur reaches, from x = -18.
    let row = (-18..82).map(|x| inside(x, 30)).collect::<Vec<_>>();
    let row = if sigma > 0.0 {
        // The strength of Pixi's filter for this standard deviation.
        reference_axis(row, sigma / 1.292_29)
    } else {
        row
    };
    let axis = move |x: i32| {
        usize::try_from(x + 18)
            .ok()
            .and_then(|x| row.get(x).copied())
            .unwrap_or(0.0)
    };
    move |x, y| axis(x) * axis(y)
}

/// The largest alpha on the rings of an outline around the pixel.
fn ring(field: &impl Fn(i32, i32) -> f64, x: u32, y: u32, width: f64) -> f64 {
    let (x, y) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
    let mut most: f64 = 0.0;
    for k in 0..16 {
        let (sin, cos) = (std::f64::consts::TAU * f64::from(k) / 16.0).sin_cos();
        for r in [width, width / 2.0] {
            most = most.max(bilinear(field, x + r * cos, y + r * sin));
        }
    }
    most
}

fn painted(color: [f64; 3], alpha: f64) -> Pm {
    [color[0] * alpha, color[1] * alpha, color[2] * alpha, alpha]
}

fn over(top: Pm, under: Pm) -> Pm {
    std::array::from_fn(|i| top[i] + under[i] * (1.0 - top[3]))
}

/// The square as a red picture of `alpha` with these effects, drawn over black and over white.
/// A picture has exact edges, which the antialiasing of a shape does not at the corners.
fn frames(effects: &[Value], alpha: u8, opacity: f64) -> Option<(Frame, Frame)> {
    let mut element = picture(10, SQUARE, "fill", 0.0, false);
    element["effects"] = json!(effects);
    element["appearance"]["opacity"] = json!(opacity);
    let dir = tempfile::tempdir().expect("dir");
    let sha = store_png(dir.path(), 1, 1, &[255, 0, 0, alpha]);
    let mut compositor = Compositor::new(gpu()?, size());
    let (_arrivals, receiver) = watch::channel(0_u64);
    compositor.set_assets(AssetDir {
        dir: dir.path().to_owned(),
        arrivals: receiver,
    });
    let mut over = |color: &str| {
        let mut document = document(vec![element.clone()], json!({ "kind": "color", "color": color }));
        set_image_asset(&mut document, &sha, 1, 1);
        render_loaded(&mut compositor, &parse(document))
    };
    Some((over("#000000"), over("#ffffff")))
}

/// Compares every pixel with `want`, `tolerance` 1/255 apart at most.
#[track_caller]
fn check(frames: Option<(Frame, Frame)>, tolerance: f64, want: impl Fn(u32, u32) -> Pm) {
    let Some((black, white)) = frames else {
        return;
    };
    for y in 0..SIDE {
        for x in 0..SIDE {
            let [r, g, b, a] = want(x, y);
            let straight = if a > 0.0 { [r / a, g / a, b / a] } else { [0.0; 3] };
            Sample::of(&black, &white, x, y).assert_within(tolerance, straight, a, &format!("({x}, {y})"));
        }
    }
}

const RED: [f64; 3] = [1.0, 0.0, 0.0];
const GREEN: [f64; 3] = [0.0, 1.0, 0.0];
const BLUE: [f64; 3] = [0.0, 0.0, 1.0];
const WHITE: [f64; 3] = [1.0, 1.0, 1.0];

/// The alpha of the square at a pixel of the frame.
fn square_at(x: u32, y: u32) -> f64 {
    inside(x.cast_signed(), y.cast_signed())
}

#[test]
fn a_shadow_is_the_alpha_moved_and_colored_under_the_layer() {
    for offset in [[6.0, 4.0], [-9.5, 0.0], [0.0, 12.0]] {
        check(frames(&[shadow("#0000ff", offset, 0.0, 0.5)], 255, 1.0), 2.0, |x, y| {
            let moved = bilinear(&inside, f64::from(x) + 0.5 - offset[0], f64::from(y) + 0.5 - offset[1]);
            over(painted(RED, square_at(x, y)), painted(BLUE, moved * 0.5))
        });
    }
}

#[test]
fn a_blurred_shadow_has_the_blur_of_a_text_shadow() {
    let soft = blurred(3.0);
    check(
        frames(&[shadow("#0000ff", [5.0, 7.0], 3.0, 0.5)], 255, 1.0),
        3.0,
        |x, y| {
            let moved = soft(x.cast_signed() - 5, y.cast_signed() - 7);
            over(painted(RED, square_at(x, y)), painted(BLUE, moved * 0.5))
        },
    );
}

#[test]
fn a_glow_is_the_blurred_alpha_made_stronger() {
    let soft = blurred(4.0);
    for (strength, opacity) in [(1.5, 0.6), (0.5, 1.0)] {
        check(
            frames(&[glow("#00ff00", 4.0, strength, opacity)], 255, 1.0),
            3.0,
            |x, y| {
                let g = (soft(x.cast_signed(), y.cast_signed()) * strength).clamp(0.0, 1.0) * opacity;
                over(painted(RED, square_at(x, y)), painted(GREEN, g))
            },
        );
    }
}

#[test]
fn an_outline_is_the_largest_alpha_on_two_rings() {
    for (width, opacity) in [(3.0, 1.0), (10.0, 0.5), (1.5, 1.0)] {
        check(frames(&[outline("#00ff00", width, opacity)], 255, 1.0), 2.0, |x, y| {
            over(
                painted(RED, square_at(x, y)),
                painted(GREEN, ring(&inside, x, y, width) * opacity),
            )
        });
    }
}

#[test]
fn shadow_glow_and_outline_stack_under_the_layer_and_the_opacity_covers_them_all() {
    let soft = blurred(3.0);
    // The order in the list does not matter.
    let effects = [
        outline("#ffffff", 2.0, 0.5),
        shadow("#0000ff", [8.0, 8.0], 0.0, 0.8),
        glow("#00ff00", 3.0, 1.0, 0.7),
    ];
    // The picture's alpha, 153 of 255.
    let body = |x: i32, y: i32| inside(x, y) * 0.6;
    check(frames(&effects, 153, 0.5), 3.0, |x, y| {
        let (i, j) = (x.cast_signed(), y.cast_signed());
        let mut out = painted(BLUE, body(i - 8, j - 8) * 0.8);
        out = over(painted(GREEN, (soft(i, j) * 0.6).clamp(0.0, 1.0) * 0.7), out);
        out = over(painted(WHITE, ring(&body, x, y, 2.0) * 0.5), out);
        out = over(painted(RED, body(i, j)), out);
        out.map(|v| v * 0.5)
    });
}

#[test]
fn an_outline_follows_the_blurred_alpha_and_the_paddings_add_up() {
    // Pixi's blur of strength 4 spreads 8 pixels; the outline reaches 6 more.
    let row = reference_axis((0..64).map(|x| inside(x, 30)).collect(), 4.0);
    let soft = |x: i32, y: i32| {
        let axis = |v: i32| usize::try_from(v).ok().and_then(|v| row.get(v).copied()).unwrap_or(0.0);
        axis(x) * axis(y)
    };
    let blur = effect(1, true, "blur", &json!({ "radius": 4 }));
    let Some((frame, _)) = frames(&[blur, outline("#00ff00", 6.0, 1.0)], 255, 1.0) else {
        return;
    };
    for (x, y) in [
        (32, 32),
        (22, 32),
        (18, 32),
        (14, 32),
        (12, 32),
        (45, 20),
        (50, 32),
        (60, 60),
    ] {
        let layer = painted(RED, soft(x, y));
        let [r, g, b, _] = over(
            layer,
            painted(GREEN, ring(&soft, x.cast_unsigned(), y.cast_unsigned(), 6.0)),
        )
        .map(|v| (v * 255.0).round() as u8);
        let got = frame.pixel(x.cast_unsigned(), y.cast_unsigned());
        for (got, want) in got.into_iter().zip([r, g, b]) {
            assert!(
                got.abs_diff(want) <= 3,
                "({x}, {y}) is {got}, the reference says {want}"
            );
        }
    }
}

#[test]
fn a_mask_shapes_the_alpha_that_the_edges_are_drawn_from() {
    // White on the left half of the box, black on the right, one texel to a pixel.
    let half: Vec<u8> = (0..20)
        .flat_map(|x| if x < 10 { [255; 4] } else { [0, 0, 0, 255] })
        .collect();
    let mask = effect(
        2,
        true,
        "mask",
        &json!({ "sourceId": IMAGE_SOURCE, "mode": "alpha", "inverted": false }),
    );
    let element = square("#ff0000", vec![mask, outline("#00ff00", 4.0, 1.0)]);
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [20, 1], &half) else {
        return;
    };
    let frame = render_loaded(&mut compositor, &project);
    assert_pixel(&frame, 24, 32, [255, 0, 0, 255]);
    // The outline is around the half that is left, not around the box.
    assert_pixel(&frame, 34, 32, [0, 255, 0, 255]);
    assert_pixel(&frame, 19, 32, [0, 255, 0, 255]);
    assert_pixel(&frame, 44, 32, [0, 0, 0, 255]);
}

#[test]
fn a_feather_and_a_vignette_come_before_the_edges() {
    // The shadow is a copy of the feathered alpha, 24 pixels to the right of nothing else.
    let feather = effect(7, true, "feather", &json!({ "amount": 8 }));
    let vignette = effect(6, true, "vignette", &json!({ "strength": 1, "size": 1, "softness": 1 }));
    let effects = [shadow("#0000ff", [21.0, 0.0], 0.0, 1.0), feather, vignette];
    let smooth = |low: f64, high: f64, x: f64| {
        let t = ((x - low) / (high - low)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let body = |x: i32, y: i32| {
        let q = [f64::from(x) + 0.5 - 22.0, f64::from(y) + 0.5 - 22.0];
        let edge = q[0].min(20.0 - q[0]).min(q[1]).min(20.0 - q[1]);
        inside(x, y) * smooth(0.0, 8.0, edge)
    };
    check(frames(&effects, 255, 1.0), 2.0, |x, y| {
        let (i, j) = (x.cast_signed(), y.cast_signed());
        let q = [f64::from(x) + 0.5 - 22.0, f64::from(y) + 0.5 - 22.0];
        let d = (q[0] / 10.0 - 1.0).hypot(q[1] / 10.0 - 1.0) / 2f64.sqrt();
        let red = [1.0 - smooth(0.0, 1.0, d), 0.0, 0.0];
        over(painted(red, body(i, j)), painted(BLUE, body(i - 21, j)))
    });
}

#[test]
fn a_shadow_of_an_element_outside_the_frame_shows_inside_it() {
    let mut element = square("#ff0000", vec![shadow("#0000ff", [40.0, 0.0], 0.0, 1.0)]);
    // Wholly left of the frame; its shadow is at x = 20 to 40.
    element["transform"]["x"] = json!(-20);
    let Some(frame) = render(vec![element]) else {
        return;
    };
    assert_pixel(&frame, 15, 32, [0, 0, 0, 255]);
    assert_pixel(&frame, 25, 32, [0, 0, 255, 255]);
    assert_pixel(&frame, 35, 32, [0, 0, 255, 255]);
    assert_pixel(&frame, 45, 32, [0, 0, 0, 255]);
}

#[test]
fn edge_effects_that_cannot_show_or_cannot_be_read_are_off() {
    let off = [
        shadow("#000000", [4.0, 4.0], 8.0, 0.0),
        shadow("black", [4.0, 4.0], 8.0, 1.0),
        glow("#fff000f", 12.0, 1.5, 1.0),
        glow("#ffffff", 12.0, 0.0, 1.0),
        outline("#ffffff", 0.0, 1.0),
        outline("red", 2.0, 1.0),
    ];
    for effect in off {
        let project = parse(document(
            vec![square("#ff0000", vec![effect.clone()])],
            json!({ "kind": "none" }),
        ));
        let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
        assert!(!list.items[0].effects.any(), "{effect}");
    }
}
