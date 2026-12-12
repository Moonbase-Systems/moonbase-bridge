//! Pictures from the asset directory: elements, backgrounds, sampling, alpha, and clipping.

mod common;

use std::time::{Duration, Instant};

use bridge_project::Project;
use bridge_render::{AssetDir, Compositor, Frame, Size, TextureStatus, layout};
use common::{
    HEIGHT, WIDTH, assert_pixel, document_with, gpu, parse, picture, scene, set_image_asset, store_gif, store_png,
};
use serde_json::{Value, json};
use tokio::sync::watch;

const ANIMATION_SOURCE: &str = "00000000-0000-4000-8000-000000000022";
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];

/// Red on the left, green on the right.
const RED_GREEN: [u8; 8] = [255, 0, 0, 255, 0, 255, 0, 255];

struct Bench {
    dir: tempfile::TempDir,
    compositor: Compositor,
    _arrivals: watch::Sender<u64>,
}

fn bench() -> Option<Bench> {
    let dir = tempfile::tempdir().expect("dir");
    let mut compositor = Compositor::new(gpu()?, Size::new(WIDTH, HEIGHT));
    let (arrivals, receiver) = watch::channel(0);
    compositor.set_assets(AssetDir {
        dir: dir.path().to_owned(),
        arrivals: receiver,
    });
    Some(Bench {
        dir,
        compositor,
        _arrivals: arrivals,
    })
}

/// One scene with `elements` and `background`, its image asset pointing at `sha256`.
fn project(background: Value, elements: Vec<Value>, sha256: &str, width: u32, height: u32) -> Project {
    let mut document = document_with(vec![scene(2, background, elements, &[])]);
    set_image_asset(&mut document, sha256, width, height);
    parse(document)
}

impl Bench {
    /// Waits for the picture, then draws the first scene.
    fn render(&mut self, project: &Project) -> Frame {
        let asset = project.asset(&common::IMAGE_ASSET.into()).expect("image asset");
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            self.compositor.update_textures(1);
            match self.compositor.texture_status(asset) {
                TextureStatus::Loading if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                _ => break,
            }
        }
        let size = Size::new(WIDTH, HEIGHT);
        let list = layout(project, &project.scenes[0], size, &self.compositor.media_sizes());
        self.compositor.render(&list).expect("frame")
    }
}

#[test]
fn an_image_element_stretches_with_nearest_or_linear_sampling() {
    let Some(mut bench) = bench() else { return };
    let sha = store_png(bench.dir.path(), 2, 1, &RED_GREEN);
    let sharp = picture(10, [0.0, 0.0, 100.0, 50.0], "fill", 0.0, false);
    let smooth = picture(11, [100.0, 50.0, 100.0, 50.0], "fill", 0.0, true);
    let project = project(json!({ "kind": "none" }), vec![sharp, smooth], &sha, 2, 1);
    let frame = bench.render(&project);

    assert_pixel(&frame, 10, 25, RED);
    assert_pixel(&frame, 48, 25, RED);
    assert_pixel(&frame, 52, 25, GREEN);
    assert_pixel(&frame, 90, 25, GREEN);
    // Linear: pure at the texel centers (x = 25, 75 in the box), mixed between them.
    assert_pixel(&frame, 124, 75, RED);
    assert_pixel(&frame, 175, 75, GREEN);
    assert_pixel(&frame, 149, 75, [130, 125, 0, 255]);
    assert_pixel(&frame, 150, 20, [0, 0, 0, 255]);
}

#[test]
fn a_background_picture_covers_the_frame() {
    let Some(mut bench) = bench() else { return };
    let sha = store_png(bench.dir.path(), 2, 1, &RED_GREEN);
    let background = json!({ "kind": "image", "assetId": common::IMAGE_ASSET });
    let project = project(background, vec![], &sha, 2, 1);
    let frame = bench.render(&project);
    assert_pixel(&frame, 20, 50, RED);
    assert_pixel(&frame, 180, 50, GREEN);
}

#[test]
fn translucent_texels_are_premultiplied_and_contain_letterboxes() {
    let Some(mut bench) = bench() else { return };
    // One half-transparent white pixel, shown `contain` in a wide box: a square in the middle.
    let sha = store_png(bench.dir.path(), 1, 1, &[255, 255, 255, 128]);
    let element = picture(10, [0.0, 0.0, 200.0, 100.0], "contain", 0.0, true);
    let project = project(
        json!({ "kind": "color", "color": "#000000" }),
        vec![element],
        &sha,
        1,
        1,
    );
    let frame = bench.render(&project);
    assert_pixel(&frame, 100, 50, [128, 128, 128, 255]);
    assert_pixel(&frame, 20, 50, [0, 0, 0, 255]);
    assert_pixel(&frame, 180, 50, [0, 0, 0, 255]);
}

#[test]
fn rounded_corners_clip_the_picture() {
    let Some(mut bench) = bench() else { return };
    let sha = store_png(bench.dir.path(), 1, 1, &[255, 0, 0, 255]);
    let element = picture(10, [0.0, 0.0, 100.0, 100.0], "fill", 30.0, true);
    let project = project(json!({ "kind": "none" }), vec![element], &sha, 1, 1);
    let frame = bench.render(&project);
    assert_pixel(&frame, 2, 2, [0, 0, 0, 255]);
    assert_pixel(&frame, 50, 1, RED);
    assert_pixel(&frame, 12, 12, RED);
}

#[test]
fn a_missing_file_leaves_the_element_empty() {
    let Some(mut bench) = bench() else { return };
    let element = picture(10, [0.0, 0.0, 100.0, 100.0], "fill", 0.0, true);
    let project = project(json!({ "kind": "none" }), vec![element], &"0".repeat(64), 1, 1);
    let asset = project.asset(&common::IMAGE_ASSET.into()).expect("asset");
    assert_eq!(bench.compositor.texture_status(asset), TextureStatus::Missing);
    let frame = bench.render(&project);
    assert_pixel(&frame, 50, 50, [0, 0, 0, 255]);
}

/// Studio's revisions are timestamps in microseconds, so one edit moves the number by millions.
/// A picture still on screen must survive the edit, and one off screen goes after two edits.
#[test]
fn an_edit_keeps_the_picture_on_screen_however_far_the_revision_jumps() {
    let Some(mut bench) = bench() else { return };
    let sha = store_png(bench.dir.path(), 1, 1, &[255, 0, 0, 255]);
    let element = picture(10, [0.0, 0.0, 100.0, 100.0], "fill", 0.0, true);
    let project = project(json!({ "kind": "none" }), vec![element], &sha, 1, 1);
    let asset = project.asset(&common::IMAGE_ASSET.into()).expect("asset").clone();
    bench.render(&project);

    let size = Size::new(WIDTH, HEIGHT);
    let edit = 1_765_000_000_000_000;
    bench.compositor.update_textures(edit);
    assert_eq!(bench.compositor.texture_status(&asset), TextureStatus::Ready);
    let list = layout(&project, &project.scenes[0], size, &bench.compositor.media_sizes());
    let frame = bench.compositor.render(&list).expect("frame");
    assert_pixel(&frame, 50, 50, RED);

    // Two more edits without drawing the picture free it; asking again starts a new decode.
    bench.compositor.update_textures(edit + 2_000_000);
    bench.compositor.update_textures(edit + 5_000_000);
    assert_eq!(bench.compositor.texture_status(&asset), TextureStatus::Loading);
}

#[test]
fn an_animation_that_is_not_a_video_shows_its_first_frame() {
    let Some(mut bench) = bench() else { return };
    // Red on the left and green on the right in the first frame; all blue in the second.
    let blue = [0, 0, 255, 255, 0, 0, 255, 255];
    let sha = store_gif(bench.dir.path(), 2, 1, &[&RED_GREEN, &blue]);
    let mut element = picture(10, [0.0, 0.0, 200.0, 100.0], "fill", 0.0, true);
    element["type"] = json!("animation");
    element["sourceId"] = json!(ANIMATION_SOURCE);
    element["settings"] = json!({});
    let mut document = document_with(vec![scene(2, json!({ "kind": "none" }), vec![element], &[])]);
    let asset = common::IMAGE_ASSET;
    let source = document["project"]["sources"]
        .as_array_mut()
        .expect("sources")
        .iter_mut()
        .find(|source| source["id"] == ANIMATION_SOURCE)
        .expect("animation source");
    source["assetId"] = json!(asset);
    set_image_asset(&mut document, &sha, 2, 1);
    let project = parse(document);
    let frame = bench.render(&project);
    // Contained 2:1 in the 200x100 box: the whole box. Frames after the first never show.
    assert_pixel(&frame, 20, 50, RED);
    assert_pixel(&frame, 180, 50, GREEN);
}
