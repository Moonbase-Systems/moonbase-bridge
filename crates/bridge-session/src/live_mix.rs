//! Mixer values a hand changes live (`mixer.set`), over the values of the document.
//!
//! A move of a fader is many values and one document change at its end. Each live value remembers
//! what the document said when it was set, so an unrelated edit in between does not take the
//! fader back, and the change of the same field in the document takes over.

use std::collections::HashMap;

use bridge_contract::{MixerSet, MixerTarget};
use bridge_project::{AudioMixer, ChannelId};

/// One live value.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Held<T> {
    value: T,
    /// The value of the document when this one was set.
    document: T,
}

impl<T: Copy + PartialEq> Held<T> {
    fn set(place: &mut Option<Self>, value: Option<T>, document: T) {
        if let Some(value) = value {
            *place = Some(Self { value, document });
        }
    }

    /// Lets go of the value when the document has another one now.
    fn follow(place: &mut Option<Self>, document: T) {
        if place.is_some_and(|held| held.document != document) {
            *place = None;
        }
    }
}

/// The live values of one strip. A field without one plays as the document says.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LiveStrip {
    trim_db: Option<Held<f64>>,
    level: Option<Held<f64>>,
    pan: Option<Held<f64>>,
    muted: Option<Held<bool>>,
}

impl LiveStrip {
    /// Input gain in dB. Channels only.
    pub fn trim_db(&self) -> Option<f64> {
        self.trim_db.map(|held| held.value)
    }

    /// The fader in dB, or the linear volume of the master.
    pub fn level(&self) -> Option<f64> {
        self.level.map(|held| held.value)
    }

    /// Pan. Channels only.
    pub fn pan(&self) -> Option<f64> {
        self.pan.map(|held| held.value)
    }

    /// Mute.
    pub fn muted(&self) -> Option<bool> {
        self.muted.map(|held| held.value)
    }
}

/// The live values of the whole mixer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveMix {
    channels: HashMap<ChannelId, LiveStrip>,
    master: LiveStrip,
    overlay: LiveStrip,
}

impl LiveMix {
    /// The live values of a channel, `None` when it has none.
    pub fn channel(&self, id: &ChannelId) -> Option<&LiveStrip> {
        self.channels.get(id)
    }

    /// The live values of the master bus.
    pub fn master(&self) -> &LiveStrip {
        &self.master
    }

    /// The live values of the overlay bus.
    pub fn overlay(&self) -> &LiveStrip {
        &self.overlay
    }

    /// Takes the values of `set` over those of `mixer`, the loaded document.
    ///
    /// # Errors
    /// Why the strip cannot have them. Nothing changed then.
    pub fn set(&mut self, mixer: &AudioMixer, set: &MixerSet) -> Result<(), &'static str> {
        let nothing = [set.trim_db, set.fader_db, set.volume, set.pan]
            .iter()
            .all(Option::is_none)
            && set.muted.is_none();
        if nothing {
            return Err("there is no value to set");
        }
        if (set.target == MixerTarget::Channel) != set.channel_id.is_some() {
            return Err("channelId goes with the target channel, and only with it");
        }
        match set.target {
            MixerTarget::Channel => {
                if set.volume.is_some() {
                    return Err("a channel has faderDb, not volume");
                }
                let id = ChannelId(set.channel_id.clone().unwrap_or_default());
                let Some(channel) = mixer.channels.iter().find(|channel| channel.id == id) else {
                    return Err("the loaded document has no such channel");
                };
                let strip = self.channels.entry(id).or_default();
                Held::set(&mut strip.trim_db, set.trim_db, channel.trim_db);
                Held::set(&mut strip.level, set.fader_db, channel.fader_db);
                Held::set(&mut strip.pan, set.pan, channel.pan);
                Held::set(&mut strip.muted, set.muted, channel.muted);
            }
            MixerTarget::Master => {
                if set.trim_db.is_some() || set.fader_db.is_some() || set.pan.is_some() {
                    return Err("the master has volume and muted only");
                }
                Held::set(&mut self.master.level, set.volume, mixer.master.volume);
                Held::set(&mut self.master.muted, set.muted, mixer.master.muted);
            }
            MixerTarget::Overlay => {
                if set.trim_db.is_some() || set.volume.is_some() || set.pan.is_some() {
                    return Err("the overlay bus has faderDb and muted only");
                }
                Held::set(&mut self.overlay.level, set.fader_db, mixer.overlay.fader_db);
                Held::set(&mut self.overlay.muted, set.muted, mixer.overlay.muted);
            }
        }
        Ok(())
    }

    /// Lets go of every value whose field `mixer`, the new document, changed.
    pub(crate) fn follow(&mut self, mixer: &AudioMixer) {
        self.channels.retain(|id, strip| {
            let Some(channel) = mixer.channels.iter().find(|channel| channel.id == *id) else {
                return false;
            };
            Held::follow(&mut strip.trim_db, channel.trim_db);
            Held::follow(&mut strip.level, channel.fader_db);
            Held::follow(&mut strip.pan, channel.pan);
            Held::follow(&mut strip.muted, channel.muted);
            *strip != LiveStrip::default()
        });
        Held::follow(&mut self.master.level, mixer.master.volume);
        Held::follow(&mut self.master.muted, mixer.master.muted);
        Held::follow(&mut self.overlay.level, mixer.overlay.fader_db);
        Held::follow(&mut self.overlay.muted, mixer.overlay.muted);
    }
}
