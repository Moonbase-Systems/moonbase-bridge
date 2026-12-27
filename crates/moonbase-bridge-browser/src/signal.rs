//! Keeps the sound of a page coming while the page is silent.
//!
//! The engine hands over the sound of a page only while it is heard. It notices a new sound up to
//! 0.1 s late and stops two seconds after the last one, so the beginning of nearly every notification
//! would be cut. While the mix listens, the page therefore plays a constant level that the engine
//! takes for sound: no one can hear it, a loudspeaker does not move with it. [`Signal`] takes it out
//! again before the sound leaves this program.

/// The level. The engine calls everything below -72 dB silence; this is -68 dB.
const LEVEL: f32 = 0.0004;
/// How far a sample of the signal may be from [`LEVEL`].
const NEAR: f32 = 0.000_001;

/// The world the scripts run in. The page cannot reach into it.
pub(crate) const WORLD: &str = "moonbase-signal";

/// Plays the signal. Only in the page itself: one is enough, and frames of the same process run it too.
pub(crate) const START: &str = "if (window === window.top && !globalThis.signal) {
    const context = new AudioContext({ latencyHint: 'playback' });
    const source = context.createConstantSource();
    source.offset.value = 0.0004;
    source.connect(context.destination);
    source.start();
    globalThis.signal = context;
}";

pub(crate) const STOP: &str = "globalThis.signal?.close(); globalThis.signal = undefined;";

/// Takes the signal out of what the engine hands over.
///
/// A packet that holds nothing but the signal shows that it plays, and one of zeros that it does not.
/// Between them the last answer holds, so sound of the page changes nothing.
#[derive(Debug, Default)]
pub(crate) struct Signal {
    plays: bool,
}

impl Signal {
    pub(crate) fn remove(&mut self, samples: &mut [f32]) {
        if samples.iter().all(|sample| (sample - LEVEL).abs() <= NEAR) {
            self.plays = true;
            // Silence, to the last bit.
            samples.fill(0.0);
            return;
        }
        if samples.iter().all(|sample| *sample == 0.0) {
            self.plays = false;
        }
        if self.plays {
            for sample in samples {
                *sample -= LEVEL;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::float_cmp, reason = "silence is exactly zero")]

    use super::*;

    #[test]
    fn the_script_plays_the_level_that_is_taken_out() {
        assert!(START.contains(&format!("offset.value = {LEVEL};")));
    }

    #[test]
    fn silence_is_silent_with_and_without_the_signal() {
        let mut signal = Signal::default();
        for level in [0.0, LEVEL, LEVEL + NEAR / 2.0, 0.0] {
            let mut samples = [level; 8];
            signal.remove(&mut samples);
            assert_eq!(samples, [0.0; 8]);
        }
    }

    #[test]
    fn the_sound_of_the_page_stays_as_it_was() {
        let mut signal = Signal::default();
        let page = [0.5, -0.5, 0.0, 0.25];
        // No signal was seen: nothing is taken.
        let mut samples = page;
        signal.remove(&mut samples);
        assert_eq!(samples, page);
        // With it, the sound comes with the signal under it.
        signal.remove(&mut [LEVEL; 4]);
        for _ in 0..2 {
            let mut samples = page.map(|sample| sample + LEVEL);
            signal.remove(&mut samples);
            for (heard, played) in samples.iter().zip(page) {
                assert!((heard - played).abs() < NEAR);
            }
        }
        // The signal ended.
        signal.remove(&mut [0.0; 4]);
        let mut samples = page;
        signal.remove(&mut samples);
        assert_eq!(samples, page);
    }
}
