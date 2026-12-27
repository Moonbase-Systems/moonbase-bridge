//! A live audio source: format, status, and an SPSC ring the device thread writes and the mixer reads.
//!
//! The ring holds interleaved `f32` frames. Each open of a session makes a new ring, possibly in
//! another format, so the reader belongs to one open: [`AudioLive::take_reader`] hands out the
//! newest one exactly once.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;

use crate::browser::BrowserKey;
use crate::live::LiveStatus;
use crate::video::VideoKey;

/// Capacity of the ring of one open, in milliseconds of audio.
pub const RING_MS: u32 = 1000;

/// What an audio session captures. Two consumers with equal keys share one session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AudioKey {
    /// An input device, by its endpoint id.
    Input {
        /// The `MMDevice` endpoint id.
        endpoint: String,
    },
    /// System audio.
    System,
    /// A file of the asset cache.
    File {
        /// Lowercase hex SHA-256 of the file.
        sha256: String,
    },
    /// The sound of a video decoder: the sound track of the file of the key, decoded with its
    /// picture. The session holds no device and no decoder; it names where the decoder writes
    /// (`VisualSounds`).
    Video(VideoKey),
    /// What a web page plays. The session names where the browser engine's sound goes, as for a film.
    Page(BrowserKey),
}

/// The format of a device: sample rate and channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    /// Frames per second.
    pub sample_rate: u32,
    /// 1 or 2.
    pub channels: u16,
}

impl AudioFormat {
    /// `None` unless `channels` is 1 or 2 and the rate is 8 000 to 192 000 Hz. A device with more
    /// channels gives its first two to the session, which then asks for 2.
    pub const fn new(sample_rate: u32, channels: u16) -> Option<Self> {
        if (channels == 1 || channels == 2) && sample_rate >= 8_000 && sample_rate <= 192_000 {
            Some(Self { sample_rate, channels })
        } else {
            None
        }
    }

    const fn channel_count(self) -> usize {
        self.channels as usize
    }
}

/// No packet has been stamped yet.
const NO_TIME: u64 = u64::MAX;

struct RingShared {
    written_frames: AtomicU64,
    dropped_frames: AtomicU64,
    /// `MediaClock` time at the end of the newest packet, or [`NO_TIME`].
    last_packet_end_ns: AtomicU64,
    discontinuities: AtomicU64,
}

type ReaderSlot = Arc<Mutex<Option<AudioReader>>>;

/// Where the sound a film decoder writes comes from in the film, for one stretch of sound that is
/// continuous: no pause, no restart, no skip. All times are on the `MediaClock`, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilmRun {
    /// When the run would have started with no pause or delay: the sound of time `t` is at
    /// `seek_ns + t - start_ns` in the file.
    pub start_ns: u64,
    /// Where in the file the run started.
    pub seek_ns: u64,
    /// The time the film takes to come round again when it loops by itself, as measured. `None`
    /// for a film that plays once, which has no turn to wrap at.
    pub period_ns: Option<u64>,
    /// The time of the first sound of this stretch. Nothing before it has this position: before
    /// it there is silence, or the end of another run.
    pub from_ns: u64,
    /// The end of the newest sound written. Nothing after it is known.
    pub to_ns: u64,
}

/// The place in the film of the sound a film decoder writes, for the one who reports it. A
/// decoder sets it with every packet and clears it when its sound ends, so what it holds is
/// always an anchor and never a position that moves: [`Self::position_ms`] evaluates it at a time.
///
/// Only the decoder's thread and the thread that reads the levels touch it. The mix thread never
/// does, so the mutex cannot hold it up.
#[derive(Debug, Clone, Default)]
pub struct FilmClock(Arc<Mutex<Option<FilmRun>>>);

impl FilmClock {
    /// Where the sound of the newest packet comes from.
    pub fn set(&self, run: FilmRun) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(run);
    }

    /// The sound has ended or is not a plain stretch of a film any more.
    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The place in the film, in milliseconds, of the sound that was written for the time
    /// `at_ns`. `None` when nothing is known: no run, a time before the first sound of the
    /// stretch or after the newest, or a run that does not fit the clock.
    pub fn position_ms(&self, at_ns: u64) -> Option<f64> {
        let run = (*self.0.lock().unwrap_or_else(PoisonError::into_inner))?;
        if at_ns < run.from_ns || at_ns > run.to_ns {
            return None;
        }
        let mut position = run.seek_ns.checked_add(at_ns.checked_sub(run.start_ns)?)?;
        if let Some(period) = run.period_ns {
            position = position.checked_rem(period)?;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a position below 100 days is exact in f64 nanoseconds"
        )]
        Some(position as f64 / 1e6)
    }
}

/// The producer end of an audio session. A session opens rings and publishes status here.
#[derive(Clone)]
pub struct AudioSink {
    format: watch::Sender<Option<AudioFormat>>,
    status: watch::Sender<LiveStatus>,
    reader: ReaderSlot,
    film: FilmClock,
}

impl std::fmt::Debug for AudioSink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("AudioSink").finish_non_exhaustive()
    }
}

impl AudioSink {
    /// A sink and the live source that reads it.
    pub fn new() -> (Self, AudioLive) {
        let (format, format_rx) = watch::channel(None);
        let (status, status_rx) = watch::channel(LiveStatus::Starting);
        let reader = ReaderSlot::default();
        let film = FilmClock::default();
        (
            Self {
                format,
                status,
                reader: Arc::clone(&reader),
                film: film.clone(),
            },
            AudioLive {
                format: format_rx,
                status: status_rx,
                reader,
                film,
            },
        )
    }

    /// A session opened in `format`: a fresh ring of [`RING_MS`] and status `Starting`. The reader
    /// of the previous ring, if nobody took it, is dropped; one that was taken sees its ring
    /// abandoned once the old writer is gone.
    pub fn start(&self, format: AudioFormat) -> AudioWriter {
        let frames = usize::try_from(format.sample_rate / 1000 * RING_MS).unwrap_or(usize::MAX);
        let (producer, consumer) = rtrb::RingBuffer::new(frames * format.channel_count());
        let shared = Arc::new(RingShared {
            written_frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            last_packet_end_ns: AtomicU64::new(NO_TIME),
            discontinuities: AtomicU64::new(0),
        });
        let reader = AudioReader {
            consumer,
            shared: Arc::clone(&shared),
            format,
        };
        *self.reader.lock().unwrap_or_else(PoisonError::into_inner) = Some(reader);
        self.set_status(LiveStatus::Starting);
        self.format.send_replace(Some(format));
        AudioWriter {
            producer,
            shared,
            format,
        }
    }

    /// Sets the status. Equal values do not wake anybody.
    pub fn set_status(&self, status: LiveStatus) {
        self.status.send_if_modified(|current| {
            let changed = *current != status;
            *current = status;
            changed
        });
    }

    /// The current status.
    pub fn status(&self) -> LiveStatus {
        self.status.borrow().clone()
    }

    /// Where the sound of a film decoder is in its film. Only a film decoder sets it.
    pub fn film_clock(&self) -> &FilmClock {
        &self.film
    }
}

/// The reading side of a session. Clones see the same session.
#[derive(Debug, Clone)]
pub struct AudioLive {
    /// Format of the newest open. `None` until the first open.
    pub format: watch::Receiver<Option<AudioFormat>>,
    /// Session status.
    pub status: watch::Receiver<LiveStatus>,
    reader: ReaderSlot,
    film: FilmClock,
}

impl AudioLive {
    /// Where the sound is in its film, for a session that plays a film's sound. Empty otherwise.
    pub fn film_clock(&self) -> &FilmClock {
        &self.film
    }

    /// The reader of the newest ring, once. Only the mixer's control thread calls it.
    pub fn take_reader(&self) -> Option<AudioReader> {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Whether the newest ring still has its reader: nobody took it yet. Looks, does not take.
    pub(crate) fn has_reader(&self) -> bool {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }
}

/// The device thread's end of a ring.
pub struct AudioWriter {
    producer: rtrb::Producer<f32>,
    shared: Arc<RingShared>,
    format: AudioFormat,
}

impl std::fmt::Debug for AudioWriter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AudioWriter")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl AudioWriter {
    /// The format of this ring.
    pub fn format(&self) -> AudioFormat {
        self.format
    }

    /// One packet, interleaved. `captured_ns` is the `MediaClock` time of its first frame, `None`
    /// when the device gave no usable time. Frames that do not fit are dropped and counted.
    /// Returns the frames written.
    pub fn write(&mut self, samples: &[f32], captured_ns: Option<u64>) -> usize {
        let channels = self.format.channel_count();
        let frames = samples.len() / channels;
        self.stamp(frames, captured_ns);
        let fits = (self.producer.slots() / channels).min(frames);
        let (written, _) = self.producer.push_partial_slice(&samples[..fits * channels]);
        debug_assert!(
            written.len() == fits * channels,
            "a ring of whole frames takes whole frames"
        );
        self.count(fits, frames - fits);
        fits
    }

    /// `frames` of silence, for a packet the device flagged silent. Returns the frames written.
    pub fn write_silence(&mut self, frames: usize, captured_ns: Option<u64>) -> usize {
        let channels = self.format.channel_count();
        self.stamp(frames, captured_ns);
        let fits = (self.producer.slots() / channels).min(frames);
        if let Ok(mut chunk) = self.producer.write_chunk(fits * channels) {
            let (first, second) = chunk.as_mut_slices();
            first.fill(0.0);
            second.fill(0.0);
            chunk.commit_all();
        }
        self.count(fits, frames - fits);
        fits
    }

    /// Tells the mixer that samples were lost before this point (a device glitch).
    pub fn mark_discontinuity(&self) {
        self.shared.discontinuities.fetch_add(1, Ordering::Relaxed);
    }

    /// Frames waiting for the mixer. A file decoder writes only while this is small.
    pub fn queued_frames(&self) -> usize {
        let free = self.producer.slots();
        (self.producer.buffer().capacity() - free) / self.format.channel_count()
    }

    fn stamp(&self, frames: usize, captured_ns: Option<u64>) {
        let rate = u128::from(self.format.sample_rate);
        let duration = u64::try_from(frames as u128 * 1_000_000_000 / rate).unwrap_or(0);
        let end = match captured_ns {
            Some(start) => start.saturating_add(duration),
            None => match self.shared.last_packet_end_ns.load(Ordering::Relaxed) {
                NO_TIME => return,
                previous => previous.saturating_add(duration),
            },
        };
        self.shared.last_packet_end_ns.store(end, Ordering::Relaxed);
    }

    fn count(&self, written: usize, dropped: usize) {
        self.shared.written_frames.fetch_add(written as u64, Ordering::Relaxed);
        if dropped > 0 {
            self.shared.dropped_frames.fetch_add(dropped as u64, Ordering::Relaxed);
        }
    }
}

/// The mixer's end of a ring. Nothing here blocks or allocates.
pub struct AudioReader {
    consumer: rtrb::Consumer<f32>,
    shared: Arc<RingShared>,
    format: AudioFormat,
}

impl std::fmt::Debug for AudioReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AudioReader")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl AudioReader {
    /// The format of this ring.
    pub fn format(&self) -> AudioFormat {
        self.format
    }

    /// Frames ready to read.
    pub fn available_frames(&self) -> usize {
        self.consumer.slots() / self.format.channel_count()
    }

    /// Reads whole frames into `out`, as many as it holds and the ring has. Returns the frames.
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let channels = self.format.channel_count();
        let frames = (out.len() / channels).min(self.available_frames());
        let (first, second) = self.consumer.pop_partial_slice(&mut out[..frames * channels]);
        debug_assert!(
            first.len() + second.len() == frames * channels,
            "the frames were counted"
        );
        frames
    }

    /// Drops up to `frames` from the front. Returns the frames dropped.
    pub fn skip(&mut self, frames: usize) -> usize {
        let frames = frames.min(self.available_frames());
        if let Ok(chunk) = self.consumer.read_chunk(frames * self.format.channel_count()) {
            chunk.commit_all();
        }
        frames
    }

    /// `MediaClock` time at the end of the newest packet written, if any had a time.
    pub fn last_packet_end_ns(&self) -> Option<u64> {
        match self.shared.last_packet_end_ns.load(Ordering::Relaxed) {
            NO_TIME => None,
            end => Some(end),
        }
    }

    /// How many times the writer reported lost samples.
    pub fn discontinuities(&self) -> u64 {
        self.shared.discontinuities.load(Ordering::Relaxed)
    }

    /// Frames the writer put into the ring.
    pub fn written_frames(&self) -> u64 {
        self.shared.written_frames.load(Ordering::Relaxed)
    }

    /// Frames the writer dropped because the ring was full.
    pub fn dropped_frames(&self) -> u64 {
        self.shared.dropped_frames.load(Ordering::Relaxed)
    }

    /// Whether the writer is gone: the session closed or opened again.
    pub fn is_abandoned(&self) -> bool {
        self.consumer.is_abandoned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo() -> AudioFormat {
        AudioFormat::new(48_000, 2).expect("format")
    }

    #[test]
    fn write_then_read_round_trips_interleaved_frames() {
        let (sink, live) = AudioSink::new();
        let mut writer = sink.start(stereo());
        let samples: Vec<f32> = (0..960_u16).map(f32::from).collect();
        assert_eq!(writer.write(&samples, Some(0)), 480);
        let mut reader = live.take_reader().expect("reader");
        assert_eq!(reader.available_frames(), 480);
        let mut out = vec![0.0; 1000];
        assert_eq!(reader.read(&mut out), 480);
        assert_eq!(&out[..960], &samples[..]);
        assert_eq!(reader.available_frames(), 0);
        assert_eq!(reader.written_frames(), 480);
    }

    #[test]
    fn a_full_ring_drops_and_counts() {
        let (sink, live) = AudioSink::new();
        let mut writer = sink.start(stereo());
        let packet = vec![0.1; 480 * 2];
        for _ in 0..120 {
            writer.write(&packet, None);
        }
        let reader = live.take_reader().expect("reader");
        assert_eq!(reader.available_frames(), 48_000);
        assert_eq!(reader.dropped_frames(), 9_600);
        assert_eq!(writer.queued_frames(), 48_000);
    }

    #[test]
    fn a_new_start_abandons_the_old_reader() {
        let (sink, live) = AudioSink::new();
        let first = sink.start(stereo());
        let old = live.take_reader().expect("first reader");
        assert!(!old.is_abandoned());
        drop(first);
        assert!(old.is_abandoned());
        let _second = sink.start(AudioFormat::new(44_100, 1).expect("format"));
        let new = live.take_reader().expect("second reader");
        assert_eq!(new.format().sample_rate, 44_100);
        assert_eq!(*live.format.borrow(), AudioFormat::new(44_100, 1));
    }

    #[test]
    fn take_reader_hands_the_reader_out_once() {
        let (sink, live) = AudioSink::new();
        assert!(live.take_reader().is_none(), "nothing opened yet");
        let _writer = sink.start(stereo());
        assert!(live.take_reader().is_some());
        assert!(live.take_reader().is_none());
        assert!(live.clone().take_reader().is_none());
    }

    #[test]
    fn packet_end_time_follows_the_timestamp() {
        let (sink, live) = AudioSink::new();
        let mut writer = sink.start(AudioFormat::new(48_000, 1).expect("format"));
        let reader = live.take_reader().expect("reader");
        assert_eq!(reader.last_packet_end_ns(), None);
        writer.write(&[0.0; 480], Some(1_000_000));
        assert_eq!(reader.last_packet_end_ns(), Some(11_000_000));
        // A packet without a time continues from the previous end.
        writer.write_silence(480, None);
        assert_eq!(reader.last_packet_end_ns(), Some(21_000_000));
    }

    fn run() -> FilmRun {
        FilmRun {
            start_ns: 1_000_000_000,
            seek_ns: 0,
            period_ns: None,
            from_ns: 1_000_000_000,
            to_ns: 1_010_000_000,
        }
    }

    #[test]
    fn a_film_clock_is_one_for_the_sink_and_the_live_source() {
        let (sink, live) = AudioSink::new();
        assert_eq!(live.film_clock().position_ms(5), None);
        sink.film_clock().set(run());
        assert_eq!(live.clone().film_clock().position_ms(1_005_000_000), Some(5.0));
        sink.film_clock().clear();
        assert_eq!(live.film_clock().position_ms(1_005_000_000), None);
    }

    #[test]
    fn the_position_is_the_seek_plus_the_time_since_the_start() {
        let clock = FilmClock::default();
        clock.set(FilmRun {
            seek_ns: 250_000_000,
            to_ns: 2_000_000_000,
            ..run()
        });
        assert_eq!(clock.position_ms(1_000_000_000), Some(250.0));
        assert_eq!(clock.position_ms(1_500_000_000), Some(750.0));
    }

    #[test]
    fn a_loop_wraps_at_its_period() {
        let clock = FilmClock::default();
        clock.set(FilmRun {
            period_ns: Some(1_927_255_000),
            to_ns: u64::MAX,
            ..run()
        });
        // 1800 turns on: a period that is 19 ms short would be 35 s off.
        let at = 1_000_000_000 + 1800 * 1_927_255_000 + 500_000_000;
        let position = clock.position_ms(at).expect("position");
        assert!((position - 500.0).abs() < 1e-3, "{position}");
    }

    #[test]
    fn nothing_is_known_before_the_stretch_or_after_its_newest_sound() {
        let clock = FilmClock::default();
        clock.set(FilmRun {
            start_ns: 900_000_000,
            ..run()
        });
        assert_eq!(clock.position_ms(999_999_999), None, "the old run is still heard");
        assert_eq!(clock.position_ms(1_000_000_000), Some(100.0));
        assert_eq!(clock.position_ms(1_010_000_001), None, "no sound written for it");
    }

    #[test]
    fn a_zero_period_has_no_position() {
        let clock = FilmClock::default();
        clock.set(FilmRun {
            period_ns: Some(0),
            ..run()
        });
        assert_eq!(clock.position_ms(1_000_000_000), None);
    }

    #[test]
    fn format_rejects_more_than_two_channels() {
        assert!(AudioFormat::new(48_000, 6).is_none());
        assert!(AudioFormat::new(48_000, 0).is_none());
        assert!(AudioFormat::new(4_000, 2).is_none());
        assert!(AudioFormat::new(48_000, 2).is_some());
    }

    #[test]
    fn silence_and_skip_move_whole_frames() {
        let (sink, live) = AudioSink::new();
        let mut writer = sink.start(stereo());
        let mut reader = live.take_reader().expect("reader");
        writer.write_silence(100, None);
        writer.mark_discontinuity();
        assert_eq!(reader.discontinuities(), 1);
        assert_eq!(reader.skip(30), 30);
        assert_eq!(reader.available_frames(), 70);
        let mut out = [1.0; 400];
        assert_eq!(reader.read(&mut out), 70);
        assert!(out[..140].iter().all(|sample| *sample == 0.0));
    }
}
