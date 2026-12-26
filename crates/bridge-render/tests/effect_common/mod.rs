//! Helpers of the effect tests: a 64x64 scene, and reading a layer's alpha back.

#![allow(dead_code, reason = "each test crate uses a different part")]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "pixel arithmetic on small numbers"
)]

use std::time::{Duration, Instant};

use bridge_project::Project;
use bridge_render::{AssetDir, Compositor, Frame, Size, TextureStatus, layout};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::common::{document_with, gpu, parse, scene, set_image_asset, shape, store, store_png};

pub(crate) const SIDE: u32 = 64;
/// Where the test squares sit: 20x20 at (22, 22).
pub(crate) const SQUARE: [f64; 4] = [22.0, 22.0, 20.0, 20.0];
pub(crate) const RED_SQUARE: &str = "#ff0000";

pub(crate) fn effect(id: u32, enabled: bool, kind: &str, parameters: &Value) -> Value {
    json!({
        "id": format!("00000000-0000-4000-9000-{id:012}"),
        "name": kind, "enabled": enabled, "type": kind, "parameters": parameters
    })
}

pub(crate) fn square(color: &str, effects: Vec<Value>) -> Value {
    let mut element = shape(10, SQUARE, &json!({ "fillColor": color }));
    element["effects"] = Value::Array(effects);
    element
}

/// The document with one 64x64 scene of these elements.
pub(crate) fn document(elements: Vec<Value>, background: Value) -> Value {
    let mut document = document_with(vec![scene(2, background, elements, &[])]);
    let profile = &mut document["project"]["settings"]["outputProfile"];
    profile["width"] = json!(SIDE);
    profile["height"] = json!(SIDE);
    document
}

pub(crate) fn size() -> Size {
    Size::new(f64::from(SIDE), f64::from(SIDE))
}

pub(crate) fn draw(compositor: &mut Compositor, project: &Project) -> Frame {
    let list = layout(project, &project.scenes[0], size(), &compositor.media_sizes());
    compositor.render(&list).expect("frame")
}

pub(crate) fn render(elements: Vec<Value>) -> Option<Frame> {
    let project = parse(document(elements, json!({ "kind": "none" })));
    let mut compositor = Compositor::new(gpu()?, size());
    Some(draw(&mut compositor, &project))
}

/// Loads the pictures of the scene, then draws.
pub(crate) fn render_loaded(compositor: &mut Compositor, project: &Project) -> Frame {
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

/// Waits until the `.cube` file of `asset` is read, or known to be missing or not a LUT.
pub(crate) fn load_lut(compositor: &mut Compositor, asset: &bridge_project::Asset) -> TextureStatus {
    let until = Instant::now() + Duration::from_secs(10);
    let mut status = compositor.lut_status(asset);
    while status == TextureStatus::Loading && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
        compositor.update_textures(0);
        status = compositor.lut_status(asset);
    }
    status
}

/// A compositor reading pictures from a new directory, and a document whose image asset is
/// `pixels`, `width` x `height`.
pub(crate) fn with_picture(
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

/// The asset [`add_lut_asset`] puts into a document.
pub(crate) const LUT_ASSET: &str = "00000000-0000-4000-8000-000000000777";

/// Gives `document` the asset [`LUT_ASSET`], a file of type `other` with this digest.
pub(crate) fn add_lut_asset(document: &mut Value, sha256: &str) {
    let assets = document["project"]["assets"].as_array_mut().expect("assets");
    assets.push(json!({
        "id": LUT_ASSET, "name": "look.cube", "type": "other",
        "location": { "kind": "storageKey", "key": "look" }, "availability": "available",
        "metadata": { "mimeType": "text/plain", "sha256": sha256 }
    }));
}

/// The blur of one axis on the CPU, as `blur.wgsl` computes it: linear taps at fractional
/// offsets, clamped to the layer.
pub(crate) fn reference_axis(mut row: Vec<f64>, strength: f64) -> Vec<f64> {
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

/// A compositor that draws one element over black and over white.
pub(crate) struct Over {
    compositor: Compositor,
    /// Holds the `.cube` files.
    dir: tempfile::TempDir,
    /// The digest of the file behind [`LUT_ASSET`], when the documents have it.
    lut: Option<String>,
}

/// A pixel as its premultiplied color and alpha, from the two frames.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    premultiplied: [f64; 3],
    alpha: f64,
}

impl Sample {
    pub(crate) fn of(black: &Frame, white: &Frame, x: u32, y: u32) -> Self {
        let value = |frame: &Frame, channel: usize| f64::from(frame.pixel(x, y)[channel]) / 255.0;
        Self {
            premultiplied: [value(black, 0), value(black, 1), value(black, 2)],
            alpha: 1.0 - (value(white, 0) - value(black, 0)),
        }
    }

    /// Compares with a straight color and its alpha, 2/255 apart at most in each channel of
    /// both frames.
    #[track_caller]
    pub(crate) fn assert_near(self, color: [f64; 3], alpha: f64, what: &str) {
        self.assert_within(2.0, color, alpha, what);
    }

    /// [`Self::assert_near`] with another tolerance, in 1/255.
    #[track_caller]
    pub(crate) fn assert_within(self, tolerance: f64, color: [f64; 3], alpha: f64, what: &str) {
        for (channel, (got, want)) in self.premultiplied.into_iter().zip(color).enumerate() {
            let want = want * alpha;
            let off = 255.0 * (got - want).abs();
            assert!(
                off <= tolerance,
                "{what}: channel {channel} over black is {got:.4}, want {want:.4}"
            );
            let (got, want) = (got + 1.0 - self.alpha, want + 1.0 - alpha);
            let off = 255.0 * (got - want).abs();
            assert!(
                off <= tolerance,
                "{what}: channel {channel} over white is {got:.4}, want {want:.4}"
            );
        }
    }
}

impl Over {
    pub(crate) fn new() -> Option<Self> {
        let mut compositor = Compositor::new(gpu()?, size());
        let dir = tempfile::tempdir().expect("dir");
        let (_arrivals, receiver) = watch::channel(0_u64);
        compositor.set_assets(AssetDir {
            dir: dir.path().to_owned(),
            arrivals: receiver,
        });
        Some(Self {
            compositor,
            dir,
            lut: None,
        })
    }

    /// Makes `cube` the file of [`LUT_ASSET`] in the documents drawn from here on.
    pub(crate) fn set_cube(&mut self, cube: &str) {
        self.lut = Some(store(self.dir.path(), cube.as_bytes()));
    }

    pub(crate) fn frames(&mut self, element: &Value) -> (Frame, Frame) {
        let mut over = |color: &str| {
            let background = json!({ "kind": "color", "color": color });
            let mut document = document(vec![element.clone()], background);
            if let Some(sha256) = &self.lut {
                add_lut_asset(&mut document, sha256);
            }
            let project = parse(document);
            if let Some(asset) = project.assets.iter().find(|asset| asset.id.as_ref() == LUT_ASSET) {
                load_lut(&mut self.compositor, asset);
            }
            draw(&mut self.compositor, &project)
        };
        (over("#000000"), over("#ffffff"))
    }

    pub(crate) fn pixel(&mut self, element: &Value, x: u32, y: u32) -> Sample {
        let (black, white) = self.frames(element);
        Sample::of(&black, &white, x, y)
    }
}
