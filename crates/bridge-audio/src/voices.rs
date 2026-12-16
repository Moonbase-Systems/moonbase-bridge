//! Overlay voices: the sounds Studio starts with `overlay.voice.start`, mixed on the real-time
//! side.
//!
//! A [`VoiceBank`] belongs to the mixer. It plays decoded clips, at most [`MAX_VOICES`] at a time,
//! and renders them into one stereo block that the overlay bus then takes. The voices live here,
//! not in the graph, so a swap of the graph or a change of scene never touches them. The control
//! side (the overlay desk) starts, stops and changes voices through a queue and hears about
//! finished ones through another. A finished voice leaves through that queue with its clip, so
//! the mixer never frees memory.
//!
//! Nothing here allocates, locks or logs while a block is rendered.

use std::sync::Arc;

use crate::block::{BLOCK_FRAMES, CHANNELS, SAMPLE_RATE};
use crate::gain::db_to_gain;
use crate::ramp::Ramp;

/// Voices that play at once. A further start fails as unsupported.
pub(crate) const MAX_VOICES: usize = 64;
/// Commands waiting for the mixer.
const COMMAND_CAPACITY: usize = 256;
/// Finished voices waiting for the desk. A slot is used again only after the desk took its
/// `Finished`, so this queue cannot overflow.
const FINISHED_CAPACITY: usize = MAX_VOICES;
/// Playback rates outside this range are brought into it.
const RATE_RANGE: (f64, f64) = (0.25, 4.0);
/// The range of a voice's volume, in dB.
const VOLUME_RANGE_DB: (f64, f64) = (-24.0, 12.0);

/// A decoded sound: interleaved `f32` at 48 kHz.
#[derive(Debug)]
pub struct AudioClip {
    /// 1 or 2.
    pub channels: usize,
    /// `channels` samples per frame.
    pub samples: Arc<[f32]>,
}

impl AudioClip {
    /// Frames in the clip. 0 for a width no clip has.
    pub fn frames(&self) -> usize {
        match self.channels {
            1 | 2 => self.samples.len() / self.channels,
            _ => 0,
        }
    }
}

/// What `overlay.voice.start` asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VoiceSettings {
    pub(crate) volume_db: f64,
    pub(crate) muted: bool,
    pub(crate) looping: bool,
    pub(crate) playback_rate: f64,
    pub(crate) start_sec: f64,
    pub(crate) end_sec: Option<f64>,
}

/// The linear gain of a voice: its volume clamped to -24 to +12 dB, or 0 when muted.
pub(crate) fn voice_gain(volume_db: f64, muted: bool) -> f32 {
    if muted || volume_db.is_nan() {
        return 0.0;
    }
    #[expect(clippy::cast_possible_truncation, reason = "a gain fits f32")]
    let gain = db_to_gain(volume_db.clamp(VOLUME_RANGE_DB.0, VOLUME_RANGE_DB.1)) as f32;
    gain
}

/// One playing sound.
#[derive(Debug)]
pub(crate) struct Voice {
    clip: Arc<AudioClip>,
    /// The next frame to play, in frames of the clip, with a fraction.
    position: f64,
    /// Clip frames per output frame: the playback rate.
    step: f64,
    start: f64,
    end: f64,
    looping: bool,
    gain: Ramp,
    stopping: bool,
    /// Frames a stopped voice plays on before its fade begins, so that the stop meets the picture
    /// of its moment as a start does, and a sound that starts in its place follows without a gap.
    /// `None` when no stop waits.
    stop_in: Option<usize>,
    /// Nothing is left to play. The voice waits for room in the finished queue.
    done: bool,
    /// Tells this voice from the one that had its slot before.
    generation: u64,
    /// Frames of silence before the first frame plays. Set when the mixer takes the start, so that
    /// the sound meets the picture of that moment: both the sound of a live source and a voice
    /// come out of the mix later than the picture is drawn. The clip does not advance meanwhile.
    wait: usize,
}

impl Voice {
    /// Off the mixer thread: the voice is built here and moves to the mixer in a command.
    #[expect(clippy::cast_precision_loss, reason = "a clip has far fewer than 2^52 frames")]
    pub(crate) fn new(clip: Arc<AudioClip>, settings: &VoiceSettings, generation: u64) -> Self {
        let frames = clip.frames() as f64;
        let rate = if settings.playback_rate.is_finite() {
            settings.playback_rate
        } else {
            1.0
        };
        let from = Self::frame_at(settings.start_sec);
        // An end that is not after the start is ignored: the sound plays to the end of the file.
        let to = settings
            .end_sec
            .filter(|end| end.is_finite() && *end > settings.start_sec)
            .map_or(frames, |end| Self::frame_at(end).min(frames));
        Self {
            position: from,
            step: rate.clamp(RATE_RANGE.0, RATE_RANGE.1),
            start: from,
            end: to,
            looping: settings.looping,
            gain: Ramp::new(voice_gain(settings.volume_db, settings.muted)),
            stopping: false,
            stop_in: None,
            // A start at or past the end of the clip has nothing to play.
            done: from >= to,
            generation,
            wait: 0,
            clip,
        }
    }

    /// A time in seconds as a frame of the clip. Not finite or negative is the start.
    fn frame_at(seconds: f64) -> f64 {
        if seconds.is_finite() {
            seconds.max(0.0) * f64::from(SAMPLE_RATE)
        } else {
            0.0
        }
    }

    /// Adds the next block of this voice to `out` (stereo). Returns whether it is finished.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "positions are non-negative frame numbers far below 2^52"
    )]
    fn render(&mut self, out: &mut [f32]) -> bool {
        let samples = &*self.clip.samples;
        let width = self.clip.channels;
        let frames = self.clip.frames();
        let mut finished = self.done;
        if finished {
            return true;
        }
        let silent = self.wait.min(BLOCK_FRAMES);
        self.wait -= silent;
        for frame in out.as_chunks_mut::<CHANNELS>().0.iter_mut().skip(silent) {
            if self.position >= self.end {
                if self.looping {
                    self.position = self.start + (self.position - self.end) % (self.end - self.start);
                } else {
                    finished = true;
                    break;
                }
            }
            let index = self.position as usize;
            let fraction = (self.position - index as f64) as f32;
            let next = if (index + 1) as f64 >= self.end {
                if self.looping {
                    self.start as usize
                } else {
                    (index + 1).min(frames - 1)
                }
            } else {
                index + 1
            };
            let (left, right) = if width == 1 {
                let (a, b) = (samples[index], samples[next]);
                let value = a + (b - a) * fraction;
                (value, value)
            } else {
                let (a, b) = (&samples[index * 2..index * 2 + 2], &samples[next * 2..next * 2 + 2]);
                (a[0] + (b[0] - a[0]) * fraction, a[1] + (b[1] - a[1]) * fraction)
            };
            match &mut self.stop_in {
                Some(0) => {
                    self.stop_in = None;
                    self.gain.set(0.0);
                }
                Some(left) => *left -= 1,
                None => {}
            }
            let gain = self.gain.next();
            frame[0] += left * gain;
            frame[1] += right * gain;
            self.position += self.step;
            if self.stopping && self.stop_in.is_none() && self.gain.is_steady() {
                finished = true;
                break;
            }
        }
        self.done = finished;
        finished
    }
}

/// From the desk to the mixer.
#[derive(Debug)]
pub(crate) enum VoiceCommand {
    /// Plays `voice` in `slot`.
    Start { slot: usize, voice: Box<Voice> },
    /// Fades the voice out, as long after the command as a start waits, and ends it. A voice that
    /// reaches its end before that ends there. Ignored when the slot holds another generation.
    Stop { slot: usize, generation: u64 },
    /// Moves the voice to a new linear gain over 10 ms.
    Gain { slot: usize, generation: u64, gain: f32 },
}

/// From the mixer to the desk: a voice that is over. The desk frees it.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) slot: usize,
    pub(crate) generation: u64,
    /// The mixer ended it (after a panic, or a start it could not place) instead of its end or a stop.
    pub(crate) aborted: bool,
    pub(crate) voice: Box<Voice>,
}

/// The desk's ends of the two queues.
#[derive(Debug)]
pub(crate) struct VoiceLink {
    pub(crate) commands: rtrb::Producer<VoiceCommand>,
    pub(crate) finished: rtrb::Consumer<Finished>,
}

/// The mixer's voices. Handed to [`MixerConfig`](crate::MixerConfig); the overlay desk holds the
/// other end.
#[derive(Debug)]
pub struct VoiceBank {
    commands: rtrb::Consumer<VoiceCommand>,
    finished: rtrb::Producer<Finished>,
    slots: Vec<Option<Box<Voice>>>,
    /// The overlay block, stereo.
    block: Vec<f32>,
}

/// A bank and the desk's ends of its queues.
pub(crate) fn voice_bank() -> (VoiceBank, VoiceLink) {
    let (command_tx, command_rx) = rtrb::RingBuffer::new(COMMAND_CAPACITY);
    let (finished_tx, finished_rx) = rtrb::RingBuffer::new(FINISHED_CAPACITY);
    (
        VoiceBank {
            commands: command_rx,
            finished: finished_tx,
            slots: (0..MAX_VOICES).map(|_| None).collect(),
            block: vec![0.0; BLOCK_FRAMES * CHANNELS],
        },
        VoiceLink {
            commands: command_tx,
            finished: finished_rx,
        },
    )
}

impl VoiceBank {
    /// Applies the queued commands and renders one block of every voice, mixed. The block is
    /// silent without voices. A voice started now waits `wait_frames` before it sounds, and one
    /// stopped now sounds that long before it fades. Real time.
    pub(crate) fn render(&mut self, wait_frames: usize) -> &[f32] {
        self.drain_commands(wait_frames);
        self.block.fill(0.0);
        for (slot, place) in self.slots.iter_mut().enumerate() {
            let Some(voice) = place else {
                continue;
            };
            let finished = voice.render(&mut self.block);
            // Without room the finished voice waits, silent, for the next block.
            if finished && self.finished.slots() > 0 {
                let Some(voice) = place.take() else {
                    continue;
                };
                let generation = voice.generation;
                // The queue has room, checked above.
                let _ = self.finished.push(Finished {
                    slot,
                    generation,
                    aborted: false,
                    voice,
                });
            }
        }
        &self.block
    }

    /// Takes commands as long as the finished queue has room for what one may send back.
    fn drain_commands(&mut self, wait_frames: usize) {
        while self.finished.slots() > 0 {
            let Ok(command) = self.commands.pop() else {
                return;
            };
            match command {
                VoiceCommand::Start { slot, mut voice } => {
                    if let Some(place) = self.slots.get_mut(slot).filter(|place| place.is_none()) {
                        voice.wait = wait_frames;
                        *place = Some(voice);
                    } else {
                        // A slot that is not free or does not exist: the desk's rules make this
                        // impossible. The voice goes back instead of being freed here.
                        let generation = voice.generation;
                        let _ = self.finished.push(Finished {
                            slot,
                            generation,
                            aborted: true,
                            voice,
                        });
                    }
                }
                VoiceCommand::Stop { slot, generation } => {
                    if let Some(voice) = self.voice(slot, generation)
                        && !voice.stopping
                    {
                        voice.stopping = true;
                        if voice.wait > 0 {
                            // It has not sounded yet: there is nothing to fade out.
                            voice.done = true;
                        } else {
                            voice.stop_in = Some(wait_frames);
                        }
                    }
                }
                VoiceCommand::Gain { slot, generation, gain } => {
                    if let Some(voice) = self.voice(slot, generation)
                        && !voice.stopping
                    {
                        if voice.wait > 0 {
                            // Not heard yet: it starts at the new gain instead of fading to it.
                            voice.gain = Ramp::new(gain);
                        } else {
                            voice.gain.set(gain);
                        }
                    }
                }
            }
        }
    }

    fn voice(&mut self, slot: usize, generation: u64) -> Option<&mut Voice> {
        self.slots
            .get_mut(slot)?
            .as_deref_mut()
            .filter(|voice| voice.generation == generation)
    }

    /// After a panic of the mixer: every voice ends, aborted. Not real time: a voice that does
    /// not fit in the queue is freed here.
    pub(crate) fn abort_all(&mut self) {
        for (slot, place) in self.slots.iter_mut().enumerate() {
            if let Some(voice) = place.take() {
                let generation = voice.generation;
                let _ = self.finished.push(Finished {
                    slot,
                    generation,
                    aborted: true,
                    voice,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_alloc::assert_no_alloc;

    /// `frames` of a mono clip whose sample is its frame number.
    #[expect(clippy::cast_precision_loss, reason = "test clips are short")]
    fn ramp_clip(frames: usize) -> Arc<AudioClip> {
        Arc::new(AudioClip {
            channels: 1,
            samples: (0..frames).map(|frame| frame as f32).collect(),
        })
    }

    #[expect(clippy::cast_precision_loss, reason = "test clips are short")]
    fn frame_number(frame: usize) -> f32 {
        frame as f32
    }

    fn constant_clip(frames: usize, channels: usize, value: f32) -> Arc<AudioClip> {
        Arc::new(AudioClip {
            channels,
            samples: vec![value; frames * channels].into(),
        })
    }

    /// Whether two samples are the same, bit for bit.
    fn same(left: f32, right: f32) -> bool {
        left.to_bits() == right.to_bits()
    }

    fn silent(samples: &[f32]) -> bool {
        samples.iter().all(|sample| same(*sample, 0.0))
    }

    fn settings() -> VoiceSettings {
        VoiceSettings {
            volume_db: 0.0,
            muted: false,
            looping: false,
            playback_rate: 1.0,
            start_sec: 0.0,
            end_sec: None,
        }
    }

    struct Bench {
        bank: VoiceBank,
        link: VoiceLink,
        generation: u64,
    }

    impl Bench {
        fn new() -> Self {
            let (bank, link) = voice_bank();
            Self {
                bank,
                link,
                generation: 0,
            }
        }

        fn start(&mut self, slot: usize, clip: &Arc<AudioClip>, settings: &VoiceSettings) -> u64 {
            self.generation += 1;
            let voice = Box::new(Voice::new(Arc::clone(clip), settings, self.generation));
            self.link
                .commands
                .push(VoiceCommand::Start { slot, voice })
                .expect("room");
            self.generation
        }

        fn stop(&mut self, slot: usize, generation: u64) {
            self.link
                .commands
                .push(VoiceCommand::Stop { slot, generation })
                .expect("room");
        }

        fn gain(&mut self, slot: usize, generation: u64, gain: f32) {
            self.link
                .commands
                .push(VoiceCommand::Gain { slot, generation, gain })
                .expect("room");
        }

        /// The left side of the next `blocks` blocks.
        fn left(&mut self, blocks: usize) -> Vec<f32> {
            let mut left = Vec::new();
            for _ in 0..blocks {
                left.extend(self.bank.render(0).iter().step_by(2));
            }
            left
        }

        fn finished(&mut self) -> Vec<(usize, u64, bool)> {
            let mut all = Vec::new();
            while let Ok(done) = self.link.finished.pop() {
                all.push((done.slot, done.generation, done.aborted));
            }
            all
        }
    }

    #[test]
    fn a_ramp_clip_at_rate_one_comes_out_bit_for_bit() {
        let mut bench = Bench::new();
        bench.start(0, &ramp_clip(1000), &settings());
        let left = bench.left(3);
        for (index, sample) in left.iter().take(1000).enumerate() {
            assert!(same(*sample, frame_number(index)), "frame {index}");
        }
        assert!(
            left[1000..].iter().all(|sample| *sample == 0.0),
            "silence after the end"
        );
        assert_eq!(bench.finished(), vec![(0, 1, false)]);
    }

    #[test]
    fn a_mono_clip_goes_to_both_sides_at_unity() {
        let mut bench = Bench::new();
        bench.start(0, &constant_clip(480, 1, 0.5), &settings());
        let block = bench.bank.render(0);
        assert!(block.iter().all(|sample| same(*sample, 0.5)));
    }

    #[test]
    fn a_stereo_clip_keeps_its_sides() {
        let mut bench = Bench::new();
        let samples: Vec<f32> = (0..480).flat_map(|_| [0.25, -0.5]).collect();
        let clip = Arc::new(AudioClip {
            channels: 2,
            samples: samples.into(),
        });
        bench.start(0, &clip, &settings());
        let block = bench.bank.render(0);
        assert!(
            block
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| same(frame[0], 0.25) && same(frame[1], -0.5))
        );
    }

    #[test]
    fn rate_two_plays_in_half_the_frames() {
        let mut bench = Bench::new();
        let clip = ramp_clip(48_000);
        bench.start(
            0,
            &clip,
            &VoiceSettings {
                playback_rate: 2.0,
                ..settings()
            },
        );
        let left = bench.left(100);
        // Frame 0 is 0.0, so the length is the position of the last sound sample plus one.
        let played = left.iter().rposition(|sample| *sample != 0.0).map_or(0, |at| at + 1);
        assert!(played.abs_diff(24_000) <= 1, "{played} frames");
        assert_eq!(left[10].to_bits(), 20.0_f32.to_bits(), "every second frame");
        assert_eq!(bench.finished().len(), 1);
    }

    #[test]
    fn the_rate_is_kept_between_a_quarter_and_four() {
        let mut bench = Bench::new();
        let clip = ramp_clip(48_000);
        bench.start(
            0,
            &clip,
            &VoiceSettings {
                playback_rate: 100.0,
                ..settings()
            },
        );
        bench.start(
            1,
            &clip,
            &VoiceSettings {
                playback_rate: 0.0,
                ..settings()
            },
        );
        let block = bench.bank.render(0).to_vec();
        // Voice 0 steps by 4, voice 1 by 0.25: frame 1 is 4.0 + 0.25.
        assert_eq!(block[2].to_bits(), 4.25_f32.to_bits());
    }

    #[test]
    fn a_loop_wraps_from_its_end_to_its_start() {
        let mut bench = Bench::new();
        let clip = ramp_clip(48_000);
        bench.start(
            0,
            &clip,
            &VoiceSettings {
                looping: true,
                start_sec: 0.25,
                end_sec: Some(0.5),
                ..settings()
            },
        );
        let left = bench.left(26);
        assert_eq!(left[0].to_bits(), 12_000.0_f32.to_bits(), "starts at the start time");
        assert_eq!(left[11_999].to_bits(), 23_999.0_f32.to_bits());
        assert_eq!(
            left[12_000].to_bits(),
            12_000.0_f32.to_bits(),
            "wraps after 12 000 frames"
        );
        assert_eq!(left[12_001].to_bits(), 12_001.0_f32.to_bits());
        assert!(bench.finished().is_empty(), "a loop does not end by itself");
    }

    #[test]
    fn a_loop_without_an_end_returns_to_its_start_time_not_to_zero() {
        let mut bench = Bench::new();
        bench.start(
            0,
            &ramp_clip(1000),
            &VoiceSettings {
                looping: true,
                start_sec: 100.0 / 48_000.0,
                ..settings()
            },
        );
        let left = bench.left(3);
        assert_eq!(left[0].to_bits(), 100.0_f32.to_bits());
        assert_eq!(left[900].to_bits(), 100.0_f32.to_bits(), "900 frames from 100 to 1000");
    }

    #[test]
    fn the_last_frame_of_a_loop_is_interpolated_against_its_first() {
        let mut bench = Bench::new();
        // Four frames, 0 to 3, looped from the start at half a frame a step.
        bench.start(
            0,
            &ramp_clip(4),
            &VoiceSettings {
                looping: true,
                playback_rate: 0.5,
                ..settings()
            },
        );
        let left = bench.left(1);
        // Frame 3.5 lies between the last frame (3) and the first of the loop (0).
        assert_eq!(&left[..10], &[0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 1.5, 0.0, 0.5]);
    }

    #[test]
    fn a_stop_fades_to_zero_in_480_frames_without_a_step() {
        let mut bench = Bench::new();
        let clip = constant_clip(48_000, 1, 1.0);
        let generation = bench.start(0, &clip, &settings());
        bench.left(1);
        bench.stop(0, generation);
        let faded = bench.left(1);
        assert_eq!(faded[479].to_bits(), 0.0_f32.to_bits(), "silent after 480 frames");
        let mut before = 1.0_f32;
        for sample in &faded {
            assert!(
                before - sample >= 0.0 && before - sample < 1.0 / 400.0,
                "{before} to {sample}"
            );
            before = *sample;
        }
        assert_eq!(bench.finished(), vec![(0, 1, false)]);
        assert!(silent(&bench.left(1)));
    }

    #[test]
    fn a_gain_change_is_a_ramp_and_a_muted_voice_is_silent() {
        let mut bench = Bench::new();
        let clip = constant_clip(48_000, 1, 1.0);
        let generation = bench.start(0, &clip, &settings());
        let muted = bench.start(
            1,
            &clip,
            &VoiceSettings {
                muted: true,
                ..settings()
            },
        );
        assert_eq!(muted, 2);
        bench.left(1);
        bench.gain(0, generation, 0.5);
        // Voice 1 adds nothing, voice 0 falls from 1 to 0.5 in 480 frames.
        let left = bench.left(1);
        assert!(left[0] < 1.0 && left[0] > 0.99, "{}", left[0]);
        assert_eq!(left[479].to_bits(), 0.5_f32.to_bits());
        assert!(left.windows(2).all(|pair| pair[0] >= pair[1]));
        assert!(bench.left(1).iter().all(|sample| same(*sample, 0.5)));
    }

    #[test]
    fn the_volume_is_clamped_and_converted() {
        assert_eq!(voice_gain(0.0, false).to_bits(), 1.0_f32.to_bits());
        assert!(same(voice_gain(-6.0, true), 0.0));
        assert!(same(voice_gain(f64::NAN, false), 0.0));
        assert!((voice_gain(-100.0, false) - 10_f32.powf(-24.0 / 20.0)).abs() < 1e-6);
        assert!((voice_gain(60.0, false) - 10_f32.powf(12.0 / 20.0)).abs() < 1e-5);
    }

    #[test]
    fn the_start_and_end_limit_the_part_that_plays() {
        let mut bench = Bench::new();
        let clip = ramp_clip(48_000);
        bench.start(
            0,
            &clip,
            &VoiceSettings {
                start_sec: 0.5,
                end_sec: Some(0.5 + 100.0 / 48_000.0),
                ..settings()
            },
        );
        let left = bench.left(1);
        assert_eq!(left[0].to_bits(), 24_000.0_f32.to_bits());
        assert_eq!(left[99].to_bits(), 24_099.0_f32.to_bits());
        assert_eq!(left[100].to_bits(), 0.0_f32.to_bits(), "ends after 100 frames");
        assert_eq!(bench.finished().len(), 1);
    }

    #[test]
    fn an_end_not_after_the_start_plays_to_the_end_of_the_file() {
        let mut bench = Bench::new();
        let clip = ramp_clip(1000);
        bench.start(
            0,
            &clip,
            &VoiceSettings {
                start_sec: 0.005,
                end_sec: Some(0.005),
                ..settings()
            },
        );
        bench.start(
            1,
            &clip,
            &VoiceSettings {
                start_sec: 0.005,
                end_sec: Some(0.001),
                ..settings()
            },
        );
        let left = bench.left(3);
        // Both start at frame 240 and play to frame 1000: 760 frames each.
        assert_eq!(left[0].to_bits(), 480.0_f32.to_bits(), "240 and 240 add");
        assert_eq!(left[759].to_bits(), 1998.0_f32.to_bits());
        assert_eq!(left[760].to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn a_start_past_the_end_of_the_clip_finishes_at_once() {
        let mut bench = Bench::new();
        bench.start(
            0,
            &ramp_clip(100),
            &VoiceSettings {
                start_sec: 1.0,
                ..settings()
            },
        );
        assert!(silent(&bench.left(1)));
        assert_eq!(bench.finished(), vec![(0, 1, false)]);
    }

    #[test]
    fn sixty_four_voices_play_and_a_sixty_fifth_slot_is_refused() {
        let mut bench = Bench::new();
        let clip = constant_clip(48_000, 1, 0.01);
        for slot in 0..MAX_VOICES {
            bench.start(slot, &clip, &settings());
        }
        bench.start(MAX_VOICES, &clip, &settings());
        let block = bench.bank.render(0).to_vec();
        assert!((block[0] - 0.64).abs() < 1e-5, "64 voices add: {}", block[0]);
        assert_eq!(bench.finished(), vec![(MAX_VOICES, 65, true)]);
    }

    #[test]
    fn a_start_in_a_busy_slot_goes_back_aborted() {
        let mut bench = Bench::new();
        let clip = constant_clip(48_000, 1, 0.5);
        bench.start(3, &clip, &settings());
        bench.start(3, &clip, &settings());
        let block = bench.bank.render(0).to_vec();
        assert!(same(block[0], 0.5), "the first keeps playing");
        assert_eq!(bench.finished(), vec![(3, 2, true)]);
    }

    #[test]
    fn a_command_with_an_old_generation_changes_nothing() {
        let mut bench = Bench::new();
        let clip = constant_clip(480, 1, 1.0);
        let old = bench.start(0, &clip, &settings());
        bench.left(2);
        assert_eq!(bench.finished(), vec![(0, old, false)]);
        let new = bench.start(0, &constant_clip(48_000, 1, 1.0), &settings());
        bench.stop(0, old);
        bench.gain(0, old, 0.0);
        let left = bench.left(1);
        assert!(
            left.iter().all(|sample| same(*sample, 1.0)),
            "the new voice is untouched"
        );
        assert!(bench.finished().is_empty());
        bench.stop(0, new);
        bench.left(1);
        assert_eq!(bench.finished(), vec![(0, new, false)]);
    }

    #[test]
    fn a_stopped_voice_ignores_a_later_gain() {
        let mut bench = Bench::new();
        let generation = bench.start(0, &constant_clip(48_000, 1, 1.0), &settings());
        bench.left(1);
        bench.stop(0, generation);
        bench.gain(0, generation, 2.0);
        let left = bench.left(1);
        assert_eq!(left[479].to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn aborting_ends_every_voice_as_aborted() {
        let mut bench = Bench::new();
        let clip = constant_clip(48_000, 1, 0.1);
        bench.start(0, &clip, &settings());
        bench.start(5, &clip, &settings());
        bench.left(1);
        bench.bank.abort_all();
        assert_eq!(bench.finished(), vec![(0, 1, true), (5, 2, true)]);
        assert!(silent(&bench.left(1)));
    }

    #[test]
    fn rendering_does_not_allocate() {
        let mut bench = Bench::new();
        let long = constant_clip(480_000, 2, 0.01);
        let short = ramp_clip(2_000);
        let mut generations = Vec::new();
        for slot in 0..MAX_VOICES {
            // A mix of clips, rates and loops, so ends, wraps and the interpolation all run.
            let voice = VoiceSettings {
                looping: slot % 3 == 0,
                playback_rate: 0.5 + f64::from(u8::try_from(slot % 5).expect("small")) * 0.37,
                ..settings()
            };
            let clip = if slot % 2 == 0 { &short } else { &long };
            generations.push(bench.start(slot, clip, &voice));
        }
        let mut commands = Vec::new();
        for slot in (0..MAX_VOICES).step_by(7) {
            commands.push(VoiceCommand::Stop {
                slot,
                generation: generations[slot],
            });
        }
        for slot in (1..MAX_VOICES).step_by(11) {
            commands.push(VoiceCommand::Gain {
                slot,
                generation: generations[slot],
                gain: 0.5,
            });
        }
        let mut link = bench.link;
        let mut bank = bench.bank;
        assert_no_alloc(|| {
            for block in 0..200 {
                if block == 20 {
                    for command in commands.drain(..) {
                        link.commands.push(command).expect("room");
                    }
                }
                std::hint::black_box(bank.render(0));
            }
        });
        let mut ended = 0;
        while link.finished.pop().is_ok() {
            ended += 1;
        }
        assert!(ended > 20, "voices ended inside the window: {ended}");
    }

    // --- Step K: a start waits for the picture of its moment -------------------------------

    impl Bench {
        /// The left side of the next `blocks` blocks. The first one takes the commands with
        /// `wait` frames of wait.
        fn left_after_wait(&mut self, blocks: usize, wait: usize) -> Vec<f32> {
            let mut left = Vec::new();
            for block in 0..blocks {
                let wait = if block == 0 { wait } else { 0 };
                left.extend(self.bank.render(wait).iter().step_by(2));
            }
            left
        }
    }

    #[test]
    fn a_voice_sounds_after_its_wait_and_plays_its_whole_length() {
        for wait in [0, 1, 479, 480, 481, 1_472, 2_000] {
            let mut bench = Bench::new();
            bench.start(0, &constant_clip(1_000, 1, 0.5), &settings());
            let left = bench.left_after_wait(8, wait);
            assert!(silent(&left[..wait]), "wait {wait}");
            assert!(
                left[wait..wait + 1_000].iter().all(|sample| same(*sample, 0.5)),
                "wait {wait}"
            );
            assert!(silent(&left[wait + 1_000..]), "wait {wait}");
            assert_eq!(bench.finished(), vec![(0, 1, false)], "reported once, wait {wait}");
        }
    }

    #[test]
    fn a_loop_keeps_its_length_across_the_wait() {
        let mut bench = Bench::new();
        let clip = Arc::new(AudioClip {
            channels: 1,
            samples: (1..=100).map(frame_number).collect(),
        });
        bench.start(
            0,
            &clip,
            &VoiceSettings {
                looping: true,
                ..settings()
            },
        );
        let left = bench.left_after_wait(6, 1_472);
        assert!(silent(&left[..1_472]));
        for (index, sample) in left[1_472..].iter().enumerate() {
            assert!(same(*sample, frame_number(index % 100 + 1)), "frame {index}");
        }
        assert!(bench.finished().is_empty(), "a loop goes on");
    }

    #[test]
    fn a_stop_during_the_wait_ends_the_voice_at_once_and_once() {
        let mut bench = Bench::new();
        let generation = bench.start(0, &constant_clip(10_000, 1, 0.5), &settings());
        // The first block takes the start and waits on.
        let mut left = bench.left_after_wait(1, 5_000);
        assert!(bench.finished().is_empty());
        bench.stop(0, generation);
        left.extend(bench.left(1));
        assert_eq!(bench.finished(), vec![(0, generation, false)]);
        left.extend(bench.left(20));
        assert!(silent(&left), "it never sounded");
        assert!(bench.finished().is_empty(), "reported once");
        // A stop in the same block as the start does the same.
        let generation = bench.start(1, &constant_clip(10_000, 1, 0.5), &settings());
        bench.stop(1, generation);
        assert!(silent(&bench.left_after_wait(20, 5_000)));
        assert_eq!(bench.finished(), vec![(1, generation, false)]);
    }

    #[test]
    fn a_stop_after_the_wait_still_fades_out() {
        let mut bench = Bench::new();
        let generation = bench.start(0, &constant_clip(10_000, 1, 0.5), &settings());
        bench.left_after_wait(3, 500);
        bench.stop(0, generation);
        let left = bench.left(2);
        assert!(
            left[0] > 0.4 && left[479] < 0.01,
            "a ramp, not a cut: {} {}",
            left[0],
            left[479]
        );
        assert_eq!(bench.finished(), vec![(0, generation, false)]);
    }

    #[test]
    fn a_gain_change_during_the_wait_applies_from_the_first_frame() {
        let mut bench = Bench::new();
        let generation = bench.start(0, &constant_clip(2_000, 1, 1.0), &settings());
        let mut left = bench.left_after_wait(1, 1_472);
        bench.gain(0, generation, 0.25);
        left.extend(bench.left(10));
        assert!(silent(&left[..1_472]));
        assert!(left[1_472..1_472 + 2_000].iter().all(|sample| same(*sample, 0.25)));
    }

    #[test]
    fn waiting_and_ending_allocate_nothing() {
        let mut bench = Bench::new();
        for slot in 0..8 {
            bench.start(slot, &constant_clip(3_000, 2, 0.1), &settings());
        }
        let generation = bench.start(8, &constant_clip(3_000, 2, 0.1), &settings());
        bench.gain(8, generation, 0.5);
        bench.stop(8, generation);
        assert_no_alloc(|| {
            for block in 0..20 {
                std::hint::black_box(bench.bank.render(if block == 0 { 1_472 } else { 0 }));
            }
        });
        assert_eq!(bench.finished().len(), 9);
    }

    // --- Step K: a stop waits as long as a start -------------------------------------------

    #[test]
    fn a_restart_in_one_block_leaves_no_gap_and_starts_the_new_voice_as_the_old_one_fades() {
        for wait in [0, 1, 479, 480, 481, 1_472, 1_760, 2_000] {
            let mut bench = Bench::new();
            let old = bench.start(0, &constant_clip(48_000, 1, 1.0), &settings());
            bench.left(1);
            bench.stop(0, old);
            bench.start(1, &constant_clip(48_000, 1, 0.25), &settings());
            let left = bench.left_after_wait(8, wait);
            assert!(left[..wait].iter().all(|sample| same(*sample, 1.0)), "wait {wait}");
            // The new voice begins on the first frame of the fade.
            assert!(left[wait] > 1.24 && left[wait] < 1.25, "wait {wait}: {}", left[wait]);
            assert!(
                left[wait..wait + 480].windows(2).all(|pair| pair[0] > pair[1]),
                "wait {wait}"
            );
            assert!(
                left[wait + 479..].iter().all(|sample| same(*sample, 0.25)),
                "wait {wait}"
            );
            assert_eq!(bench.finished(), vec![(0, old, false)], "wait {wait}");
        }
    }

    #[test]
    fn a_second_stop_and_a_gain_change_do_not_move_a_stop_that_waits() {
        let mut bench = Bench::new();
        let generation = bench.start(0, &constant_clip(48_000, 1, 1.0), &settings());
        bench.left(1);
        bench.stop(0, generation);
        let mut left = bench.left_after_wait(1, 1_472);
        bench.stop(0, generation);
        bench.gain(0, generation, 0.5);
        left.extend(bench.left_after_wait(7, 1_472));
        assert!(left[..1_472].iter().all(|sample| same(*sample, 1.0)));
        assert!(left[1_472] < 1.0 && left[1_472 + 478] > 0.0);
        assert!(silent(&left[1_472 + 479..]));
        assert_eq!(bench.finished(), vec![(0, generation, false)], "reported once");
    }

    #[test]
    fn a_gain_ramp_before_a_stop_goes_on_and_the_fade_starts_from_it() {
        let mut bench = Bench::new();
        let clip = constant_clip(48_000, 1, 1.0);
        let generation = bench.start(0, &clip, &settings());
        bench.left(1);
        bench.gain(0, generation, 0.5);
        bench.stop(0, generation);
        let left = bench.left_after_wait(5, 1_472);
        assert!(left[479..1_472].iter().all(|sample| same(*sample, 0.5)));
        assert!(left[1_472] < 0.5 && left[1_472] > 0.49);
        assert!(silent(&left[1_472 + 479..]));
        // A muted voice has nothing to fade: it ends with the wait.
        let muted = bench.start(
            1,
            &clip,
            &VoiceSettings {
                muted: true,
                ..settings()
            },
        );
        bench.left(1);
        assert_eq!(bench.finished(), vec![(0, generation, false)]);
        bench.stop(1, muted);
        bench.left_after_wait(3, 1_472);
        assert!(bench.finished().is_empty(), "the stop still waits");
        bench.left(1);
        assert_eq!(bench.finished(), vec![(1, muted, false)]);
    }

    #[test]
    fn a_clip_that_ends_while_its_stop_waits_ends_there_and_once() {
        let mut bench = Bench::new();
        let generation = bench.start(0, &constant_clip(1_000, 1, 0.5), &settings());
        bench.left(1);
        bench.stop(0, generation);
        let left = bench.left_after_wait(8, 1_472);
        assert!(left[..520].iter().all(|sample| same(*sample, 0.5)));
        assert!(silent(&left[520..]));
        assert_eq!(bench.finished(), vec![(0, generation, false)]);
    }

    #[test]
    fn a_loop_wraps_on_while_its_stop_waits() {
        let mut bench = Bench::new();
        let clip = Arc::new(AudioClip {
            channels: 1,
            samples: (1..=100).map(frame_number).collect(),
        });
        let looping = VoiceSettings {
            looping: true,
            ..settings()
        };
        let generation = bench.start(0, &clip, &looping);
        bench.left(1);
        bench.stop(0, generation);
        let left = bench.left_after_wait(6, 1_472);
        for (index, sample) in left[..1_472].iter().enumerate() {
            assert!(same(*sample, frame_number((480 + index) % 100 + 1)), "frame {index}");
        }
        assert!(silent(&left[1_472 + 479..]));
        assert_eq!(bench.finished(), vec![(0, generation, false)]);
    }

    #[test]
    fn a_full_bank_whose_stops_wait_lets_every_voice_go_once_and_allocates_nothing() {
        let mut bench = Bench::new();
        let clip = constant_clip(48_000, 2, 0.01);
        let generations: Vec<u64> = (0..MAX_VOICES)
            .map(|slot| bench.start(slot, &clip, &settings()))
            .collect();
        bench.left(1);
        for (slot, generation) in generations.iter().enumerate() {
            bench.stop(slot, *generation);
        }
        // 1472 frames of wait and 480 of fade end in the fifth block.
        assert_no_alloc(|| {
            for _ in 0..4 {
                std::hint::black_box(bench.bank.render(1_472));
            }
        });
        assert!(
            bench.finished().is_empty(),
            "the voices hold their slots until they are silent"
        );
        assert_no_alloc(|| {
            std::hint::black_box(bench.bank.render(1_472));
        });
        assert_eq!(bench.finished().len(), MAX_VOICES);
        // The slots are free again.
        bench.start(0, &clip, &settings());
        assert!(!silent(&bench.left(1)));
        assert!(bench.finished().is_empty());
    }

    #[test]
    fn aborting_a_voice_whose_stop_waits_reports_it_once() {
        let mut bench = Bench::new();
        let generation = bench.start(0, &constant_clip(48_000, 1, 0.5), &settings());
        bench.left(1);
        bench.stop(0, generation);
        bench.left_after_wait(1, 1_472);
        bench.bank.abort_all();
        bench.left(8);
        assert_eq!(bench.finished(), vec![(0, generation, true)]);
    }
}
