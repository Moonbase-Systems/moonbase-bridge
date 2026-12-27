//! The microphone sound of the director plugin (`GET /director/microphones/...`).
//!
//! The mixer copies the channels the director names into a history of the last 5 seconds
//! (`bridge_audio::ChannelSound`); a task follows the plugin and the document, and a request reads
//! and resamples on its own thread. Without a plugin that asked for audio the mixer copies nothing.

use std::sync::OnceLock;
use std::time::Duration;

use bridge_audio::{ChannelSound, SoundRate};
use bridge_director::{Handle, MicrophoneSound};
use bridge_server::{DirectorSound, SoundAnswer};
use tokio::time::{MissedTickBehavior, interval};

/// How often the heard channels follow the plugin and the document.
const PERIOD: Duration = Duration::from_millis(100);

/// The sound, and the director it belongs to once both run.
#[derive(Default)]
pub(crate) struct Heard {
    ports: OnceLock<(Handle, ChannelSound)>,
}

impl DirectorSound for Heard {
    fn sound(&self, microphone_id: &str, from: Option<u64>) -> SoundAnswer {
        let Some((director, sound)) = self.ports.get() else {
            return SoundAnswer::Unknown;
        };
        let MicrophoneSound::Channel {
            channel_id,
            sample_rate,
        } = director.microphone_sound(microphone_id)
        else {
            return SoundAnswer::Unknown;
        };
        let rate = if sample_rate == SoundRate::Hz16000.hz() {
            SoundRate::Hz16000
        } else {
            SoundRate::Hz48000
        };
        answer(sound, &channel_id, from, rate)
    }
}

fn answer(
    sound: &ChannelSound,
    channel_id: &bridge_project::ChannelId,
    from: Option<u64>,
    rate: SoundRate,
) -> SoundAnswer {
    let chunk = sound.read(channel_id, from, rate);
    if chunk.samples.is_empty() {
        return SoundAnswer::NotYet { next: chunk.next };
    }
    SoundAnswer::Samples {
        rate: rate.hz(),
        first: chunk.first,
        next: chunk.next,
        pcm: chunk.samples.iter().flat_map(|sample| sample.to_le_bytes()).collect(),
    }
}

/// Gives the sound its director and starts the task. Without a mixer there is no sound.
pub(crate) fn start(heard: &std::sync::Arc<Heard>, director: Option<&Handle>, sound: Option<ChannelSound>) {
    let (Some(director), Some(sound)) = (director, sound) else {
        return;
    };
    let _ = heard.ports.set((director.clone(), sound.clone()));
    let director = director.clone();
    tokio::spawn(async move {
        let mut ticks = interval(PERIOD);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            sound.hear(&director.heard_channels());
        }
    });
}
