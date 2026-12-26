//! What pages play, on its way from the browser helper to the mix.
//!
//! The helper hands over the sound of every page that plays. Here it goes into the sink that the mix
//! registered for the page ([`VisualSounds`]), or nowhere: a page without a channel in the mix, or
//! one that is not on Program, is silent.

use std::collections::HashMap;

use bridge_pages::wire::{PageId, SOUND_CHANNELS, SOUND_RATE, Sound};

use crate::audio_live::{AudioFormat, AudioWriter};
use crate::browser::BrowserKey;
use crate::clock::MediaClock;
use crate::live::LiveStatus;
use crate::visual_sound::VisualSounds;

/// The rings pages play into, on the thread that reads one helper.
pub(super) struct PageSounds {
    sounds: VisualSounds,
    rings: HashMap<PageId, Ring>,
}

struct Ring {
    /// Which registration of the sink the ring belongs to.
    generation: u64,
    writer: AudioWriter,
}

impl PageSounds {
    pub(super) fn new(sounds: VisualSounds) -> Self {
        Self {
            sounds,
            rings: HashMap::new(),
        }
    }

    /// Plays `sound` of the page `key`. `now_ns` is the system's monotonic clock, which the helper
    /// stamped the sound with.
    pub(super) fn play(&mut self, key: &BrowserKey, mut sound: Sound, now_ns: u64) {
        let Some(target) = self.sounds.page_target(key) else {
            self.rings.remove(&sound.page);
            return;
        };
        let current = self
            .rings
            .get(&sound.page)
            .is_some_and(|ring| ring.generation == target.generation);
        if !current {
            let channels = u16::try_from(SOUND_CHANNELS).ok();
            let Some(format) = channels.and_then(|channels| AudioFormat::new(SOUND_RATE, channels)) else {
                return;
            };
            let ring = Ring {
                generation: target.generation,
                writer: target.sink.start(format),
            };
            self.rings.insert(sound.page, ring);
        }
        let Some(ring) = self.rings.get_mut(&sound.page) else {
            return;
        };
        for sample in &mut sound.samples {
            *sample = playable(*sample);
        }
        let played_ns = MediaClock::before_now(now_ns.saturating_sub(sound.played_ns));
        ring.writer.write(&sound.samples, Some(played_ns));
        target.sink.set_status(LiveStatus::Live);
    }

    /// Lets go of the rings of pages that are gone.
    pub(super) fn keep(&mut self, open: impl Fn(PageId) -> bool) {
        self.rings.retain(|&page, _| open(page));
    }
}

/// A sample as a sound card would play it. A page can compute any number, and one that is not finite
/// would stay in the filters of the mix for good.
fn playable(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// The system's monotonic clock, which the helper reads too.
pub(super) fn monotonic_ns() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    std::time::Duration::try_from(now).map_or(0, |now| u64::try_from(now.as_nanos()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::audio_live::{AudioLive, AudioSink};
    use crate::manager::SessionKey;
    use crate::visual_sound::Attachment;

    fn key() -> BrowserKey {
        BrowserKey {
            url: crate::check_address("http://127.0.0.1:2/", 1).unwrap(),
            width: 4,
            height: 2,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        }
    }

    fn sound(page: PageId, value: f32) -> Sound {
        Sound {
            page,
            played_ns: 0,
            samples: vec![value; 960],
        }
    }

    fn listen(sounds: &VisualSounds) -> (Attachment, AudioLive) {
        let (sink, live) = AudioSink::new();
        (sounds.attach(SessionKey::Browser(key()), sink), live)
    }

    #[test]
    fn a_page_plays_only_while_the_mix_listens() {
        let sounds = VisualSounds::default();
        let mut pages = PageSounds::new(sounds.clone());
        pages.play(&key(), sound(1, 0.5), 0);
        assert!(pages.rings.is_empty());

        let (attachment, live) = listen(&sounds);
        assert_eq!(*live.status.borrow(), LiveStatus::Starting);
        pages.play(&key(), sound(1, 0.5), 0);
        pages.play(&key(), sound(1, 0.5), 0);
        assert_eq!(*live.status.borrow(), LiveStatus::Live);
        assert_eq!(live.take_reader().unwrap().available_frames(), 960);

        // The mix came back after a while: a new ring, with nothing of the old one.
        drop(attachment);
        let (_attachment, live) = listen(&sounds);
        pages.play(&key(), sound(1, 0.5), 0);
        assert_eq!(live.take_reader().unwrap().available_frames(), 480);
    }

    #[test]
    fn a_page_that_opens_again_gets_a_ring_of_its_own() {
        let sounds = VisualSounds::default();
        let mut pages = PageSounds::new(sounds.clone());
        let (_attachment, live) = listen(&sounds);
        pages.play(&key(), sound(1, 0.5), 0);
        drop(live.take_reader());
        pages.keep(|page| page == 2);
        assert!(pages.rings.is_empty());
        pages.play(&key(), sound(2, 0.5), 0);
        assert_eq!(live.take_reader().unwrap().available_frames(), 480);
    }

    #[test]
    fn no_number_of_a_page_reaches_the_mix_that_a_sound_card_would_not_play() {
        assert_eq!(playable(0.25).to_bits(), 0.25_f32.to_bits());
        assert_eq!(playable(9.0).to_bits(), 1.0_f32.to_bits());
        assert_eq!(playable(-9.0).to_bits(), (-1.0_f32).to_bits());
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(playable(sample).to_bits(), 0.0_f32.to_bits());
        }
    }
}
