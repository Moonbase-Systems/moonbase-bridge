//! Blur and alpha mask: what each element draws through its own layer.
//!
//! Frames are 64x64. Without a GPU adapter the pixel tests skip, as in `gpu.rs`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "pixel arithmetic on small numbers"
)]

mod common;

use std::time::{Duration, Instant};

use bridge_project::Project;
use bridge_render::{AssetDir, Compositor, Frame, Size, layout};
use common::{
    IMAGE_SOURCE, assert_pixel, document_with, gpu, parse, picture, scene, set_image_asset, shape, store_png,
};
use serde_json::{Value, json};
use tokio::sync::watch;

const SIDE: u32 = 64;
/// Where the test squares sit: 20x20 at (22, 22).
const SQUARE: [f64; 4] = [22.0, 22.0, 20.0, 20.0];
const RED_SQUARE: &str = "#ff0000";

fn effect(id: u32, enabled: bool, kind: &str, parameters: &Value) -> Value {
    json!({
        "id": format!("00000000-0000-4000-9000-{id:012}"),
        "name": kind, "enabled": enabled, "type": kind, "parameters": parameters
    })
}

fn blur(radius: f64) -> Value {
    effect(1, true, "blur", &json!({ "radius": radius }))
}

fn mask(source: &str) -> Value {
    effect(
        2,
        true,
        "mask",
        &json!({ "sourceId": source, "mode": "alpha", "inverted": false }),
    )
}

fn square(color: &str, effects: Vec<Value>) -> Value {
    let mut element = shape(10, SQUARE, &json!({ "fillColor": color }));
    element["effects"] = Value::Array(effects);
    element
}

/// The document with one 64x64 scene of these elements.
fn document(elements: Vec<Value>, background: Value) -> Value {
    let mut document = document_with(vec![scene(2, background, elements, &[])]);
    let profile = &mut document["project"]["settings"]["outputProfile"];
    profile["width"] = json!(SIDE);
    profile["height"] = json!(SIDE);
    document
}

fn size() -> Size {
    Size::new(f64::from(SIDE), f64::from(SIDE))
}

fn draw(compositor: &mut Compositor, project: &Project) -> Frame {
    let list = layout(project, &project.scenes[0], size(), &compositor.media_sizes());
    compositor.render(&list).expect("frame")
}

fn render(elements: Vec<Value>) -> Option<Frame> {
    let project = parse(document(elements, json!({ "kind": "none" })));
    let mut compositor = Compositor::new(gpu()?, size());
    Some(draw(&mut compositor, &project))
}

/// Loads the pictures of the scene, then draws.
fn render_loaded(compositor: &mut Compositor, project: &Project) -> Frame {
    let until = Instant::now() + Duration::from_secs(10);
    // As the Program loop does for sources: ask for the picture, which starts its decode.
    for asset in &project.assets {
        compositor.texture_status(asset);
    }
    while compositor.textures_loading() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
        compositor.update_textures(0);
    }
    draw(compositor, project)
}

/// A compositor reading pictures from a new directory, and a document whose image asset is
/// `pixels`, `width` x `height`.
fn with_picture(
    elements: Vec<Value>,
    [width, height]: [u32; 2],
    pixels: &[u8],
) -> Option<(Compositor, Project, tempfile::TempDir)> {
    let gpu = gpu()?;
    let dir = tempfile::tempdir().expect("dir");
    let sha = store_png(dir.path(), width, height, pixels);
    let mut document = document(elements, json!({ "kind": "none" }));
    set_image_asset(&mut document, &sha, width, height);
    let mut compositor = Compositor::new(gpu, size());
    let (_arrivals, receiver) = watch::channel(0_u64);
    compositor.set_assets(AssetDir {
        dir: dir.path().to_owned(),
        arrivals: receiver,
    });
    Some((compositor, parse(document), dir))
}

/// The mask of the left half: white, then opaque black. Pixi reads the red channel.
const HALF: [u8; 8] = [255, 255, 255, 255, 0, 0, 0, 255];

#[test]
fn only_the_first_enabled_blur_and_alpha_mask_count() {
    let other = |id, effects: Vec<Value>| {
        let mut element = shape(id, SQUARE, &json!({}));
        element["effects"] = Value::Array(effects);
        element
    };
    let luminance = effect(
        3,
        true,
        "mask",
        &json!({ "sourceId": IMAGE_SOURCE, "mode": "luminance", "inverted": false }),
    );
    let inverted = effect(
        4,
        true,
        "mask",
        &json!({ "sourceId": IMAGE_SOURCE, "mode": "alpha", "inverted": true }),
    );
    let project = parse(document(
        vec![
            square(
                "#ffffff",
                vec![
                    effect(5, false, "blur", &json!({ "radius": 9 })),
                    luminance,
                    inverted,
                    mask(IMAGE_SOURCE),
                    blur(4.0),
                    effect(6, true, "blur", &json!({ "radius": 7 })),
                ],
            ),
            other(11, vec![blur(0.0)]),
            other(12, vec![mask("00000000-0000-4000-8000-000000000999")]),
        ],
        json!({ "kind": "none" }),
    ));
    let list = layout(&project, &project.scenes[0], size(), &bridge_render::MetadataSizes);
    let effects = &list.items[0].effects;
    assert_eq!(effects.blur, Some(4.0));
    let found = effects.mask.expect("mask");
    assert_eq!(found.source_id.as_ref(), IMAGE_SOURCE);
    assert_eq!(
        found.asset.map(|asset| asset.id.to_string()),
        Some(common::IMAGE_ASSET.to_owned())
    );
    assert!(!list.items[1].effects.any(), "a blur of 0 draws nothing special");
    // A mask source that is no picture still counts: the element is hidden, not drawn bare.
    assert!(list.items[2].effects.mask.expect("mask").asset.is_none());
}

/// The blur of one axis on the CPU, as `blur.wgsl` computes it: linear taps at fractional
/// offsets, clamped to the layer.
fn reference_axis(mut row: Vec<f64>, strength: f64) -> Vec<f64> {
    let read = |row: &[f64], at: f64| {
        let at = at.clamp(0.0, (row.len() - 1) as f64);
        let low = at.floor() as usize;
        let high = (low + 1).min(row.len() - 1);
        row[low] + (row[high] - row[low]) * (at - low as f64)
    };
    let mut step = strength / 1.328_125_f64.sqrt();
    for _ in 0..4 {
        row = (0..row.len())
            .map(|x| {
                let x = x as f64;
                (read(&row, x - 2.0 * step) + read(&row, x + 2.0 * step)) * 0.153_388
                    + (read(&row, x - step) + read(&row, x + step)) * 0.221_461
                    + read(&row, x) * 0.250_301
            })
            .collect();
        step *= 0.5;
    }
    row
}

#[test]
fn a_blurred_square_spreads_like_pixi() {
    let Some(frame) = render(vec![square("#ffffff", vec![blur(4.0)])]) else {
        return;
    };
    // The layer is the square grown by twice the strength.
    let axis = reference_axis(
        (0..36).map(|x| f64::from(u8::from((8..28).contains(&x)))).collect(),
        4.0,
    );
    let at = |x: u32| {
        x.checked_sub(14)
            .and_then(|x| axis.get(x as usize).copied())
            .unwrap_or(0.0)
    };
    for y in 0..SIDE {
        for x in 0..SIDE {
            let want = (255.0 * at(x) * at(y)).round() as u8;
            let got = frame.pixel(x, y)[0];
            assert!(
                got.abs_diff(want) <= 3,
                "({x}, {y}) is {got}, the reference says {want}"
            );
        }
    }
    // The strength is large for the square, so even its middle loses a little.
    assert!(frame.pixel(32, 32)[0] >= 225, "{:?}", frame.pixel(32, 32));
    let edge = u32::midpoint(frame.pixel(21, 32)[0].into(), frame.pixel(22, 32)[0].into());
    assert!(edge.abs_diff(128) <= 8, "the edge is {edge}");
    // Nothing beyond 1 + 2 x strength from the square.
    assert_pixel(&frame, 12, 32, [0, 0, 0, 255]);
    assert_pixel(&frame, 51, 32, [0, 0, 0, 255]);
    assert!(frame.pixel(19, 32)[0] > 10, "the blur does not spill");
}

#[test]
fn a_blur_of_zero_changes_nothing() {
    let Some(plain) = render(vec![square("#ffffff", vec![])]) else {
        return;
    };
    let zero = render(vec![square("#ffffff", vec![blur(0.0)])]).expect("gpu");
    assert_eq!(plain, zero);
}

#[test]
fn a_blurred_picture_is_blurred_like_a_shape() {
    let mut element = picture(10, SQUARE, "fill", 0.0, true);
    element["effects"] = json!([blur(4.0)]);
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [1, 1], &[255; 4]) else {
        return;
    };
    let frame = render_loaded(&mut compositor, &project);
    let shape = render(vec![square("#ffffff", vec![blur(4.0)])]).expect("gpu");
    for (x, y) in [(32, 32), (21, 32), (18, 18), (45, 30), (60, 60)] {
        assert_pixel(&frame, x, y, shape.pixel(x, y));
    }
}

#[test]
fn opacity_and_blend_mode_apply_to_the_whole_layer() {
    let mut half = square("#ffffff", vec![blur(4.0)]);
    half["appearance"]["opacity"] = json!(0.5);
    let Some(frame) = render(vec![half]) else {
        return;
    };
    // Half of the centre of the opaque square, which the blur leaves at about 233.
    assert!(frame.pixel(32, 32)[0].abs_diff(117) <= 4, "{:?}", frame.pixel(32, 32));

    let mut add = square(RED_SQUARE, vec![blur(1.0)]);
    add["appearance"]["blendMode"] = json!("add");
    let project = parse(document(vec![add], json!({ "kind": "color", "color": "#0000ff" })));
    let mut compositor = Compositor::new(gpu().expect("gpu"), size());
    let frame = draw(&mut compositor, &project);
    assert_pixel(&frame, 32, 32, [255, 0, 255, 255]);
    assert_pixel(&frame, 5, 5, [0, 0, 255, 255]);
}

#[test]
fn a_mask_cuts_the_element_by_its_red_channel() {
    let element = square(RED_SQUARE, vec![mask(IMAGE_SOURCE)]);
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [2, 1], &HALF) else {
        return;
    };
    let frame = render_loaded(&mut compositor, &project);
    assert_pixel(&frame, 24, 32, [255, 0, 0, 255]);
    assert_pixel(&frame, 39, 32, [0, 0, 0, 255]);
    assert_pixel(&frame, 24, 23, [255, 0, 0, 255]);
    assert_pixel(&frame, 20, 32, [0, 0, 0, 255]);
}

#[test]
fn the_mask_turns_with_the_element() {
    let mut element = square(RED_SQUARE, vec![mask(IMAGE_SOURCE)]);
    element["transform"]["rotation"] = json!(90);
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [2, 1], &HALF) else {
        return;
    };
    // The box turns around its top left corner (anchor 0.5 keeps the center): left goes up.
    let frame = render_loaded(&mut compositor, &project);
    assert_pixel(&frame, 32, 24, [255, 0, 0, 255]);
    assert_pixel(&frame, 32, 39, [0, 0, 0, 255]);
}

#[test]
fn an_element_waits_for_its_mask() {
    let element = square(RED_SQUARE, vec![mask(IMAGE_SOURCE)]);
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [1, 1], &[255; 4]) else {
        return;
    };
    let waiting = draw(&mut compositor, &project);
    assert_pixel(&waiting, 32, 32, [0, 0, 0, 255]);
    let frame = render_loaded(&mut compositor, &project);
    assert_pixel(&frame, 32, 32, [255, 0, 0, 255]);
}

#[test]
fn a_masked_blur_does_not_spill_past_the_box() {
    let element = square("#ffffff", vec![blur(4.0), mask(IMAGE_SOURCE)]);
    let Some((mut compositor, project, _dir)) = with_picture(vec![element], [1, 1], &[255; 4]) else {
        return;
    };
    let frame = render_loaded(&mut compositor, &project);
    assert_pixel(&frame, 21, 32, [0, 0, 0, 255]);
    assert_pixel(&frame, 42, 32, [0, 0, 0, 255]);
    let edge = frame.pixel(22, 32)[0];
    assert!((100..220).contains(&edge), "the edge inside the box is blurred: {edge}");
}
