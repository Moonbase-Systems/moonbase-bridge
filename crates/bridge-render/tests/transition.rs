//! The held picture of a fade: capture, mix, and the cases where nothing is mixed.
//!
//! Without a GPU adapter the tests skip, as in `gpu.rs`.

mod common;

use std::time::{Duration, Instant};

use bridge_project::Project;
use bridge_render::{AssetDir, Compositor, Frame, Mix, Size, TextureStatus, layout};
use common::{
    HEIGHT, WIDTH, document_with, gpu, parse, picture, project_with, scene, set_image_asset, store_png, transform,
};
use serde_json::{Value, json};
use tokio::sync::watch;

const TEXT_SOURCE: &str = "00000000-0000-4000-8000-000000000013";
const PROBES: [(u32, u32); 3] = [(10, 10), (100, 50), (190, 90)];

fn color_scenes(first: &str, second: &str) -> Project {
    project_with(vec![
        scene(2, json!({ "kind": "color", "color": first }), vec![], &[]),
        scene(3, json!({ "kind": "color", "color": second }), vec![], &[]),
    ])
}

fn compositor() -> Option<Compositor> {
    Some(Compositor::new(gpu()?, Size::new(WIDTH, HEIGHT)))
}

/// Draws scene `which` of `project` as one frame and waits for it.
fn draw(compositor: &mut Compositor, project: &Project, which: usize, mix: Mix) -> Frame {
    let list = layout(
        project,
        &project.scenes[which],
        compositor.logical(),
        &compositor.media_sizes(),
    );
    let submitted = compositor.submit_mixed(&list, 0, mix).expect("frame").pop();
    compositor.flush().expect("flush").or(submitted).expect("a frame")
}

/// Every pixel of `frame` is within `slack` of `want`, alpha included.
#[track_caller]
fn assert_all_near(frame: &Frame, points: &[(u32, u32)], want: [u8; 4], slack: u8) {
    for &(x, y) in points {
        let got = frame.pixel(x, y);
        let off = got
            .iter()
            .zip(want)
            .map(|(got, want)| got.abs_diff(want))
            .max()
            .unwrap_or(0);
        assert!(off <= slack, "pixel ({x}, {y}) is {got:?}, want {want:?} +-{slack}");
    }
}

#[test]
fn a_capture_mixes_the_frame_before_into_the_next() {
    let Some(mut compositor) = compositor() else { return };
    let project = color_scenes("#ff0000", "#0000ff");
    let red = draw(&mut compositor, &project, 0, Mix::None);
    assert_all_near(&red, &PROBES, [255, 0, 0, 255], 0);

    let first = draw(&mut compositor, &project, 1, Mix::Capture { held: 0.75 });
    assert_all_near(&first, &PROBES, [191, 0, 64, 255], 1);
    // The next frames keep mixing the same held picture.
    let second = draw(&mut compositor, &project, 1, Mix::Held { held: 0.25 });
    assert_all_near(&second, &PROBES, [64, 0, 191, 255], 1);
    let plain = draw(&mut compositor, &project, 1, Mix::None);
    assert_all_near(&plain, &PROBES, [0, 0, 255, 255], 0);
}

#[test]
fn a_held_mix_without_a_capture_is_a_plain_frame() {
    let Some(mut compositor) = compositor() else { return };
    let project = color_scenes("#ff0000", "#0000ff");
    let frame = draw(&mut compositor, &project, 1, Mix::Held { held: 0.5 });
    assert_all_near(&frame, &PROBES, [0, 0, 255, 255], 0);
}

#[test]
fn a_resize_drops_the_held_picture() {
    let Some(mut compositor) = compositor() else { return };
    let project = color_scenes("#ff0000", "#0000ff");
    draw(&mut compositor, &project, 0, Mix::None);
    draw(&mut compositor, &project, 1, Mix::Capture { held: 0.5 });
    compositor.resize(Size::new(WIDTH / 2.0, HEIGHT / 2.0));
    let frame = draw(&mut compositor, &project, 1, Mix::Held { held: 0.5 });
    assert_eq!((frame.width, frame.height), (100, 50));
    assert_all_near(&frame, &[(5, 5), (50, 25), (95, 45)], [0, 0, 255, 255], 0);
}

#[test]
fn the_alpha_stays_opaque() {
    let Some(mut compositor) = compositor() else { return };
    let project = project_with(vec![
        scene(2, json!({ "kind": "none" }), vec![], &[]),
        scene(3, json!({ "kind": "color", "color": "#00ff00" }), vec![], &[]),
    ]);
    draw(&mut compositor, &project, 0, Mix::None);
    for held in [0.1, 0.5, 0.9] {
        let frame = draw(&mut compositor, &project, 1, Mix::Capture { held });
        for (x, y) in PROBES {
            assert_eq!(frame.pixel(x, y)[3], 255, "held {held} at ({x}, {y})");
        }
    }
}

/// A text element that is a red box: its text is empty.
fn text_box(id: u32, [x, y, width, height]: [f64; 4]) -> Value {
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": "Text",
        "parentGroupId": null,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "text",
        "sourceId": TEXT_SOURCE,
        "settings": {
            "text": "", "fontFamily": "Roboto", "fontSize": 48, "fontWeight": 400, "fontStyle": "normal",
            "color": "#ffffff", "textAlign": "left", "verticalAlign": "top", "lineHeight": 1.2,
            "letterSpacing": 0, "wrap": true, "overflow": "clip", "maxLines": null,
            "backgroundColor": "#ff0000", "backgroundOpacity": 1, "padding": 12,
            "strokeColor": null, "strokeWidth": 0, "shadow": null,
            "underline": false, "strikethrough": false, "sizing": "fixed"
        }
    })
}

#[test]
fn pictures_and_text_mix_over_the_held_frame_like_the_background() {
    let Some(mut compositor) = compositor() else { return };
    let dir = tempfile::tempdir().expect("dir");
    let (_arrivals, receiver) = watch::channel(0);
    compositor.set_assets(AssetDir {
        dir: dir.path().to_owned(),
        arrivals: receiver,
    });
    let sha = store_png(dir.path(), 1, 1, &[0, 255, 0, 255]);
    let mut document = document_with(vec![
        scene(2, json!({ "kind": "color", "color": "#ffffff" }), vec![], &[]),
        scene(
            3,
            json!({ "kind": "color", "color": "#0000ff" }),
            vec![
                picture(10, [0.0, 0.0, 100.0, 50.0], "fill", 0.0, false),
                text_box(11, [100.0, 50.0, 100.0, 50.0]),
            ],
            &[],
        ),
    ]);
    set_image_asset(&mut document, &sha, 1, 1);
    let project = parse(document);

    let asset = project.asset(&common::IMAGE_ASSET.into()).expect("image asset");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        compositor.update_textures(1);
        match compositor.texture_status(asset) {
            TextureStatus::Loading if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => break,
        }
    }

    draw(&mut compositor, &project, 0, Mix::None);
    let plain = draw(&mut compositor, &project, 1, Mix::None);
    assert_all_near(&plain, &[(50, 25)], [0, 255, 0, 255], 0);
    assert_all_near(&plain, &[(150, 75)], [255, 0, 0, 255], 0);
    assert_all_near(&plain, &[(150, 25)], [0, 0, 255, 255], 0);

    draw(&mut compositor, &project, 0, Mix::None);
    let mixed = draw(&mut compositor, &project, 1, Mix::Capture { held: 0.25 });
    // A quarter of white over each: the same share of the held picture inside and outside the element.
    assert_all_near(&mixed, &[(50, 25)], [64, 255, 64, 255], 1);
    assert_all_near(&mixed, &[(150, 75)], [255, 64, 64, 255], 1);
    assert_all_near(&mixed, &[(150, 25)], [64, 64, 255, 255], 1);
}
