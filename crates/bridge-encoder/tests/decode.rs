//! Video sessions against `fake-ffmpeg`: pacing, pausing, failures, and resuming.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_encoder::{Rate, VideoSessions};
use bridge_platform::{
    Attachment, AudioKey, AudioLive, AudioManager, AudioReader, AudioSink, CapturePath, CpuReason, FilmAction,
    FilmHold, FilmState, FramePixels, LiveError, LiveSink, LiveSource, LiveStatus, MediaClock, NoAudioSessions,
    PixelFormat, Session, SessionFactory, SessionKey, SourceManager, Subscription, TickHint, VideoFrame, VideoKey,
    VisualSoundSessions, VisualSounds,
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
    manager: Arc<SourceManager>,
    /// Where the sound of videos goes. Only a bench made with [`bench_with_sound`] gives it to the
    /// sessions.
    sounds: VisualSounds,
    /// The newest Program tick, which a test moves like a renderer whose clock restarts.
    ticks: Arc<TickHint>,
}

fn bench() -> Bench {
    bench_with(Some(PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))), false)
}

/// Like [`bench`], and the sessions decode the sound of keys that ask for it.
fn bench_with_sound() -> Bench {
    bench_with(Some(PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))), true)
}

fn bench_with(ffmpeg: Option<PathBuf>, sound: bool) -> Bench {
    let dir = tempfile::tempdir().expect("dir");
    let sounds = VisualSounds::default();
    let ticks = Arc::new(TickHint::new());
    let mut sessions = VideoSessions::new(ffmpeg, dir.path().to_owned(), Box::new(NoDevices), Arc::clone(&ticks));
    if sound {
        sessions = sessions.with_sounds(sounds.clone());
    }
    Bench {
        dir,
        manager: Arc::new(SourceManager::manual(
            Box::new(sessions),
            Duration::from_secs(10),
            Duration::from_secs(2),
        )),
        sounds,
        ticks,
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
        preview: false,
    }
}

/// The key of a video whose sound the mix plays.
fn sound_key(id: char) -> VideoKey {
    VideoKey { sound: true, ..key(id) }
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
fn a_paused_film_stays_paused_when_the_consumers_come_and_go() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000");
    let video = bench.play(key('a'));
    let source = video.source().clone();
    next_frame(&source, 0);

    bench.manager.film(&key('a'), FilmAction::Pause);
    std::thread::sleep(Duration::from_millis(150));
    let paused = newest(&source).expect("a frame");
    // Nobody shows it, then somebody does: the operator's hold is not the consumers'.
    drop(video);
    let again = bench.play(key('a'));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(newest(&source).expect("a frame").seq, paused.seq, "it played on");

    bench.manager.film(&key('a'), FilmAction::Play);
    let next = next_frame(again.source(), paused.seq);
    assert_eq!(next.seq, paused.seq + 1, "goes on where it was");
    assert_eq!(bench.decodes('a').len(), 1, "the same ffmpeg");
}

#[test]
fn a_stop_shows_the_first_frame_only_and_play_goes_on_with_the_same_ffmpeg() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000");
    let video = bench.play(key('a'));
    let source = video.source().clone();
    let before = next_frame(&source, 0);
    next_frame(&source, before.seq + 5);

    bench.manager.film(&key('a'), FilmAction::Stop);
    let newest_before = newest(&source).expect("a frame").seq;
    let first = next_frame(&source, newest_before);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        newest(&source).expect("a frame").seq,
        first.seq,
        "only the first frame is shown"
    );
    assert_eq!(bench.decodes('a').len(), 2, "the stop started the film again");
    assert_eq!(
        bench.manager.film_states(),
        [(key('a'), FilmState::Held(FilmHold::Stopped))]
    );

    bench.manager.film(&key('a'), FilmAction::Play);
    let next = next_frame(&source, first.seq);
    assert_eq!(next.seq, first.seq + 1);
    assert_eq!(bench.decodes('a').len(), 2, "play went on with the same ffmpeg");
    assert!(bench.manager.film_states().is_empty());
}

#[test]
fn play_after_the_end_starts_the_film_again() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=5");
    let video = bench.play(key('a'));
    let source = video.source().clone();
    let frames = all_frames(&source);
    assert_eq!(frames.len(), 5);
    wait_until("the end is reported", || {
        bench.manager.film_states() == [(key('a'), FilmState::Ended)]
    });

    bench.manager.film(&key('a'), FilmAction::Play);
    let again = next_frame(&source, frames[4].seq);
    assert!(again.seq > frames[4].seq);
    assert_eq!(bench.decodes('a').len(), 2, "a second decode");
    wait_until("it ends again", || {
        bench.manager.film_states() == [(key('a'), FilmState::Ended)]
    });
    assert_eq!(
        newest(&source).expect("a frame").seq,
        frames[4].seq + 5,
        "all five frames came"
    );
}

#[test]
fn a_film_opened_held_shows_one_frame_and_waits() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000");
    bench.manager.film(&key('a'), FilmAction::Pause);
    let video = bench.play(key('a'));
    let first = next_frame(video.source(), 0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(newest(video.source()).expect("a frame").seq, first.seq);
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
    let bench = bench_with(None, false);
    bench.store('a', "fake-video 16x16");
    let video = bench.play(key('a'));
    assert_eq!(failure(video.source()).expect("failed").code, "unsupported");
}

// --- Sound ---------------------------------------------------------------------------------

/// The ring of the mixer that the audio session of a key registered, and what was read from it.
struct Ring {
    _attachment: Attachment,
    live: AudioLive,
    reader: Option<AudioReader>,
    /// The first channel of everything read so far. The fake decoder writes the position of a
    /// sound frame as its value.
    read: Vec<f32>,
}

impl Bench {
    /// What an audio session of `key` does when it opens: registers its sink.
    fn attach(&self, key: &VideoKey) -> Ring {
        let (sink, live) = AudioSink::new();
        Ring {
            _attachment: self.sounds.attach(SessionKey::Video(key.clone()), sink),
            live,
            reader: None,
            read: Vec::new(),
        }
    }
}

impl Ring {
    /// The reader, once the decoder opened the ring.
    fn reader(&mut self) -> &mut AudioReader {
        let until = Instant::now() + Duration::from_secs(5);
        while self.reader.is_none() {
            self.reader = self.live.take_reader();
            assert!(Instant::now() < until, "the decoder never opened the ring");
            std::thread::sleep(Duration::from_millis(2));
        }
        self.reader.as_mut().expect("a reader")
    }

    /// Reads all sound that is there. Mono: one value for each frame.
    fn drain(&mut self) {
        let mut buffer = vec![0.0; 4800];
        let mut taken = Vec::new();
        let reader = self.reader();
        loop {
            let frames = reader.read(&mut buffer);
            if frames == 0 {
                break;
            }
            taken.extend_from_slice(&buffer[..frames]);
        }
        self.read.extend(taken);
    }

    /// Where the first sample of the run is on the media clock, by the stamp of the newest packet
    /// and the frames written: the median of a few looks, because the writer stamps a packet a
    /// moment before it counts it.
    fn origin_ns(&mut self) -> u64 {
        let reader = self.reader();
        let mut looks = Vec::new();
        for _ in 0..9 {
            let written = reader.written_frames();
            let end = reader.last_packet_end_ns().expect("a stamp");
            if reader.written_frames() == written {
                looks.push(end.saturating_sub(written * 1_000_000_000 / 48_000));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        looks.sort_unstable();
        looks[looks.len() / 2]
    }
}

/// Whether `values` count up by one from `from`, as the fake decoder writes its sound.
#[expect(clippy::float_cmp, clippy::cast_precision_loss, reason = "whole numbers below 2^24")]
fn is_ramp(values: &[f32], from: usize) -> bool {
    values
        .iter()
        .enumerate()
        .all(|(at, value)| *value == (from + at) as f32)
}

/// Whether `values` are all zero.
fn is_silence(values: &[f32]) -> bool {
    values.iter().all(|value| *value == 0.0)
}

/// What the fake decoder wrote as the first byte of a picture: its number in the run, modulo 256.
fn number(frame: &VideoFrame) -> u8 {
    let FramePixels::Cpu { data, .. } = &frame.pixels else {
        panic!("a frame in memory");
    };
    data[0]
}

/// Every new picture for `time`: its number, `captured_ns`, and `seq`.
fn collect(source: &LiveSource, time: Duration) -> Vec<(u8, u64, u64)> {
    collect_reading(source, None, time)
}

/// [`collect`], and reads the ring meanwhile, so that it never fills up.
fn collect_reading(source: &LiveSource, mut ring: Option<&mut Ring>, time: Duration) -> Vec<(u8, u64, u64)> {
    let until = Instant::now() + time;
    let mut seen: Vec<(u8, u64, u64)> = Vec::new();
    while Instant::now() < until {
        if let Some(ring) = ring.as_deref_mut() {
            ring.drain();
        }
        if let Some(frame) = newest(source)
            && seen.last().is_none_or(|last| frame.seq > last.2)
        {
            seen.push((number(&frame), frame.captured_ns, frame.seq));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    seen
}

#[test]
fn a_video_with_sound_comes_as_one_avi_and_without_it_as_before() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=3 sound");
    bench.store('b', "fake-video 16x16 frames=3 sound");
    bench.store('c', "fake-video 16x16 frames=3");
    let _ring = bench.attach(&sound_key('a'));
    let with = bench.play(sound_key('a'));
    let without = bench.play(key('b'));
    let no_track = bench.play(sound_key('c'));
    for video in [&with, &without, &no_track] {
        all_frames(video.source());
    }
    let avi = bench.decodes('a');
    assert!(
        avi[0].contains("-f avi pipe:1") && avi[0].contains("min_hard_comp=0.005"),
        "{avi:?}"
    );
    // The key does not ask for sound, or the file has none: the arguments are the old ones.
    for id in ['b', 'c'] {
        let decodes = bench.decodes(id);
        assert!(
            decodes[0].contains("-an ") && decodes[0].ends_with("-f rawvideo pipe:1"),
            "{decodes:?}"
        );
        assert!(!decodes[0].contains("filter_complex"), "{decodes:?}");
    }
}

#[test]
fn the_first_sample_of_a_picture_has_the_time_of_that_picture() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=10 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let frames = all_frames(video.source());
    assert_eq!(frames.len(), 10);
    // Wait for the sound of the whole clip: 10 pictures of 40 ms.
    let until = Instant::now() + Duration::from_secs(5);
    while ring.reader().written_frames() < 19_200 {
        assert!(Instant::now() < until, "the sound did not come");
        std::thread::sleep(Duration::from_millis(5));
    }
    let origin = ring.origin_ns();
    // Picture 0 and sound frame 0 are the same moment: the picture is due at `captured_ns`.
    let drift = origin.abs_diff(frames[0].captured_ns);
    assert!(drift <= 1_000_000, "the sound starts {drift} ns from the picture");
    // And so are picture 5 and sound frame 5 * 1920.
    ring.drain();
    assert_eq!(ring.read.len(), 19_200, "no silence was added");
    assert!(is_ramp(&ring.read, 0), "a ramp in order");
    assert_eq!(frames[5].captured_ns - frames[0].captured_ns, 5 * PERIOD_NS);
}

#[test]
fn a_pause_stops_picture_and_sound_and_both_go_on_together() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let source = video.source().clone();
    let first = next_frame(&source, 0);
    next_frame(&source, first.seq + 6);
    let until = Instant::now() + Duration::from_secs(5);
    while ring.reader().written_frames() < 4800 {
        assert!(Instant::now() < until, "the sound did not come");
        std::thread::sleep(Duration::from_millis(5));
    }

    drop(video);
    std::thread::sleep(Duration::from_millis(150));
    let (picture, sound) = (newest(&source).expect("a frame").seq, ring.reader().written_frames());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(newest(&source).expect("a frame").seq, picture, "the picture went on");
    assert_eq!(ring.reader().written_frames(), sound, "the sound went on");

    let again = bench.play(sound_key('a'));
    next_frame(again.source(), picture + 5);
    let until = Instant::now() + Duration::from_secs(5);
    while ring.reader().written_frames() < sound + 4800 {
        assert!(Instant::now() < until, "the sound did not go on");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Both read one clock, so the first sample of the run is where picture 0 is, as before the pause.
    let frame = next_frame(again.source(), 0);
    let from_picture = frame.captured_ns - (frame.seq - 1) * PERIOD_NS;
    // The pause wrote 20 ms of silence after its faded packet. They are in the count of written
    // frames and not in the sound of the run, so the origin the count gives is that much early.
    let drift = (ring.origin_ns() + 20_000_000).abs_diff(from_picture);
    assert!(
        drift <= 2_000_000,
        "after the pause the sound is {drift} ns from the picture"
    );
    assert!(ring.reader().discontinuities() >= 1, "the pause was not marked");
}

#[test]
fn a_paused_film_makes_no_sound_when_the_consumers_come_and_go() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let source = video.source().clone();
    let first = next_frame(&source, 0);
    next_frame(&source, first.seq + 6);
    let until = Instant::now() + Duration::from_secs(5);
    while ring.reader().written_frames() < 4800 {
        assert!(Instant::now() < until, "the sound did not come");
        std::thread::sleep(Duration::from_millis(5));
    }

    bench.manager.film(&key('a'), FilmAction::Pause);
    std::thread::sleep(Duration::from_millis(200));
    let (picture, sound) = (newest(&source).expect("a frame").seq, ring.reader().written_frames());
    drop(video);
    let again = bench.play(sound_key('a'));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(newest(&source).expect("a frame").seq, picture, "the picture went on");
    assert_eq!(ring.reader().written_frames(), sound, "the sound went on");

    bench.manager.film(&key('a'), FilmAction::Play);
    next_frame(again.source(), picture + 3);
    let until = Instant::now() + Duration::from_secs(5);
    while ring.reader().written_frames() < sound + 2400 {
        assert!(Instant::now() < until, "the sound did not go on");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(bench.decodes('a').len(), 1, "the same ffmpeg");
}

#[expect(clippy::float_cmp, reason = "silence and the end of a fade are exactly zero")]
/// Asserts that `sound` ends with a packet that fades to zero and 20 ms of silence.
fn assert_ends_with_a_fade_and_silence(sound: &[f32], what: &str) {
    assert!(sound.len() >= 1440, "{what}: only {} frames", sound.len());
    let (body, silence) = sound.split_at(sound.len() - 960);
    assert!(
        silence.iter().all(|value| *value == 0.0),
        "{what}: the last 20 ms are not silent"
    );
    let fade = &body[body.len() - 480..];
    assert_eq!(fade[479], 0.0, "{what}: the fade does not reach zero");
    // The fake sound is a rising ramp, so a fade shows as a gain that falls to zero.
    let before = body[body.len() - 481];
    assert!(before > 0.0 && fade[0] > 0.0, "{what}: no sound before the fade");
    assert!(fade[240] < fade[0] * 0.6 && fade[240] > 0.0, "{what}: not a fade");
}

#[test]
fn a_pause_and_a_restart_end_the_sound_with_a_fade_and_20_ms_of_silence() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let source = video.source().clone();
    let first = next_frame(&source, 0);
    next_frame(&source, first.seq + 6);
    let until = Instant::now() + Duration::from_secs(5);
    while ring.reader().written_frames() < 4800 {
        assert!(Instant::now() < until, "the sound did not come");
        std::thread::sleep(Duration::from_millis(5));
    }

    bench.manager.film(&key('a'), FilmAction::Pause);
    std::thread::sleep(Duration::from_millis(200));
    ring.drain();
    assert_ends_with_a_fade_and_silence(&ring.read, "pause");
    ring.read.clear();

    // Play goes on, and a restart ends what plays in the same way.
    bench.manager.film(&key('a'), FilmAction::Play);
    let seen = newest(&source).expect("a frame").seq;
    next_frame(&source, seen + 8);
    bench.manager.film(&key('a'), FilmAction::Restart);
    std::thread::sleep(Duration::from_millis(60));
    ring.drain();
    let run: Vec<f32> = ring.read.clone();
    let silence_at = run
        // The last zero of the fade and 20 ms of silence.
        .windows(961)
        .position(|window| window.iter().all(|value| *value == 0.0))
        .expect("a silent stretch of 20 ms after the restart");
    assert_ends_with_a_fade_and_silence(&run[..silence_at + 961], "restart");
}

#[test]
fn missing_sound_does_not_stop_the_picture() {
    let bench = bench_with_sound();
    // The sound track ends after two packets of the stream.
    bench.store('a', "fake-video 16x16 frames=10 sound sound-frames=960");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let frames = all_frames(video.source());
    assert_eq!(frames.len(), 10);
    for pair in frames.windows(2) {
        let gap = pair[1].captured_ns - pair[0].captured_ns;
        assert!(gap.abs_diff(PERIOD_NS) <= 5_000_000, "{gap} ns between two frames");
    }
    ring.drain();
    // The track has 960 frames. What the picture needed after them is silence, never a wait.
    assert!(ring.read.len() >= 960, "{}", ring.read.len());
    assert!(is_ramp(&ring.read[..960], 0));
    assert!(is_silence(&ring.read[960..]));
}

#[test]
fn a_video_without_any_sound_in_the_stream_still_plays() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=10 sound sound-frames=0");
    let _ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    assert_eq!(all_frames(video.source()).len(), 10);
    assert_eq!(*video.source().status.borrow(), LiveStatus::Live);
}

#[test]
fn a_late_picture_is_dropped_while_the_sound_is_on_time() {
    let bench = bench_with_sound();
    // Pictures of 64 KiB hold the decoder back, so that it cannot run ahead of the clock. The
    // sound runs six pictures ahead of the picture, and picture 20 comes 600 ms late.
    bench.store(
        'a',
        "fake-video 256x256 frames=60 sound sound-lead=60 stall-at=20 stall-ms=400",
    );
    let _ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let seen = collect(video.source(), Duration::from_millis(3200));
    assert!(seen.len() > 30, "{} pictures", seen.len());
    // The clock was not moved: every picture sits on the grid of the first.
    let (first_number, first_time, _) = seen[0];
    assert_eq!(first_number, 0);
    for (index, captured, _) in &seen {
        let want = first_time + u64::from(*index) * PERIOD_NS;
        assert!(
            captured.abs_diff(want) <= 2_000_000,
            "picture {index} is {} ns off",
            captured.abs_diff(want)
        );
    }
    // Some pictures that came late were dropped.
    let numbers: Vec<u8> = seen.iter().map(|picture| picture.0).collect();
    assert!(
        numbers.windows(2).any(|pair| pair[1] > pair[0] + 1),
        "no picture was dropped: {numbers:?}"
    );
}

#[test]
fn a_late_picture_with_late_sound_delays_the_clock_as_before() {
    let bench = bench_with_sound();
    // The sound is not ahead of the picture: both stop for 600 ms.
    bench.store('a', "fake-video 256x256 frames=60 sound stall-at=20 stall-ms=600");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let seen = collect(video.source(), Duration::from_millis(3200));
    let (_, first_time, _) = seen[0];
    let shift = |(index, captured, _): &(u8, u64, u64)| *captured - first_time - u64::from(*index) * PERIOD_NS;
    let before = seen
        .iter()
        .filter(|picture| picture.0 < 19)
        .map(shift)
        .max()
        .unwrap_or(0);
    let after = seen
        .iter()
        .filter(|picture| picture.0 > 24 && picture.0 < 50)
        .map(shift)
        .collect::<Vec<_>>();
    assert!(before <= 2_000_000, "{before}");
    assert!(!after.is_empty());
    // The pictures after the stall sit one delay later than the grid, all by the same.
    assert!(after.iter().all(|late| *late >= 100_000_000), "{after:?}");
    let spread = after.iter().max().unwrap_or(&0) - after.iter().min().unwrap_or(&0);
    assert!(spread <= 4_000_000, "{after:?}");
    assert!(ring.reader().discontinuities() >= 1, "the sound was not told");
}

#[test]
fn without_a_sink_the_picture_plays_and_a_sink_that_comes_later_gets_the_sound() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    // No audio session has registered its sink yet.
    let video = bench.play(sound_key('a'));
    let source = video.source().clone();
    let first = next_frame(&source, 0);
    let later = next_frame(&source, first.seq + 10);
    assert!(later.seq > first.seq);
    assert!(failure(&source).is_none());

    let mut ring = bench.attach(&sound_key('a'));
    let until = Instant::now() + Duration::from_secs(5);
    while ring.reader().written_frames() < 960 {
        assert!(Instant::now() < until, "the sound did not come");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(failure(&source).is_none());
    next_frame(&source, later.seq + 10);
}

#[test]
fn a_sink_registered_again_gets_a_ring_of_its_own() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut first = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    next_frame(video.source(), 0);
    let until = Instant::now() + Duration::from_secs(5);
    while first.reader().written_frames() < 960 {
        assert!(Instant::now() < until, "the sound did not come");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(first);
    let mut second = bench.attach(&sound_key('a'));
    let until = Instant::now() + Duration::from_secs(5);
    while second.reader().written_frames() < 960 {
        assert!(Instant::now() < until, "the sound did not reach the new sink");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(failure(video.source()).is_none());
}

#[test]
fn a_looping_video_loops_its_sound_with_its_picture() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=5 sound");
    let mut ring = bench.attach(&VideoKey {
        looping: true,
        ..sound_key('a')
    });
    let video = bench.play(VideoKey {
        looping: true,
        ..sound_key('a')
    });
    // Starting `ffmpeg` twice takes most of a second on Windows: the time counts from the picture.
    next_frame(video.source(), 0);
    let seen = collect(video.source(), Duration::from_millis(900));
    // Pictures go 0 to 4 and again, and the sound goes on from its end into the next loop.
    assert!(seen.iter().any(|picture| picture.0 == 4));
    assert!(seen.windows(2).any(|pair| pair[0].0 == 4 && pair[1].0 == 0), "{seen:?}");
    ring.drain();
    assert!(ring.read.len() > 2 * 9600, "{}", ring.read.len());
    assert!(is_ramp(&ring.read, 0), "a ramp that goes on");
    assert_eq!(bench.decodes('a').len(), 1, "ffmpeg loops the file itself");
}

#[test]
fn a_trimmed_loop_goes_on_in_the_same_ring() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=3 sound");
    let trimmed = VideoKey {
        start_ms: 1000,
        end_ms: Some(1120),
        looping: true,
        ..sound_key('a')
    };
    let mut ring = bench.attach(&trimmed);
    let video = bench.play(trimmed);
    let first = next_frame(video.source(), 0);
    next_frame(video.source(), first.seq + 9);
    assert!(bench.decodes('a').len() >= 3);
    ring.drain();
    // Each run starts its sound again from 0, so the ring got three or more short runs and was
    // told that it jumped. It was opened once.
    assert!(ring.reader().discontinuities() >= 2);
    assert!(ring.reader().written_frames() >= 3 * 5760 - 480);
    assert!(!ring.reader().is_abandoned());
}

#[test]
fn closing_the_session_ends_the_threads_and_the_child() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=5 sound");
    let looping = VideoKey {
        looping: true,
        ..sound_key('a')
    };
    let mut ring = bench.attach(&looping);
    let video = bench.play(looping);
    let first = next_frame(video.source(), 0);
    next_frame(video.source(), first.seq + 3);
    ring.reader();
    let alive = |bench: &Bench| {
        std::fs::read_to_string(bench.dir.path().join(format!("{}.alive", digest('a')))).unwrap_or_default()
    };
    // The child empties the file each time it writes it, so one look can find nothing.
    wait_until("the child writes", || !alive(&bench).is_empty());

    drop(video);
    let (done, closed) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // Past the linger time: the session closes, and closing waits for its threads.
            bench.manager.sweep(Instant::now() + Duration::from_secs(11));
            let _ = done.send(());
        });
        closed
            .recv_timeout(Duration::from_secs(10))
            .expect("the session closed");
    });
    assert!(bench.manager.sessions().is_empty());
    assert!(ring.reader().is_abandoned(), "the writer is gone");
    // The child is gone: it writes no more.
    let before = alive(&bench);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(alive(&bench), before, "the child still writes");
}

#[test]
fn a_picture_of_the_wrong_length_in_the_stream_is_a_decode_error() {
    let bench = bench_with_sound();
    // The probe says 16x16, the stream is cut into pictures of that size, and this one is not.
    bench.store('a', "fake-video 16x16 frames=10 sound short-picture-at=4");
    let _ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    wait_until("decode_failed", || failure(video.source()).is_some());
    assert_eq!(failure(video.source()).expect("failed").code, "decode_failed");
}

// --- The phase of the pictures ---------------------------------------------------------------

/// Where `time_ns` lies against the phase pictures keep: half a period before a tick of the grid
/// that has `tick_ns` on it. In `-period/2..period/2`.
fn phase_off(time_ns: u64, tick_ns: u64) -> i64 {
    let period = PERIOD_NS.cast_signed();
    let off = (time_ns.cast_signed() - tick_ns.cast_signed() + period / 2).rem_euclid(period);
    if off >= period / 2 { off - period } else { off }
}

/// A tick at `phase_ms` into a grid of the clip's period, near now.
fn tick_at(phase_ms: u64) -> u64 {
    let now = MediaClock::now_ns();
    now - now % PERIOD_NS + phase_ms * 1_000_000
}

impl Bench {
    /// Tells the decoders of a tick on a grid of the clip's period.
    fn tick(&self, planned_ns: u64) {
        self.ticks.publish(planned_ns, PERIOD_NS);
    }
}

#[test]
fn pictures_keep_their_phase_when_the_renderers_clock_restarts() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let first_tick = tick_at(3);
    bench.tick(first_tick);
    let video = bench.play(sound_key('a'));
    let source = video.source().clone();
    // The decoder is running: its start is not what this measures.
    next_frame(&source, 0);
    let before = collect_reading(&source, Some(&mut ring), Duration::from_millis(600));
    assert!(before.len() >= 10, "{} pictures", before.len());
    for (number, captured, _) in &before {
        let off = phase_off(*captured, first_tick);
        assert!(off.abs() <= 1_000_000, "picture {number} is {off} ns off its phase");
    }
    // A clean start has nothing to correct, and the ring had no jump but its first.
    assert_eq!(ring.reader().discontinuities(), 0, "a steady tick moved the run");

    // The renderer's clock restarts with another phase, 13 ms later.
    let second_tick = first_tick + 13_000_000;
    bench.tick(second_tick);
    let meanwhile = collect_reading(&source, Some(&mut ring), Duration::from_millis(150));
    assert!(!meanwhile.is_empty());
    let after = collect_reading(&source, Some(&mut ring), Duration::from_millis(600));
    assert!(after.len() >= 10, "{} pictures", after.len());
    for (number, captured, _) in &after {
        let off = phase_off(*captured, second_tick);
        assert!(
            off.abs() <= 1_000_000,
            "after the restart picture {number} is {off} ns off its phase"
        );
    }
    // The same tick, many pictures: one correction and the sound told so, once.
    assert_eq!(ring.reader().discontinuities(), 1, "not exactly one correction");
    // Picture and sound moved together: the first sample is still where picture 0 is.
    let (number, captured, _) = *after.last().expect("a picture");
    let from_picture = captured - u64::from(number) * PERIOD_NS;
    let drift = ring.origin_ns().abs_diff(from_picture);
    assert!(
        drift <= 2_000_000,
        "the sound is {drift} ns from the picture after the correction"
    );
    // Not by more than a period: no picture was lost or shown twice.
    let gaps: Vec<u64> = after.windows(2).map(|pair| pair[1].1 - pair[0].1).collect();
    assert!(gaps.iter().all(|gap| gap.abs_diff(PERIOD_NS) <= 2_000_000), "{gaps:?}");
}

#[test]
fn a_tick_that_jitters_inside_the_band_moves_nothing() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let base = tick_at(3);
    bench.tick(base);
    let video = bench.play(sound_key('a'));
    // The jitter comes while the decoder runs, not before its start.
    next_frame(video.source(), 0);
    // 4 ms either way is inside an eighth of 40 ms (5 ms).
    for jitter in [4_000_000_i64, -4_000_000, 2_000_000, -3_000_000] {
        bench.tick(base.saturating_add_signed(jitter));
        std::thread::sleep(Duration::from_millis(120));
    }
    next_frame(video.source(), 0);
    assert_eq!(ring.reader().discontinuities(), 0);
}

#[test]
fn a_clip_off_the_grid_of_the_ticks_is_not_moved() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    // A Program at 30 fps and a clip at 25.
    bench.ticks.publish(tick_at(3), 33_333_333);
    let video = bench.play(sound_key('a'));
    next_frame(video.source(), 0);
    bench.ticks.publish(tick_at(3) + 11_000_000, 33_333_333);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ring.reader().discontinuities(), 0);
    // A hint without a period is no grid either.
    bench.ticks.publish(tick_at(3) + 7_000_000, 0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ring.reader().discontinuities(), 0);
}

#[test]
fn a_paused_run_is_aligned_again_when_it_goes_on() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let tick = tick_at(3);
    bench.tick(tick);
    let video = bench.play(sound_key('a'));
    let source = video.source().clone();
    next_frame(&source, 5);
    drop(video);
    // A pause of an arbitrary length (not a whole number of periods) moves the phase.
    std::thread::sleep(Duration::from_millis(257));
    let again = bench.play(sound_key('a'));
    std::thread::sleep(Duration::from_millis(200));
    let pictures = collect(again.source(), Duration::from_millis(500));
    assert!(pictures.len() >= 8);
    // The grid of ticks goes on in the same phase while the run was paused.
    for (number, captured, _) in &pictures {
        let off = phase_off(*captured, tick);
        assert!(off.abs() <= 1_000_000, "picture {number} is {off} ns off its phase");
    }
    let _ = ring.reader().discontinuities();
}

// --- The mix alone ---------------------------------------------------------------------------

impl Bench {
    /// The mix as the audio session of a film sees it: it registers its sink and holds the picture.
    fn mix(&self) -> AudioManager {
        self.sounds.set_pictures(&self.manager);
        AudioManager::manual(
            Box::new(VisualSoundSessions::new(self.sounds.clone(), Box::new(NoAudioSessions))),
            Duration::from_secs(10),
            Duration::from_secs(2),
        )
    }
}

/// Opens what the mix asked for, on both managers, as their threads would.
fn sweep_both(bench: &Bench, mix: &AudioManager) {
    mix.sweep(Instant::now());
    bench.manager.sweep(Instant::now());
}

/// The ring of the mix's session, once the decoder opened it.
fn ring_of(sound: &bridge_platform::AudioSubscription) -> AudioReader {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(reader) = sound.live().take_reader() {
            return reader;
        }
        assert!(Instant::now() < until, "the decoder never opened the ring");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_mix_alone_decodes_and_plays_a_film_the_renderer_does_not_show() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mix = bench.mix();
    let sound = mix.acquire(AudioKey::Video(sound_key('a')));
    sweep_both(&bench, &mix);
    let reader = ring_of(&sound);
    wait_until("no sound without a renderer", || reader.written_frames() >= 9600);
    assert_eq!(bench.decodes('a').len(), 1);

    // The renderer joins: the same decoder, no restart, and no jump in the sound.
    let renderer = bench.play(sound_key('a'));
    next_frame(renderer.source(), 0);
    let written = reader.written_frames();
    wait_until("the sound stopped when the renderer joined", || {
        reader.written_frames() >= written + 4800
    });
    assert_eq!(bench.decodes('a').len(), 1, "a second decoder");
    assert_eq!(reader.discontinuities(), 0);
    // It leaves, and the film plays on for the mix.
    drop(renderer);
    bench.manager.sweep(Instant::now());
    let written = reader.written_frames();
    wait_until("the sound stopped when the renderer left", || {
        reader.written_frames() >= written + 4800
    });
    assert_eq!(bench.decodes('a').len(), 1);
    assert_eq!(reader.discontinuities(), 0);
}

#[test]
fn a_film_the_mix_lets_go_of_pauses_at_once_and_one_the_renderer_still_shows_does_not() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mix = bench.mix();
    let sound = mix.acquire(AudioKey::Video(sound_key('a')));
    sweep_both(&bench, &mix);
    let reader = ring_of(&sound);
    wait_until("no sound", || reader.written_frames() >= 4800);

    // Hidden: the mix lets go and nobody else holds it. Silent and paused, not after a linger time.
    drop(sound);
    std::thread::sleep(Duration::from_millis(150));
    let held = reader.written_frames();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(reader.written_frames(), held, "a film nobody shows went on");

    // Shown again: the same decoder goes on, into the new ring the mix gets for the key.
    let again = mix.acquire(AudioKey::Video(sound_key('a')));
    sweep_both(&bench, &mix);
    let reader = ring_of(&again);
    wait_until("the film did not go on", || reader.written_frames() >= 4800);
    assert_eq!(bench.decodes('a').len(), 1);
    drop(again);

    // The renderer shows it while the mix lets go: it goes on.
    let renderer = bench.play(sound_key('a'));
    let seq = next_frame(renderer.source(), 0).seq;
    next_frame(renderer.source(), seq + 5);
}

#[test]
fn a_film_without_its_file_tells_the_mix_and_is_not_started_before_the_file_comes() {
    let bench = bench_with_sound();
    let mix = bench.mix();
    let sound = mix.acquire(AudioKey::Video(sound_key('a')));
    sweep_both(&bench, &mix);
    // The decoder could not start: the sink of the film's sound says so, for the mix to report.
    wait_until(
        "the sound's sink never heard of the missing file",
        || matches!(&*sound.live().status.borrow(), LiveStatus::Failed(error) if error.code == "asset_missing"),
    );
    assert!(bench.decodes('a').is_empty());

    // The file arrives (Studio uploads it after the report): the film starts from its beginning.
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let later = Instant::now() + Duration::from_secs(5);
    // The mix closes the failed session and opens it again after its retry time.
    mix.sweep(later);
    mix.sweep(later + Duration::from_secs(3));
    bench.manager.sweep(later + Duration::from_secs(4));
    let reader = ring_of(&sound);
    wait_until("no sound after the file came", || reader.written_frames() >= 4800);
    let decodes = bench.decodes('a');
    assert_eq!(decodes.len(), 1);
    assert!(
        !decodes[0].contains("-ss"),
        "the once-run was used up before the file: {decodes:?}"
    );
}

#[test]
fn a_film_that_does_not_decode_tells_the_mix_too() {
    let bench = bench_with_sound();
    bench.store('a', "just text");
    let mix = bench.mix();
    let sound = mix.acquire(AudioKey::Video(sound_key('a')));
    sweep_both(&bench, &mix);
    wait_until(
        "the sound's sink never heard of the failure",
        || matches!(&*sound.live().status.borrow(), LiveStatus::Failed(error) if error.code == "decode_failed"),
    );
}

// --- Position in the film ------------------------------------------------------------------

impl Bench {
    /// The arguments of every measurement of the loop period of the video.
    fn periods(&self, id: char) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join(format!("{}.period.log", digest(id))))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// The position in the film of the sound written 30 ms ago, in milliseconds.
fn position(ring: &Ring) -> Option<f64> {
    ring.live
        .film_clock()
        .position_ms(MediaClock::now_ns().saturating_sub(30_000_000))
}

/// Waits for a position, and returns it with the time it was asked for.
fn wait_position(ring: &Ring) -> (f64, u64) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let at = MediaClock::now_ns().saturating_sub(30_000_000);
        if let Some(position) = ring.live.film_clock().position_ms(at) {
            return (position, at);
        }
        assert!(Instant::now() < until, "no position came");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_film_that_plays_once_has_a_position_and_no_period_is_measured() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=100 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    next_frame(video.source(), 0);
    ring.reader();
    let (position, at) = wait_position(&ring);
    ring.drain();
    let origin = ring.origin_ns();
    let truth = ms_between(origin, at);
    assert!((position - truth).abs() < 5.0, "{position} ms against {truth} ms");
    std::thread::sleep(Duration::from_millis(1000));
    assert!(bench.periods('a').is_empty(), "a film that plays once needs no period");
}

#[test]
fn a_loop_has_a_position_only_when_its_period_is_measured_and_wraps_at_it() {
    let bench = bench_with_sound();
    // 5 pictures, but the loop is 9 000 ticks off the sound's length: 187.5 ms.
    bench.store('a', "fake-video 16x16 frames=5 sound period-samples=9000");
    let key = VideoKey {
        looping: true,
        ..sound_key('a')
    };
    let mut ring = bench.attach(&key);
    let video = bench.play(key);
    next_frame(video.source(), 0);
    ring.reader();
    let (position, at) = wait_position(&ring);
    ring.drain();
    let origin = ring.origin_ns();
    let truth = (ms_between(origin, at)) % 187.5;
    let off = (position - truth).abs();
    // The origin has its own jitter, and the wrap may fall between the two.
    assert!(off < 5.0 || (187.5 - off) < 5.0, "{position} ms against {truth} ms");
    assert!((0.0..187.5).contains(&position), "{position}");
    assert_eq!(bench.periods('a').len(), 1, "one measurement: {:?}", bench.periods('a'));
    // One run, in one ring, with positions that wrap and never leave the loop.
    for _ in 0..40 {
        if let Some(position) = position_of(&ring) {
            assert!((0.0..187.5).contains(&position), "{position}");
        }
        std::thread::sleep(Duration::from_millis(13));
    }
}

/// Milliseconds from `from` to `to` on the media clock.
#[expect(clippy::cast_precision_loss, reason = "a few seconds in nanoseconds")]
fn ms_between(from: u64, to: u64) -> f64 {
    (to - from) as f64 / 1e6
}

fn position_of(ring: &Ring) -> Option<f64> {
    position(ring)
}

#[test]
fn the_first_loop_has_a_position_before_the_period_is_known_and_only_the_first() {
    let bench = bench_with_sound();
    // One second, so the first 800 ms are surely the first loop. The measurement never ends.
    bench.store('a', "fake-video 16x16 frames=25 sound period-hang=1");
    let key = VideoKey {
        looping: true,
        ..sound_key('a')
    };
    let mut ring = bench.attach(&key);
    let video = bench.play(key);
    next_frame(video.source(), 0);
    ring.reader();
    let (position, at) = wait_position(&ring);
    ring.drain();
    let origin = ring.origin_ns();
    let truth = ms_between(origin, at);
    assert!((position - truth).abs() < 5.0, "{position} ms against {truth} ms");
    // Past the first loop nobody knows where the film is.
    while ms_between(origin, MediaClock::now_ns()) < 1_000.0 {
        ring.drain();
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..30 {
        ring.drain();
        assert_eq!(position_of(&ring), None);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_loop_whose_period_cannot_be_measured_has_no_position() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=5 sound period-fail=1");
    let key = VideoKey {
        looping: true,
        ..sound_key('a')
    };
    let mut ring = bench.attach(&key);
    let video = bench.play(key);
    next_frame(video.source(), 0);
    ring.reader();
    let until = Instant::now() + Duration::from_secs(5);
    while bench.periods('a').is_empty() {
        assert!(Instant::now() < until, "no measurement started");
        std::thread::sleep(Duration::from_millis(10));
    }
    for _ in 0..60 {
        ring.drain();
        assert_eq!(position(&ring), None);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(bench.periods('a').len(), 1, "a failed measurement is not tried again");
}

#[test]
fn a_film_without_sound_is_not_measured() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=5");
    let key = VideoKey {
        looping: true,
        ..sound_key('a')
    };
    let _ring = bench.attach(&key);
    let video = bench.play(key);
    next_frame(video.source(), 0);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(bench.periods('a').is_empty());
}

#[test]
fn a_pause_takes_the_position_away_and_play_goes_on_from_where_it_was() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    next_frame(video.source(), 0);
    ring.reader();
    wait_position(&ring);
    std::thread::sleep(Duration::from_millis(300));
    bench.manager.film(&key('a'), FilmAction::Pause);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(position(&ring), None, "a paused film has no position");
    // The sound written just before the pause was played, but the run is over: not claimed.
    let before_the_pause = MediaClock::now_ns().saturating_sub(150_000_000);
    assert_eq!(
        ring.live.film_clock().position_ms(before_the_pause),
        None,
        "the run was not cleared by the pause"
    );
    std::thread::sleep(Duration::from_millis(400));
    bench.manager.film(&key('a'), FilmAction::Play);
    let (position, _) = wait_position(&ring);
    // The sound went on from where it stopped: under 600 ms of film were played before the pause,
    // and the 400 ms of the pause did not count.
    assert!(position < 750.0, "{position} ms after a pause of 400 ms");
    assert!(position > 0.0);
}

#[test]
fn a_restart_gives_no_position_until_the_new_run_is_heard_and_then_starts_near_zero() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    next_frame(video.source(), 0);
    ring.reader();
    std::thread::sleep(Duration::from_millis(600));
    assert!(position(&ring).expect("a position") > 400.0);
    bench.manager.film(&key('a'), FilmAction::Restart);
    let until = Instant::now() + Duration::from_secs(5);
    let mut seen_gap = false;
    loop {
        ring.drain();
        match position(&ring) {
            None => seen_gap = true,
            Some(position) if position < 300.0 => break,
            // The old run's sound is not claimed to be the new run's.
            Some(position) => assert!(position > 400.0 && !seen_gap, "{position} after a restart"),
        }
        assert!(Instant::now() < until, "the new run never had a position");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn closing_the_session_ends_a_measurement_that_hangs() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=5 sound period-hang=1");
    let key = VideoKey {
        looping: true,
        ..sound_key('a')
    };
    let mut ring = bench.attach(&key);
    let video = bench.play(key);
    next_frame(video.source(), 0);
    ring.reader();
    let until = Instant::now() + Duration::from_secs(5);
    while bench.periods('a').is_empty() {
        assert!(Instant::now() < until, "no measurement started");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(video);
    let (done, closed) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            bench.manager.sweep(Instant::now() + Duration::from_secs(11));
            let _ = done.send(());
        });
        closed
            .recv_timeout(Duration::from_secs(10))
            .expect("the session closed without waiting for the measurement");
    });
}

#[test]
fn a_film_resumed_from_a_seek_reports_the_position_in_the_file() {
    let bench = bench_with_sound();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let mut ring = bench.attach(&sound_key('a'));
    let video = bench.play(sound_key('a'));
    let source = video.source().clone();
    let first = next_frame(&source, 0);
    next_frame(&source, first.seq + 20);
    wait_position(&ring);
    drop(video);
    // Past the linger time: the session closes and the film remembers where it stopped, 0.8 s on.
    bench.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(bench.manager.sessions().is_empty());
    assert_eq!(
        ring.live.film_clock().position_ms(MediaClock::now_ns()),
        None,
        "a closed film has none"
    );
    let _again = bench.play(sound_key('a'));
    ring.reader();
    let (position, _) = wait_position(&ring);
    let decodes = bench.decodes('a');
    assert_eq!(decodes.len(), 2);
    assert!(decodes[1].contains("-ss 0."), "{}", decodes[1]);
    // It starts at the seek, and the run has played for a moment only.
    assert!(position > 600.0 && position < 1500.0, "{position}");
}

// --- Switching the sound of a film --------------------------------------------------------------

/// Where in the file a decode starts, from its `-ss`. Zero without one.
fn seek_of(decode: &str) -> f64 {
    let mut words = decode.split_whitespace();
    while let Some(word) = words.next() {
        if word == "-ss" {
            return words
                .next()
                .and_then(|value| value.parse().ok())
                .expect("a number after -ss");
        }
    }
    0.0
}

/// The place in the file of a picture of the first run of a film of 25 pictures per second: the
/// frame numbers of a bench start at 1.
#[expect(clippy::cast_precision_loss, reason = "a few hundred frames")]
fn place_of(frame: &VideoFrame) -> f64 {
    (frame.seq - 1) as f64 * 0.04
}

#[test]
fn sound_switched_while_playing_goes_on_from_the_place() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let off = bench.play(key('a'));
    let first = next_frame(off.source(), 0);
    let shown = next_frame(off.source(), first.seq + 5);
    let place = place_of(&shown);

    // The renderer asks for the other sound, and lets go of the old one after.
    let _on = bench.play(sound_key('a'));
    drop(off);
    // The manager shows the old picture at once: the new decode is what is waited for.
    wait_until("a second decode", || bench.decodes('a').len() == 2);

    let decodes = bench.decodes('a');
    let seek = seek_of(&decodes[1]);
    assert!(seek >= place - 0.001, "the film went back to {seek} s from {place} s");
    assert!(seek < place + 1.0, "the film went on to {seek} s from {place} s");
}

#[test]
fn an_old_session_that_closes_late_does_not_move_the_film_back() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let off = bench.play(key('a'));
    let first = next_frame(off.source(), 0);
    next_frame(off.source(), first.seq + 3);

    let on = bench.manager.acquire(SessionKey::Video(sound_key('a')));
    bench.manager.sweep(Instant::now());
    drop(off);
    let begun = next_frame(on.source(), 0);
    let shown = next_frame(on.source(), begun.seq + 15);
    // Where the second session is: where it began and the pictures since. A first picture handed
    // over by the manager makes this one picture too high, which is why there is a picture's leeway.
    #[expect(clippy::cast_precision_loss, reason = "a few frames")]
    let place = seek_of(&bench.decodes('a')[1]) + (shown.seq - begun.seq) as f64 * 0.04 - 0.04;

    // The idle session closes only now, long after the new one went past its place.
    bench.manager.sweep(Instant::now() + Duration::from_secs(11));
    let _again = bench.play(key('a'));
    wait_until("a third decode", || bench.decodes('a').len() == 3);
    let seek = seek_of(&bench.decodes('a')[2]);
    assert!(seek >= place - 0.001, "the film went back to {seek} s from {place} s");
}

#[test]
fn sound_switched_on_an_ended_film_stays_ended() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=5 sound");
    let off = bench.play(key('a'));
    let frames = all_frames(off.source());
    let last = frames.last().expect("frames").seq;
    wait_until("the end is reported", || {
        bench.manager.film_states() == [(key('a'), FilmState::Ended)]
    });

    let on = bench.play(sound_key('a'));
    drop(off);
    // A replay would show five pictures of 40 ms: the catching up shows one.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        newest(on.source()).expect("a frame").seq,
        last + 1,
        "the film played again"
    );
    assert_eq!(
        bench.manager.film_states(),
        [(key('a'), FilmState::Ended)],
        "it is still ended"
    );
}

#[test]
fn a_stop_just_before_the_switch_starts_at_the_first_frame() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let off = bench.play(key('a'));
    let first = next_frame(off.source(), 0);
    next_frame(off.source(), first.seq + 5);

    // Nobody shows the film when it is stopped, so the new run waits and publishes nothing: the
    // place of the stop is only in what the decoder saved when it took the restart.
    drop(off);
    bench.manager.film(&key('a'), FilmAction::Stop);
    wait_until("the stop started the film again", || bench.decodes('a').len() == 2);
    let on = bench.play(sound_key('a'));
    wait_until("a third decode", || bench.decodes('a').len() == 3);
    next_frame(on.source(), 0);

    let decodes = bench.decodes('a');
    assert!(!decodes[2].contains("-ss"), "not from the start: {}", decodes[2]);
}

#[test]
fn sound_switched_while_paused_publishes_nothing_until_play() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000 sound");
    let off = bench.play(key('a'));
    let first = next_frame(off.source(), 0);
    next_frame(off.source(), first.seq + 5);
    bench.manager.film(&key('a'), FilmAction::Pause);
    std::thread::sleep(Duration::from_millis(150));
    let held = newest(off.source()).expect("a frame");

    // The new session has the held picture from the manager, and its own first picture would be
    // the same one, rounded: it must not replace it.
    let on = bench.play(sound_key('a'));
    drop(off);
    wait_until("a second decode", || bench.decodes('a').len() == 2);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        newest(on.source()).expect("a frame").seq,
        held.seq,
        "a new picture came"
    );
    assert_eq!(*on.source().status.borrow(), LiveStatus::Live);

    bench.manager.film(&key('a'), FilmAction::Play);
    let next = next_frame(on.source(), held.seq);
    assert_eq!(next.seq, held.seq + 1);
}

/// `ffmpeg` 8 ends with an error when a start after the last picture leaves a stream empty. The
/// place is saved, so without the second run the film would fail there on every attempt.
#[test]
fn a_film_that_goes_on_after_its_last_picture_starts_over() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000 sound empty=seek");
    let off = bench.play(key('a'));
    let first = next_frame(off.source(), 0);
    next_frame(off.source(), first.seq + 5);

    let on = bench.play(sound_key('a'));
    drop(off);
    wait_until("a third decode", || bench.decodes('a').len() == 3);
    wait_until("live", || *on.source().status.borrow() == LiveStatus::Live);
    let decodes = bench.decodes('a');
    assert!(decodes[1].contains("-ss 0."), "{}", decodes[1]);
    assert!(!decodes[2].contains("-ss"), "not from the start: {}", decodes[2]);
    assert!(failure(on.source()).is_none());
}

#[test]
fn a_file_without_any_picture_fails_and_is_not_tried_in_a_loop() {
    let bench = bench();
    bench.store('a', "fake-video 16x16 frames=1000 sound empty=all");
    let video = bench.play(sound_key('a'));
    wait_until("decode_failed", || failure(video.source()).is_some());
    let error = failure(video.source()).expect("failed");
    assert_eq!(error.code, "decode_failed");
    assert!(error.message.contains("received no packets"), "{}", error.message);
    assert_eq!(bench.decodes('a').len(), 1);
}
