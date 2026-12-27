//! A film with sound that starts from the middle, through the real `ffmpeg` when there is one.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use bridge_encoder::{AviReader, Chunk, Rate, decode_args_for};
use bridge_platform::VideoKey;

const WIDTH: usize = 64;
const HEIGHT: usize = 48;
const PICTURE: usize = WIDTH * HEIGHT * 3 / 2;

/// Two seconds of picture at 30 fps and a tone.
fn make_clip(ffmpeg: &Path, clip: &Path) {
    let picture = format!("testsrc=size={WIDTH}x{HEIGHT}:rate=30:duration=2");
    let status = Command::new(ffmpeg)
        .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i", &picture])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
        .args(["-c:v", "mpeg4", "-c:a", "aac", "-f", "mp4"])
        .arg(clip)
        .status()
        .expect("ffmpeg starts");
    assert!(status.success(), "the clip is made");
}

/// The place where a film goes on is rarely on a picture. AVI has no time stamps: `ffmpeg` fills
/// a gap before the first picture with an empty one, which is not a picture Bridge can show.
#[test]
fn a_film_with_sound_goes_on_from_any_place_between_two_pictures() {
    let Some(ffmpeg) = bridge_encoder::locate(None) else {
        eprintln!("skipping: no ffmpeg");
        return;
    };
    let dir = tempfile::tempdir().expect("dir");
    let clip = dir.path().join("clip.mp4");
    make_clip(&ffmpeg, &clip);
    let key = VideoKey {
        sha256: "0".repeat(64),
        start_ms: 0,
        end_ms: None,
        looping: true,
        rate_milli: 1000,
        fps: Rate::from_fps(30.0),
        restart_on_activate: false,
        autoplay: true,
        sound: true,
        preview: false,
    };
    // Every 3 ms over two pictures, in the middle of the film.
    for millis in (1000..1067).step_by(3) {
        let mut child = Command::new(&ffmpeg)
            .args(decode_args_for(
                &clip,
                &key,
                Duration::from_millis(millis),
                false,
                None,
                true,
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("ffmpeg starts");
        let mut reader = AviReader::new(child.stdout.take().expect("stdout"), PICTURE);
        let mut pictures = 0;
        while let Some(chunk) = reader
            .next_chunk()
            .unwrap_or_else(|error| panic!("from {millis} ms: {error}"))
        {
            if matches!(chunk, Chunk::Picture(_)) {
                pictures += 1;
            }
        }
        assert!(child.wait().expect("ffmpeg ends").success(), "from {millis} ms");
        assert!((28..=30).contains(&pictures), "from {millis} ms: {pictures} pictures");
    }
}
