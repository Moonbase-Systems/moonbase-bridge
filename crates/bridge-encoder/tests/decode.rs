//! Video sessions against `fake-ffmpeg`: pacing, pausing, failures, and resuming.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use bridge_encoder::{Rate, VideoSessions};
use bridge_platform::{
    CapturePath, CpuReason, FramePixels, LiveError, LiveSink, LiveSource, LiveStatus, PixelFormat, Session,
    SessionFactory, SessionKey, SourceManager, Subscription, VideoFrame, VideoKey,
};
use pretty_assertions::assert_eq;

/// The sessions behind the video ones: this test has no devices.
struct NoDevices;

impl SessionFactory for NoDevices {
    fn open(&self, _: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        Err(LiveError {
            code: "unsupported",
            message: "no devices".to_owned(),
        })
    }
}

/// 25 frames per second.
const PERIOD_NS: u64 = 40_000_000;

struct Bench {
    dir: tempfile::TempDir,
    manager: SourceManager,
}

fn bench() -> Bench {
    bench_with(Some(PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))))
}

fn bench_with(ffmpeg: Option<PathBuf>) -> Bench {
    let dir = tempfile::tempdir().expect("dir");
    let sessions = VideoSessions::new(
        ffmpeg,
        dir.path().to_owned(),
        Box::new(NoDevices),
        Arc::new(AtomicU64::new(0)),
    );
    Bench {
        dir,
        manager: SourceManager::manual(Box::new(sessions), Duration::from_secs(10), Duration::from_secs(2)),
    }
}

fn digest(id: char) -> String {
    std::iter::repeat_n(id, 64).collect()
}

fn key(id: char) -> VideoKey {
    VideoKey {
        sha256: digest(id),
        start_ms: 0,
        end_ms: None,
        looping: false,
        rate_milli: 1000,
        fps: Rate::from_fps(25.0),
        restart_on_activate: false,
        autoplay: true,
        sound: false,
    }
}

impl Bench {
    fn store(&self, id: char, video: &str) {
        std::fs::write(self.dir.path().join(digest(id)), video).expect("video file");
    }

    /// The arguments of every decode of the video, without the probe.
    fn decodes(&self, id: char) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join(format!("{}.log", digest(id))))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.ends_with("pipe:1"))
            .map(str::to_owned)
            .collect()
    }

    fn play(&self, key: VideoKey) -> Subscription {
        let subscription = self.manager.acquire(SessionKey::Video(key));
        self.manager.sweep(Instant::now());
        subscription
    }
}

fn newest(source: &LiveSource) -> Option<Arc<VideoFrame>> {
    source.frames.borrow().clone()
}

/// The next frame after `seq`.
fn next_frame(source: &LiveSource, seq: u64) -> Arc<VideoFrame> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(frame) = newest(source)
            && frame.seq > seq
        {
            return frame;
        }
        assert!(
            Instant::now() < until,
            "no frame after {seq}: {:?}",
            *source.status.borrow()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Every new frame until none comes for half a second.
fn all_frames(source: &LiveSource) -> Vec<Arc<VideoFrame>> {
    let mut frames = vec![next_frame(source, 0)];
    let mut quiet = Instant::now();
    while quiet.elapsed() < Duration::from_millis(500) {
        if let Some(frame) = newest(source)
            && frame.seq > frames[frames.len() - 1].seq
        {
            frames.push(frame);
            quiet = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    frames
}

fn wait_until(what: &str, check: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn failure(source: &LiveSource) -> Option<LiveError> {
    match &*source.status.borrow() {
        LiveStatus::Failed(error) => Some(error.clone()),
        LiveStatus::Starting | LiveStatus::Live => None,
    }
}

#[test]
fn plays_at_its_rate_and_holds_the_last_frame() {
    let bench = bench();
    bench.store('a', "fake-video 64x36 frames=10 color=red");
    let video = bench.play(key('a'));
    let source = video.source();

    let frames = all_frames(source);
    assert_eq!(frames.len(), 10);
    for pair in frames.windows(2) {
        let gap = pair[1].captured_ns - pair[0].captured_ns;
        assert!(gap.abs_diff(PERIOD_NS) <= 5_000_000, "{gap} ns between two frames");
    }
    let last = &frames[9];
    assert_eq!((last.width, last.height), (64, 36));
    let FramePixels::Cpu { format, data, planes } = &last.pixels else {
        panic!("a frame in memory");
    };
    assert_eq!(
        (*format, data.len(), planes.len()),
        (PixelFormat::Nv12, 64 * 36 * 3 / 2, 2)
    );
    assert!(last.is_consistent());
    assert_eq!(*source.status.borrow(), LiveStatus::Live);
    assert_eq!(*source.path.borrow(), CapturePath::Cpu(CpuReason::DeviceMemory));
    assert_eq!(bench.decodes('a').len(), 1, "no restart without loop");
}

#[test]
fn alpha_is_decoded_as_premultiplied_bgra() {
    let bench = bench();
    bench.store('a', "fake-video 8x8 frames=2 color=red alpha");
    let video = bench.play(key('a'));

    let frame = next_frame(video.source(), 0);
    let FramePixels::Cpu { format, data, .. } = &frame.pixels else {
        panic!("a frame in memory");
    };
    assert_eq!((*format, &data[..4]), (PixelFormat::Bgra8, &[0, 0, 128, 128][..]));
    let decodes = bench.decodes('a');
    assert!(decodes[0].contains("-c:v libvpx-vp9 "), "{}", decodes[0]);
    assert!(decodes[0].contains("-pix_fmt bgra "), "{}", decodes[0]);
}

#[test]
fn a_video_nobody_shows_pauses_and_goes_on() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000");
    let video = bench.play(key('a'));
    let source = video.source().clone();
    next_frame(&source, 0);

    drop(video);
    std::thread::sleep(Duration::from_millis(100));
    let paused = newest(&source).expect("a frame");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(newest(&source).expect("a frame").seq, paused.seq, "it played on");

    let again = bench.play(key('a'));
    let next = next_frame(again.source(), paused.seq);
    assert_eq!(next.seq, paused.seq + 1, "goes on where it was");
    assert!(next.captured_ns >= paused.captured_ns + 300_000_000);
    assert_eq!(bench.decodes('a').len(), 1, "the same ffmpeg");
}

#[test]
fn restart_on_activate_starts_over() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000");
    let restarting = VideoKey {
        restart_on_activate: true,
        ..key('a')
    };
    let video = bench.play(restarting.clone());
    let source = video.source().clone();
    let first = next_frame(&source, 0);
    next_frame(&source, first.seq + 3);
    drop(video);

    let again = bench.play(restarting);
    wait_until("a second decode", || bench.decodes('a').len() == 2);
    next_frame(again.source(), newest(&source).map_or(0, |frame| frame.seq));
    assert!(!bench.decodes('a')[1].contains("-ss"), "from the start");
}

#[test]
fn a_crash_is_reported_and_the_video_goes_on_where_it_was() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=100 crash-after=5");
    let video = bench.play(key('a'));
    let source = video.source();

    wait_until("decode_failed", || failure(source).is_some());
    let error = failure(source).expect("failed");
    assert_eq!(error.code, "decode_failed");
    assert!(error.message.contains("Invalid data"), "{}", error.message);
    assert!(newest(source).is_none(), "no stale picture");

    let now = Instant::now();
    bench.manager.sweep(now);
    bench.manager.sweep(now + Duration::from_secs(3));
    wait_until("a second decode", || bench.decodes('a').len() == 2);
    // The fifth frame was the last one shown: four periods in.
    let second = &bench.decodes('a')[1];
    assert!(second.contains("-ss 0.160 "), "{second}");
}

#[test]
fn a_closed_video_resumes_where_it_stopped() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000");
    let video = bench.play(key('a'));
    let source = video.source().clone();
    let first = next_frame(&source, 0);
    next_frame(&source, first.seq + 4);
    drop(video);
    // Past the linger time: the decoder closes.
    bench.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(bench.manager.sessions().is_empty());

    let again = bench.play(key('a'));
    next_frame(again.source(), 0);
    let decodes = bench.decodes('a');
    assert_eq!(decodes.len(), 2);
    assert!(decodes[1].contains("-ss 0."), "{}", decodes[1]);
}

#[test]
fn a_trimmed_loop_starts_ffmpeg_again() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=3");
    let trimmed = VideoKey {
        start_ms: 1000,
        end_ms: Some(1120),
        looping: true,
        ..key('a')
    };
    let video = bench.play(trimmed);
    let first = next_frame(video.source(), 0);
    next_frame(video.source(), first.seq + 6);
    let decodes = bench.decodes('a');
    assert!(decodes.len() >= 3);
    for decode in &decodes {
        assert!(decode.contains("-ss 1.000 -to 1.120 -i "), "{decode}");
    }
}

#[test]
fn without_autoplay_the_first_frame_stays() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=100");
    let video = bench.play(VideoKey {
        autoplay: false,
        ..key('a')
    });
    assert_eq!(all_frames(video.source()).len(), 1);
}

#[test]
fn a_missing_file_is_looked_for_again() {
    let bench = bench();
    let video = bench.play(key('a'));
    let source = video.source();
    assert_eq!(failure(source).expect("failed").code, "asset_missing");

    bench.store('a', "fake-video 16x16 frames=3");
    bench.manager.sweep(Instant::now() + Duration::from_secs(3));
    next_frame(source, 0);
    assert_eq!(*source.status.borrow(), LiveStatus::Live);
}

#[test]
fn a_file_that_is_no_video_fails_to_decode() {
    let bench = bench();
    bench.store('a', "just text");
    let video = bench.play(key('a'));
    wait_until("decode_failed", || failure(video.source()).is_some());
    assert_eq!(failure(video.source()).expect("failed").code, "decode_failed");
}

#[test]
fn without_ffmpeg_videos_are_unsupported() {
    let bench = bench_with(None);
    bench.store('a', "fake-video 16x16");
    let video = bench.play(key('a'));
    assert_eq!(failure(video.source()).expect("failed").code, "unsupported");
}
