//! The effects that change each pixel on its own, or by where it is in the element box: keys,
//! color correction, vignette, feather, inverted mask (`docs/element-effects.md`). The formulas
//! are written out again here.
//!
//! Frames are 64x64. A shape is drawn over black and over white, which gives its premultiplied
//! color and its alpha. Without a GPU adapter the pixel tests skip, as in `gpu.rs`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    reason = "pixel arithmetic on small numbers"
)]

mod common;
mod effect_common;

use bridge_project::EffectKind;
use bridge_render::{AssetDir, Compositor, DRAWN_EFFECTS, Frame, MetadataSizes, TextureStatus, layout};
use common::{IMAGE_SOURCE, gpu, parse, shape};
use effect_common::{
    LUT_ASSET, Over, SIDE, add_lut_asset, document, draw, effect, load_lut, render_loaded, size, square, with_picture,
};
use serde_json::{Value, json};
use sha2::Digest;
use std::fmt::Write as _;

type Rgb = [f64; 3];

/// A color and its alpha, straight.
#[derive(Debug, Clone, Copy)]
struct Pixel {
    c: Rgb,
    a: f64,
}

fn luma(c: Rgb) -> f64 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn smoothstep(low: f64, high: f64, x: f64) -> f64 {
    if high <= low {
        return if x < low { 0.0 } else { 1.0 };
    }
    let t = ((x - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn chroma_key(p: Pixel, key: Rgb, similarity: f64, smoothness: f64, spill: f64) -> Pixel {
    let cbcr = |c: Rgb| {
        [
            -0.114_572 * c[0] - 0.385_428 * c[1] + 0.5 * c[2],
            0.5 * c[0] - 0.454_153 * c[1] - 0.045_847 * c[2],
        ]
    };
    let [a, b] = [cbcr(p.c), cbcr(key)];
    let d = (a[0] - b[0]).hypot(a[1] - b[1]);
    let t = 0.5 * similarity;
    let keep = smoothstep(t, t + 0.5 * smoothness, d);
    let clean = smoothstep(t, t + 0.5 * spill, d);
    let gray = luma(p.c);
    Pixel {
        c: p.c.map(|channel| mix(gray, channel, clean)),
        a: p.a * keep,
    }
}

fn color_key(p: Pixel, key: Rgb, similarity: f64, smoothness: f64) -> Pixel {
    let d = (0..3).map(|i| (p.c[i] - key[i]).powi(2)).sum::<f64>().sqrt() / 3f64.sqrt();
    Pixel {
        c: p.c,
        a: p.a * smoothstep(similarity, similarity + smoothness, d),
    }
}

fn luma_key(p: Pixel, threshold: f64, smoothness: f64, inverted: bool) -> Pixel {
    let mut keep = smoothstep(threshold, threshold + smoothness, luma(p.c));
    if inverted {
        keep = 1.0 - keep;
    }
    Pixel { c: p.c, a: p.a * keep }
}

fn color_correction(p: Pixel, [brightness, contrast, saturation, hue, gamma, temperature]: [f64; 6]) -> Pixel {
    let mut c = p.c.map(|v| v + brightness);
    c = c.map(|v| (v - 0.5) * (1.0 + contrast) + 0.5);
    let gray = luma(c);
    c = c.map(|v| mix(gray, v, 1.0 + saturation));
    let (sin, co) = hue.to_radians().sin_cos();
    let k = 1.0 / 3.0;
    let s = (1.0_f64 / 3.0).sqrt() * sin;
    let (same, minus, plus) = (co + (1.0 - co) * k, (1.0 - co) * k - s, (1.0 - co) * k + s);
    c = [
        same * c[0] + minus * c[1] + plus * c[2],
        plus * c[0] + same * c[1] + minus * c[2],
        minus * c[0] + plus * c[1] + same * c[2],
    ];
    c = [c[0] + temperature * 0.1, c[1], c[2] - temperature * 0.1];
    c = c.map(|v| v.clamp(0.0, 1.0).powf(1.0 / gamma));
    Pixel { c, a: p.a }
}

fn chroma(key: &str, similarity: f64, smoothness: f64, spill: f64, mode: &str) -> Value {
    effect(
        3,
        true,
        "chroma-key",
        &json!({ "keyColor": key, "similarity": similarity, "smoothness": smoothness, "spill": spill, "mode": mode }),
    )
}

fn luma_effect(threshold: f64, smoothness: f64, inverted: bool) -> Value {
    effect(
        4,
        true,
        "luma-key",
        &json!({ "threshold": threshold, "smoothness": smoothness, "inverted": inverted }),
    )
}

fn correction([brightness, contrast, saturation, hue, gamma, temperature]: [f64; 6]) -> Value {
    effect(
        5,
        true,
        "color-correction",
        &json!({
            "brightness": brightness, "contrast": contrast, "saturation": saturation,
            "hue": hue, "gamma": gamma, "temperature": temperature
        }),
    )
}

fn duotone_effect(shadow: &str, highlight: &str, amount: f64) -> Value {
    effect(
        13,
        true,
        "duotone",
        &json!({ "shadowColor": shadow, "highlightColor": highlight, "amount": amount }),
    )
}

fn duotone(p: Pixel, shadow: [u8; 3], highlight: [u8; 3], amount: f64) -> Pixel {
    let t = luma(p.c);
    let tone = |i: usize| mix(f64::from(shadow[i]) / 255.0, f64::from(highlight[i]) / 255.0, t);
    Pixel {
        c: [0, 1, 2].map(|i| mix(p.c[i], tone(i), amount)),
        a: p.a,
    }
}

/// The default duotone colors.
const INK: [u8; 3] = [0x1b, 0x14, 0x64];
const PAPER: [u8; 3] = [0xff, 0xd1, 0x66];

/// The colors the keys and the correction are tried on: 8-bit, some with alpha.
const COLORS: [[u8; 4]; 10] = [
    [0, 255, 0, 255],
    [30, 220, 60, 255],
    [90, 200, 90, 255],
    [140, 190, 120, 255],
    [255, 0, 0, 255],
    [255, 255, 255, 255],
    [13, 13, 13, 255],
    [40, 30, 20, 255],
    [200, 120, 40, 153],
    [60, 100, 180, 204],
];

fn input([r, g, b, a]: [u8; 4]) -> Pixel {
    Pixel {
        c: [r, g, b].map(|v| f64::from(v) / 255.0),
        a: f64::from(a) / 255.0,
    }
}

/// Draws a square of each color with `effects` and compares it with `want`.
fn check(effects: &[Value], opacity: f64, want: impl Fn(Pixel) -> Pixel) {
    let Some(mut over) = Over::new() else {
        return;
    };
    for color in COLORS {
        let [r, g, b, a] = color;
        let mut element = square(&format!("#{r:02x}{g:02x}{b:02x}"), effects.to_vec());
        element["settings"]["fillOpacity"] = json!(f64::from(a) / 255.0);
        element["appearance"]["opacity"] = json!(opacity);
        let got = over.pixel(&element, 32, 32);
        let out = want(input(color));
        got.assert_near(out.c, out.a * opacity, &format!("{color:?}"));
    }
}

#[test]
fn a_chroma_key_takes_the_color_difference_and_its_spill() {
    for (similarity, smoothness, spill) in [(0.4, 0.1, 0.1), (0.2, 0.6, 0.9), (0.3, 0.0, 0.0)] {
        check(
            &[chroma("#00ff00", similarity, smoothness, spill, "chroma")],
            1.0,
            |p| chroma_key(p, [0.0, 1.0, 0.0], similarity, smoothness, spill),
        );
    }
}

#[test]
fn a_color_key_takes_the_distance_of_all_channels() {
    for (similarity, smoothness) in [(0.4, 0.1), (0.1, 0.8), (0.3, 0.0)] {
        // `spill` is ignored.
        check(&[chroma("#00ff00", similarity, smoothness, 1.0, "color")], 1.0, |p| {
            color_key(p, [0.0, 1.0, 0.0], similarity, smoothness)
        });
    }
}

#[test]
fn a_luma_key_removes_dark_or_bright_pixels() {
    for (threshold, smoothness, inverted) in [(0.1, 0.1, false), (0.3, 0.6, true), (0.5, 0.0, false)] {
        check(&[luma_effect(threshold, smoothness, inverted)], 1.0, |p| {
            luma_key(p, threshold, smoothness, inverted)
        });
    }
}

#[test]
fn color_correction_runs_its_steps_in_order() {
    for params in [
        [0.2, 0.0, 0.0, 0.0, 1.0, 0.0],
        [0.0, 0.5, 0.0, 0.0, 1.0, 0.0],
        [0.0, -0.4, 0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, -1.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.8, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 90.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, -135.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 0.0, 2.2, 0.0],
        [0.0, 0.0, 0.0, 0.0, 0.5, 0.0],
        [0.0, 0.0, 0.0, 0.0, 1.0, 1.0],
        [0.1, 0.3, -0.2, 40.0, 1.4, -0.6],
    ] {
        check(&[correction(params)], 1.0, |p| color_correction(p, params));
    }
}

#[test]
fn parameters_outside_their_ranges_are_clamped() {
    check(&[correction([0.0, 0.0, 0.0, 0.0, 40.0, -7.0])], 1.0, |p| {
        color_correction(p, [0.0, 0.0, 0.0, 0.0, 3.0, -1.0])
    });
}

#[test]
fn the_keys_come_before_the_color_correction_and_opacity_comes_last() {
    let params = [0.2, 0.3, -0.5, 60.0, 1.2, 0.4];
    // The order in the list does not matter.
    let effects = [
        correction(params),
        luma_effect(0.2, 0.4, false),
        chroma("#00ff00", 0.4, 0.3, 0.5, "chroma"),
    ];
    check(&effects, 0.5, |p| {
        let keyed = luma_key(chroma_key(p, [0.0, 1.0, 0.0], 0.4, 0.3, 0.5), 0.2, 0.4, false);
        color_correction(keyed, params)
    });
}

#[test]
fn a_duotone_maps_the_brightness_between_its_colors() {
    for amount in [1.0, 0.5] {
        check(&[duotone_effect("#1B1464", "#ffd166", amount)], 1.0, |p| {
            duotone(p, INK, PAPER, amount)
        });
    }
    // The defaults, and a duotone after the color correction, whatever the order of the list.
    check(&[effect(13, true, "duotone", &json!({}))], 1.0, |p| {
        duotone(p, INK, PAPER, 1.0)
    });
    let params = [0.2, 0.3, -0.5, 60.0, 1.2, 0.4];
    check(
        &[duotone_effect("#000000", "#40c0ff", 0.75), correction(params)],
        0.5,
        |p| duotone(color_correction(p, params), [0, 0, 0], [0x40, 0xc0, 0xff], 0.75),
    );
}

#[test]
fn a_duotone_of_no_amount_or_an_unreadable_color_is_off() {
    for effect in [
        duotone_effect("#000000", "#ffffff", 0.0),
        duotone_effect("black", "#ffffff", 1.0),
        duotone_effect("#000000", "#fff", 1.0),
    ] {
        let project = parse(document(
            vec![square("#336699", vec![effect])],
            json!({ "kind": "none" }),
        ));
        let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
        assert!(!list.items[0].effects.any());
    }
}

fn sha256(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes).iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// A `.cube` of `size` points per axis whose lattice point at `c` holds `f(c)`.
fn cube(size: u32, domain_max: f64, f: impl Fn(Rgb) -> Rgb) -> String {
    let at = |i: u32| domain_max * f64::from(i) / f64::from(size - 1);
    let mut text = format!("LUT_3D_SIZE {size}\nDOMAIN_MAX {domain_max} {domain_max} {domain_max}\n");
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let [x, y, z] = f([at(r), at(g), at(b)]);
                let _ = writeln!(text, "{x} {y} {z}");
            }
        }
    }
    text
}

fn lut_effect(intensity: f64) -> Value {
    effect(
        14,
        true,
        "lut",
        &json!({ "assetId": LUT_ASSET, "intensity": intensity }),
    )
}

/// [`check`] with `file` as the table of the effects' `lut`.
fn check_lut(file: &str, effects: &[Value], opacity: f64, want: impl Fn(Pixel) -> Pixel) {
    let Some(mut over) = Over::new() else {
        return;
    };
    over.set_cube(file);
    for color in COLORS {
        let [r, g, b, a] = color;
        let mut element = square(&format!("#{r:02x}{g:02x}{b:02x}"), effects.to_vec());
        element["settings"]["fillOpacity"] = json!(f64::from(a) / 255.0);
        element["appearance"]["opacity"] = json!(opacity);
        let got = over.pixel(&element, 32, 32);
        let out = want(input(color));
        got.assert_near(out.c, out.a * opacity, &format!("{color:?}"));
    }
}

fn inverted(p: Pixel) -> Pixel {
    Pixel {
        c: p.c.map(|v| 1.0 - v),
        a: p.a,
    }
}

#[test]
fn an_identity_lut_changes_nothing() {
    for size in [2, 17, 65] {
        check_lut(&cube(size, 1.0, |c| c), &[lut_effect(1.0)], 1.0, |p| p);
    }
}

#[test]
fn a_lut_is_mixed_in_by_its_intensity() {
    let file = cube(2, 1.0, |c| c.map(|v| 1.0 - v));
    for intensity in [0.0, 0.5, 1.0] {
        check_lut(&file, &[lut_effect(intensity)], 0.5, |p| Pixel {
            c: [0, 1, 2].map(|i| mix(p.c[i], 1.0 - p.c[i], intensity)),
            a: p.a,
        });
    }
}

#[test]
fn a_lut_interpolates_between_its_lattice_points_in_all_three_axes() {
    // Linear in each channel, so trilinear interpolation of two points per axis gives it exactly.
    // Every output channel reads other input channels, which shows the order of the rows.
    let f = |[r, g, b]: Rgb| [b, r * g, 1.0 - r * g * b];
    check_lut(&cube(2, 1.0, f), &[lut_effect(1.0)], 1.0, |p| Pixel {
        c: f(p.c),
        a: p.a,
    });
}

#[test]
fn a_lut_maps_its_domain_onto_the_lattice() {
    // Black to white written over 0..2: a color is read at half its place in the table.
    let file = cube(2, 2.0, |c| c.map(|v| v / 2.0));
    check_lut(&file, &[lut_effect(1.0)], 1.0, |p| Pixel {
        c: p.c.map(|v| v / 2.0),
        a: p.a,
    });
    // The same values as their places give the color back.
    check_lut(&cube(2, 2.0, |c| c), &[lut_effect(1.0)], 1.0, |p| p);
}

#[test]
fn a_lut_clamps_after_the_interpolation() {
    // -1 at 0 and 3 at 1: a clamp of the lattice points would give the color back.
    let f = |c: Rgb| c.map(|v| 4.0 * v - 1.0);
    check_lut(&cube(2, 1.0, f), &[lut_effect(1.0)], 1.0, |p| Pixel {
        c: f(p.c).map(|v| v.clamp(0.0, 1.0)),
        a: p.a,
    });
}

#[test]
fn a_lut_comes_after_the_color_correction_and_before_the_duotone() {
    let file = cube(2, 1.0, |c| c.map(|v| 1.0 - v));
    let params = [0.2, 0.3, -0.5, 60.0, 1.2, 0.4];
    let effects = [
        duotone_effect("#000000", "#40c0ff", 0.75),
        lut_effect(1.0),
        correction(params),
    ];
    check_lut(&file, &effects, 1.0, |p| {
        duotone(
            inverted(color_correction(p, params)),
            [0, 0, 0],
            [0x40, 0xc0, 0xff],
            0.75,
        )
    });
}

#[test]
fn a_file_that_is_not_a_lut_leaves_the_element_as_it_is() {
    for file in ["", "LUT_1D_SIZE 2\n0 0 0\n1 1 1\n", "LUT_3D_SIZE 2\n0 0 0\n"] {
        check_lut(file, &[lut_effect(1.0)], 0.5, |p| p);
    }
}

#[test]
fn a_missing_lut_holds_nothing_back_and_counts_once_its_file_arrives() {
    let Some(gpu) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().expect("dir");
    let file = cube(2, 1.0, |c| c.map(|v| 1.0 - v));
    let sha = sha256(file.as_bytes());
    let (arrivals, receiver) = tokio::sync::watch::channel(0_u64);
    let mut compositor = Compositor::new(gpu, size());
    compositor.set_assets(AssetDir {
        dir: dir.path().to_owned(),
        arrivals: receiver,
    });
    // With a second effect too, which stays.
    let element = square(
        "#ff0000",
        vec![lut_effect(1.0), correction([0.0, 0.0, -1.0, 0.0, 1.0, 0.0])],
    );
    let mut document = document(vec![element], json!({ "kind": "none" }));
    add_lut_asset(&mut document, &sha);
    let project = parse(document);
    let asset = &project.assets[project.assets.len() - 1];
    let gray = (0.2126 * 255.0_f64).round() as u8;
    common::assert_pixel(&draw(&mut compositor, &project), 32, 32, [gray, gray, gray, 255]);
    assert_eq!(load_lut(&mut compositor, asset), TextureStatus::Missing);

    std::fs::write(dir.path().join(&sha), file).expect("write");
    arrivals.send(1).expect("receiver");
    compositor.update_textures(0);
    assert_eq!(load_lut(&mut compositor, asset), TextureStatus::Ready);
    let want = 255 - gray;
    // The correction comes first: red to gray, then inverted.
    common::assert_pixel(&draw(&mut compositor, &project), 32, 32, [want, want, want, 255]);
}

#[test]
fn a_lut_without_a_file_or_without_intensity_needs_no_layer() {
    for effect in [effect(14, true, "lut", &json!({})), lut_effect(0.0)] {
        let project = parse(document(
            vec![square("#336699", vec![effect])],
            json!({ "kind": "none" }),
        ));
        let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
        assert!(!list.items[0].effects.any());
    }
    // A dangling asset: the element is drawn without the table.
    let Some(mut over) = Over::new() else {
        return;
    };
    over.pixel(&square("#ff0000", vec![lut_effect(1.0)]), 32, 32)
        .assert_near([1.0, 0.0, 0.0], 1.0, "dangling");
}

/// The square of these effects, white, against `alpha` and `shade` of each pixel's place in the
/// box (box pixels, and 0..1).
fn check_place(element: &Value, want: impl Fn([f64; 2]) -> (f64, f64), at: impl Fn(u32, u32) -> Option<[f64; 2]>) {
    let Some(mut over) = Over::new() else {
        return;
    };
    let (black, white) = over.frames(element);
    let mut checked = 0;
    for y in 0..SIDE {
        for x in 0..SIDE {
            let Some(q) = at(x, y) else { continue };
            let (shade, alpha) = want(q);
            effect_common::Sample::of(&black, &white, x, y).assert_near([shade; 3], alpha, &format!("({x}, {y})"));
            checked += 1;
        }
    }
    assert!(checked > 100, "only {checked} pixels were checked");
}

/// The place in the 20x20 box at (22, 22) of the middle of a pixel inside it. Not at the
/// corners, where the antialiasing of a shape takes a part of the pixel on some drivers.
fn in_square(x: u32, y: u32) -> Option<[f64; 2]> {
    let q = [f64::from(x) + 0.5 - 22.0, f64::from(y) + 0.5 - 22.0];
    let inside = q.iter().all(|v| (0.0..20.0).contains(v));
    let corner = q.iter().all(|v| !(2.0..18.0).contains(v));
    (inside && !corner).then_some(q)
}

#[test]
fn a_vignette_darkens_toward_the_corners_of_the_box() {
    for (strength, amount, softness) in [(0.8, 0.5, 0.5), (1.0, 1.0, 0.2), (0.5, 0.2, 0.0)] {
        let vignette = effect(
            6,
            true,
            "vignette",
            &json!({ "strength": strength, "size": amount, "softness": softness }),
        );
        check_place(
            &square("#ffffff", vec![vignette]),
            |[x, y]| {
                let uv = [x / 20.0, y / 20.0];
                let d = ((uv[0] - 0.5) * 2.0).hypot((uv[1] - 0.5) * 2.0) / 2f64.sqrt();
                let edge = 1.0 - amount;
                let f = smoothstep(edge, edge + f64::max(softness, 0.001), d);
                (1.0 - strength * f, 1.0)
            },
            in_square,
        );
    }
}

#[test]
fn a_feather_fades_the_alpha_toward_the_edges_of_the_box() {
    for amount in [6.0, 30.0] {
        let feather = effect(7, true, "feather", &json!({ "amount": amount }));
        check_place(
            &square("#ffffff", vec![feather]),
            |[x, y]| (1.0, smoothstep(0.0, amount, x.min(20.0 - x).min(y).min(20.0 - y))),
            in_square,
        );
    }
}

#[test]
fn a_feather_follows_the_scale_and_turn_of_the_element() {
    let feather = effect(7, true, "feather", &json!({ "amount": 8 }));
    let mut element = square("#ffffff", vec![feather]);
    element["transform"]["scaleX"] = json!(1.5);
    element["transform"]["rotation"] = json!(30);
    // The box turns around its middle, (32, 32); its own pixels are 1.5 output pixels wide.
    let place = |x: u32, y: u32| {
        let (dx, dy) = (f64::from(x) + 0.5 - 32.0, f64::from(y) + 0.5 - 32.0);
        let (sin, cos) = 30f64.to_radians().sin_cos();
        let q = [(cos * dx + sin * dy) / 1.5 + 10.0, (-sin * dx + cos * dy) + 10.0];
        // Away from the edges, where the shape's own antialiasing is.
        q.iter().all(|v| (1.5..18.5).contains(v)).then_some(q)
    };
    check_place(
        &element,
        |[x, y]| (1.0, smoothstep(0.0, 8.0, x.min(20.0 - x).min(y).min(20.0 - y))),
        place,
    );
}

#[test]
fn an_inverted_mask_keeps_what_the_picture_does_not_cover() {
    // White on the left half of the box, black on the right.
    const HALF: [u8; 8] = [255, 255, 255, 255, 0, 0, 0, 255];
    let mask = effect(
        2,
        true,
        "mask",
        &json!({ "sourceId": IMAGE_SOURCE, "mode": "alpha", "inverted": true }),
    );
    // A stroke of 8 reaches 4 pixels outside the box.
    let mut element = square("#ff0000", vec![mask]);
    element["settings"]["strokeColor"] = json!("#ff0000");
    element["settings"]["strokeWidth"] = json!(8);
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [2, 1], &HALF) else {
        return;
    };
    let frame = render_loaded(&mut compositor, &project);
    common::assert_pixel(&frame, 24, 32, [0, 0, 0, 255]);
    common::assert_pixel(&frame, 39, 32, [255, 0, 0, 255]);
    // Outside the box everything stays, on both sides.
    common::assert_pixel(&frame, 19, 32, [255, 0, 0, 255]);
    common::assert_pixel(&frame, 44, 32, [255, 0, 0, 255]);
    common::assert_pixel(&frame, 24, 19, [255, 0, 0, 255]);
}

#[test]
fn effects_that_change_nothing_leave_the_element_as_it_was() {
    let neutral = vec![
        correction([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        effect(6, true, "vignette", &json!({ "strength": 0 })),
        effect(7, true, "feather", &json!({ "amount": 0 })),
    ];
    let project = parse(document(vec![square("#ffffff", neutral)], json!({ "kind": "none" })));
    let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
    assert!(!list.items[0].effects.any());
}

#[test]
fn a_key_color_that_is_not_six_hex_digits_turns_the_chroma_key_off() {
    for key in ["green", "#0f0", "00ff00", "#00ff000", "#00fg00", ""] {
        let element = square("#00ff00", vec![chroma(key, 0.4, 0.1, 0.1, "chroma")]);
        let project = parse(document(vec![element], json!({ "kind": "none" })));
        let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
        assert!(!list.items[0].effects.any(), "{key}");
    }
    let element = square("#00ff00", vec![chroma("#00FF00", 0.4, 0.1, 0.1, "chroma")]);
    let project = parse(document(vec![element], json!({ "kind": "none" })));
    let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
    assert!(list.items[0].effects.any());
}

#[test]
fn a_parameter_that_is_no_number_turns_its_effect_off() {
    let mut project = parse(document(
        vec![square("#ffffff", vec![correction([0.5, 0.0, 0.0, 0.0, 1.0, 0.0])])],
        json!({ "kind": "none" }),
    ));
    let EffectKind::ColorCorrection(color) = &mut project.scenes[0].elements[0].effects[0].kind else {
        panic!("a color correction");
    };
    color.hue = f64::NAN;
    let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
    assert!(!list.items[0].effects.any());
}

/// Parameters with which each listed type changes the picture.
fn telling(kind: &str) -> Value {
    match kind {
        "chroma-key" => json!({ "keyColor": "#00ff00", "similarity": 0.4, "smoothness": 0.1, "spill": 0.1 }),
        "color-correction" => json!({
            "brightness": 0.1, "contrast": 0, "saturation": 0, "hue": 0, "gamma": 1, "temperature": 0
        }),
        "sharpen" => json!({ "strength": 0.5 }),
        "lut" => json!({ "assetId": LUT_ASSET }),
        "blur" => json!({ "radius": 4 }),
        "mask" => json!({ "sourceId": IMAGE_SOURCE, "mode": "alpha", "inverted": false }),
        "shadow" => json!({ "color": "#000000", "offsetX": 4, "offsetY": 4, "blur": 8, "opacity": 0.5 }),
        "outline" => json!({ "color": "#ffffff", "width": 2, "opacity": 1 }),
        "luma-key" | "pixelate" | "vignette" | "feather" | "glow" | "duotone" | "backdrop-blur" => json!({}),
        other => panic!("no parameters for {other}"),
    }
}

#[test]
fn every_listed_effect_is_drawn() {
    for &kind in DRAWN_EFFECTS {
        let element = square("#ffffff", vec![effect(1, true, kind, &telling(kind))]);
        let mut document = document(vec![element], json!({ "kind": "none" }));
        add_lut_asset(&mut document, &"0".repeat(64));
        let project = parse(document);
        let list = layout(&project, &project.scenes[0], size(), &MetadataSizes);
        assert!(list.items[0].effects.any(), "{kind} is listed and not drawn");
    }
}

/// One entry of `effects.golden.json`, which Studio writes from its own formulas.
#[derive(Debug, serde::Deserialize)]
struct Golden {
    #[serde(rename = "type")]
    kind: String,
    parameters: Value,
    input: [f64; 4],
    output: [f64; 4],
    /// The text of the `.cube` file of a `lut` entry.
    cube: Option<String>,
}

#[test]
fn the_golden_colors_of_studio_come_out_the_same() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/effects.golden.json");
    if !path.exists() {
        eprintln!("skipping: {} is not there yet", path.display());
        return;
    }
    let text = std::fs::read_to_string(&path).expect("golden file");
    let entries: Vec<Golden> = serde_json::from_str(&text).expect("golden entries");
    assert!(!entries.is_empty(), "the golden file is empty");
    let Some(mut over) = Over::new() else {
        return;
    };
    for entry in entries {
        // Studio may be ahead: an entry of a type that is not drawn yet is checked once it is.
        if !DRAWN_EFFECTS.contains(&entry.kind.as_str()) {
            eprintln!("skipping: {} is not drawn yet", entry.kind);
            continue;
        }
        let [r, g, b, a] = entry.input;
        let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut element = square(
            &format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b)),
            vec![effect(1, true, &entry.kind, &entry.parameters)],
        );
        element["settings"]["fillOpacity"] = json!(a);
        if let Some(cube) = &entry.cube {
            over.set_cube(cube);
            element["effects"][0]["parameters"]["assetId"] = json!(LUT_ASSET);
        }
        let got = over.pixel(&element, 32, 32);
        let [r, g, b, a] = entry.output;
        got.assert_near([r, g, b], a, &format!("{entry:?}"));
    }
}

/// Keeps the helpers of the other effect tests in use.
#[test]
fn a_shape_without_effects_reads_as_it_is() {
    let Some(mut compositor) = gpu().map(|gpu| Compositor::new(gpu, size())) else {
        return;
    };
    let project = parse(document(
        vec![shape(10, [22.0, 22.0, 20.0, 20.0], &json!({}))],
        json!({ "kind": "none" }),
    ));
    let frame: Frame = draw(&mut compositor, &project);
    common::assert_pixel(&frame, 32, 32, [0, 0, 255, 255]);
}
