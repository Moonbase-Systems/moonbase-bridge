//! Screens from a live source: pixels, new frames, missing frames, resizes, and padded rows.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bridge_platform::{
    LiveError, LiveSink, LiveStatus, Session, SessionFactory, SessionKey, SourceManager, VideoFrame,
};
use bridge_project::Project;
use bridge_render::{Compositor, Frame, Size, layout};
use common::{HEIGHT, WIDTH, assert_pixel, document_with, gpu, parse, scene, transform};
use serde_json::{Value, json};

const SCREEN_SOURCE: &str = "00000000-0000-4000-8000-000000000007";

/// Blue, in BGRA byte order.
const BLUE: [u8; 4] = [255, 0, 0, 255];
/// Red, in BGRA byte order.
const RED: [u8; 4] = [0, 0, 255, 255];

/// Sessions that wait for the test to publish frames.
#[derive(Default)]
struct Sinks(Mutex<HashMap<SessionKey, LiveSink>>);

struct Factory(Arc<Sinks>);

struct Open;

impl Session for Open {}

impl SessionFactory for Factory {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        self.0.0.lock().expect("sinks").insert(key.clone(), sink);
        Ok(Box::new(Open))
    }
}

struct Bench {
    compositor: Compositor,
    manager: Arc<SourceManager>,
    sinks: Arc<Sinks>,
}

fn bench() -> Option<Bench> {
    let mut compositor = Compositor::new(gpu()?, Size::new(WIDTH, HEIGHT));
    let sinks = Arc::new(Sinks::default());
    let manager = Arc::new(SourceManager::manual(
        Box::new(Factory(Arc::clone(&sinks))),
        std::time::Duration::from_secs(10),
        std::time::Duration::from_secs(2),
    ));
    compositor.set_sources(Arc::clone(&manager));
    Some(Bench {
        compositor,
        manager,
        sinks,
    })
}

fn screen(id: u32, [x, y, width, height]: [f64; 4], fit: &str) -> Value {
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": "Screen",
        "parentGroupId": null,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "screen",
        "sourceId": SCREEN_SOURCE,
        "settings": { "fitMode": fit, "cornerRadius": 0, "maskSourceId": null, "showCursor": true }
    })
}

fn project_with_screen(fit: &str) -> Project {
    parse(document_with(vec![scene(
        2,
        json!({ "kind": "color", "color": "#000000" }),
        vec![screen(10, [0.0, 0.0, 200.0, 100.0], fit)],
        &[],
    )]))
}

fn key() -> SessionKey {
    SessionKey::Display {
        id: "display-1".to_owned(),
        cursor: true,
    }
}

impl Bench {
    /// Follows the scene, lets the manager open sessions, and follows it again.
    fn settle(&mut self, project: &Project) {
        self.compositor.update_live(project, project.scenes.first());
        self.manager.sweep(Instant::now());
    }

    fn sink(&self) -> LiveSink {
        self.sinks
            .0
            .lock()
            .expect("sinks")
            .get(&key())
            .expect("session is open")
            .clone()
    }

    fn render(&mut self, project: &Project) -> Frame {
        self.compositor.update_live(project, project.scenes.first());
        let size = Size::new(WIDTH, HEIGHT);
        let list = layout(project, &project.scenes[0], size, &self.compositor.media_sizes());
        self.compositor.render(&list).expect("frame")
    }
}

/// A BGRA frame of `width` pixels in one row, `stride` bytes per row.
fn frame(seq: u64, pixels: &[[u8; 4]], stride: usize) -> VideoFrame {
    let mut data = vec![0xAB; stride];
    for (index, pixel) in pixels.iter().enumerate() {
        data[index * 4..index * 4 + 4].copy_from_slice(pixel);
    }
    VideoFrame::bgra(seq, 0, u32::try_from(pixels.len()).expect("width"), 1, stride, data)
}

#[test]
fn a_frame_draws_with_the_right_colors() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[BLUE, RED], 8));
    let frame = bench.render(&project);
    // BGRA bytes are blue on the left and red on the right.
    assert_pixel(&frame, 20, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 180, 50, [255, 0, 0, 255]);
}

#[test]
fn a_new_frame_replaces_the_texture() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[BLUE, BLUE], 8));
    assert_pixel(&bench.render(&project), 20, 50, [0, 0, 255, 255]);
    bench.sink().publish(frame(2, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 20, 50, [255, 0, 0, 255]);
}

#[test]
fn no_frame_is_an_empty_element() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    // Before the first frame.
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 0, 255]);
    bench.sink().publish(frame(1, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    // The device goes away: nothing is drawn, not the last picture.
    let sink = bench.sink();
    sink.clear_frame();
    sink.set_status(LiveStatus::Failed(LiveError {
        code: "device_lost",
        message: "unplugged".to_owned(),
    }));
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 0, 255]);
}

#[test]
fn a_frame_of_another_size_makes_a_new_texture() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[BLUE, BLUE], 8));
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 255, 255]);
    // Four pixels now: blue, blue, red, red. `fill` stretches the new size over the box.
    bench.sink().publish(frame(2, &[BLUE, BLUE, RED, RED], 16));
    let frame = bench.render(&project);
    assert_pixel(&frame, 20, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 180, 50, [255, 0, 0, 255]);
}

#[test]
fn rows_padded_beyond_the_pixels_are_read_with_their_stride() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    // Two pixels in a 64-byte row; the padding holds 0xAB bytes that must not show.
    let mut data = vec![0xAB; 64 * 2];
    for row in 0..2 {
        data[row * 64..row * 64 + 4].copy_from_slice(&BLUE);
        data[row * 64 + 4..row * 64 + 8].copy_from_slice(&RED);
    }
    bench.sink().publish(VideoFrame::bgra(1, 0, 2, 2, 64, data));
    let frame = bench.render(&project);
    assert_pixel(&frame, 20, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 180, 50, [255, 0, 0, 255]);
}

#[test]
fn contain_keeps_the_aspect_of_the_frame() {
    let Some(mut bench) = bench() else { return };
    // A 1:1 frame in a 2:1 box: a square in the middle, black bars either side.
    let project = project_with_screen("contain");
    bench.settle(&project);
    let data = [RED; 4].concat();
    bench.sink().publish(VideoFrame::bgra(1, 0, 2, 2, 8, data));
    let frame = bench.render(&project);
    assert_pixel(&frame, 100, 50, [255, 0, 0, 255]);
    assert_pixel(&frame, 10, 50, [0, 0, 0, 255]);
}

#[test]
fn a_frame_whose_bytes_are_too_short_is_ignored() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    bench.sink().publish(VideoFrame::bgra(2, 0, 2, 2, 8, vec![0; 8]));
    // The broken frame changes nothing: the last good picture stays.
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
}

#[test]
fn leaving_the_scene_releases_the_session_after_the_linger_time() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    assert_eq!(bench.manager.sessions().len(), 1);
    // A scene without the screen: the subscription is released, the session lingers.
    bench.compositor.update_live(&project, None);
    bench.manager.sweep(Instant::now() + std::time::Duration::from_secs(5));
    assert_eq!(bench.manager.sessions().len(), 1);
    bench.manager.sweep(Instant::now() + std::time::Duration::from_secs(11));
    assert_eq!(bench.manager.sessions().len(), 0);
}
