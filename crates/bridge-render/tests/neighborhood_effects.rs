//! The effects that read the pixels around each pixel: sharpen and pixelate
//! (`docs/element-effects.md`). The formulas are written out again here.
//!
//! A 20x20 picture is drawn one texel to a pixel, so the layer holds exactly its texels. Frames
//! are 64x64. Without a GPU adapter the tests skip, as in `gpu.rs`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    reason = "pixel arithmetic on small numbers"
)]

mod common;
mod effect_common;

use common::{assert_pixel, picture};
use effect_common::{SQUARE, effect, render_loaded, with_picture};
use serde_json::{Value, json};

const SIDE: i32 = 20;
const AT: i32 = 22;

/// Blocks and ramps of color, with a half-transparent corner.
fn pattern(x: i32, y: i32) -> [u8; 4] {
    let r = if (x / 4 + y / 4) % 2 == 0 { 200 } else { 40 };
    let g = (x * 12) as u8;
    let b = (255 - y * 11) as u8;
    let a = if x >= 12 && y >= 12 { 128 } else { 255 };
    [r, g, b, a]
}

/// The premultiplied texel of the pattern, 0 to 255, clamped to the picture.
fn texel(x: i32, y: i32) -> [f64; 4] {
    let [r, g, b, a] = pattern(x.clamp(0, SIDE - 1), y.clamp(0, SIDE - 1));
    let premultiply = |v: u8| (f64::from(v) * f64::from(a) / 255.0).round();
    [premultiply(r), premultiply(g), premultiply(b), f64::from(a)]
}

fn sharpened(x: i32, y: i32, strength: f64) -> [f64; 4] {
    let p = texel(x, y);
    let around = [texel(x, y - 1), texel(x, y + 1), texel(x + 1, y), texel(x - 1, y)];
    let mut out = p;
    for channel in 0..3 {
        let sum: f64 = around.iter().map(|n| n[channel]).sum();
        out[channel] = (p[channel] + strength * (4.0 * p[channel] - sum)).clamp(0.0, p[3]);
    }
    out
}

/// The texel of the layer that the frame pixel `(x, y)` of the square shows with blocks of
/// `size`.
fn block(x: i32, y: i32, size: i32) -> (i32, i32) {
    let center = |v: i32| (f64::from(v / size) + 0.5) * f64::from(size);
    (
        (center(x).floor() as i32 - AT).clamp(0, SIDE - 1),
        (center(y).floor() as i32 - AT).clamp(0, SIDE - 1),
    )
}

/// Draws the pattern with `effects` over black and compares every pixel of the square with `want`,
/// premultiplied 0 to 255.
fn check(effects: &[Value], want: impl Fn(i32, i32) -> [f64; 4]) {
    let mut element = picture(10, SQUARE, "fill", 0.0, false);
    element["effects"] = json!(effects);
    let pixels: Vec<u8> = (0..SIDE)
        .flat_map(|y| (0..SIDE).flat_map(move |x| pattern(x, y)))
        .collect();
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [20, 20], &pixels) else {
        return;
    };
    let frame = render_loaded(&mut compositor, &project);
    for y in AT..AT + SIDE {
        for x in AT..AT + SIDE {
            let [r, g, b, _] = want(x, y).map(|v| v.round() as u8);
            assert_pixel(&frame, x as u32, y as u32, [r, g, b, 255]);
        }
    }
    assert_pixel(&frame, 21, 32, [0, 0, 0, 255]);
    assert_pixel(&frame, 42, 32, [0, 0, 0, 255]);
}

fn sharpen(strength: f64) -> Value {
    effect(8, true, "sharpen", &json!({ "strength": strength }))
}

fn pixelate(size: f64) -> Value {
    effect(9, true, "pixelate", &json!({ "size": size }))
}

#[test]
fn sharpen_subtracts_the_four_neighbors() {
    for strength in [0.5, 2.0] {
        check(&[sharpen(strength)], |x, y| sharpened(x - AT, y - AT, strength));
    }
    // Beyond its range a strength is clamped.
    check(&[sharpen(9.0)], |x, y| sharpened(x - AT, y - AT, 2.0));
}

#[test]
fn pixelate_takes_the_middle_of_each_block_of_the_frame() {
    // 5.6 is rounded to 6. Blocks start at the frame's corner, not at the element.
    for (size, side) in [(6.0, 6), (5.6, 6), (7.0, 7), (256.0, 256)] {
        check(&[pixelate(size)], |x, y| {
            let (u, v) = block(x, y, side);
            texel(u, v)
        });
    }
}

#[test]
fn a_block_of_one_pixel_changes_nothing() {
    check(&[pixelate(1.0)], |x, y| texel(x - AT, y - AT));
}

#[test]
fn sharpen_comes_before_pixelate() {
    check(&[pixelate(5.0), sharpen(1.0)], |x, y| {
        let (u, v) = block(x, y, 5);
        sharpened(u, v, 1.0)
    });
}
