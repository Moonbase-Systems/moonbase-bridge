//! Program mix of Moonbase Bridge.
//!
//! [`MixPlan`] turns the loaded document and the Program scene into what the mixer plays, in the
//! order of Studio's Web Audio graph (`docs/stage-9-audio.md`, D8): sources → trim → effects → fader
//! → pan → mute → program and monitor sends. It is a pure function, so routing is tested without
//! devices or threads.
//!
//! The mixer (step D) runs on its own threads. It makes 10 ms blocks at 48 kHz from the media
//! clock, reads each source through a drift compensator (a PI controller steering `rubato`), mixes
//! the channels in a graph built off the real-time thread, and writes the program into a
//! [`PcmBus`] for the encoder. Effects (biquad filters, noise gate, compressor and limiter) run in
//! the channel and master chains, ported from what Chrome's Web Audio does, so the mix sounds as
//! Studio's preview did.

mod block;
mod control;
mod decimate;
mod delay;
mod drift;
mod effects;
mod engine;
#[cfg(test)]
mod engine_tests;
mod gain;
mod graph;
mod meter;
mod mixer;
mod monitor;
mod overlay;
mod pan;
mod pcm;
mod plan;
mod ramp;
mod routing;
mod sound;
#[cfg(test)]
mod test_alloc;
#[cfg(test)]
mod testing;
mod voices;

#[cfg(test)]
#[global_allocator]
static ALLOCATOR: test_alloc::CountingAllocator = test_alloc::CountingAllocator;

pub use block::{BLOCK_FRAMES, BLOCK_NS, CHANNELS, SAMPLE_RATE};
pub use gain::db_to_gain;
pub use mixer::{AudioSourceEvent, CompressorReduction, MixStats, Mixer, MixerConfig, SourceMixStats};
pub use monitor::{MonitorConfig, MonitorStats};
pub use overlay::{ClipLoader, OverlayConfig, OverlayDesk};
pub use pcm::{
    IDLE_KEEP_FRAMES, PCM_CAPACITY_FRAMES, PROGRAM_RESERVE_FRAMES, PcmBus, PcmRead, PcmSubscription, samples_for_tick,
};
pub use plan::{
    BROWSER_TAB_DEVICE_ID, Chain, ChannelPlan, EffectParams, EffectPlan, MasterPlan, MixPlan, OverlayBusPlan,
    PlanIssue, SYSTEM_DEVICE_ID, SourceInput, SourcePlan,
};
pub use routing::{ChannelRouteInput, OverlayRouteInput, Route, route_channel, route_overlay_bus, scene_has_solo};
pub use sound::{ChannelSound, MAX_HEARD_CHANNELS, SoundChunk, SoundRate};
pub use voices::{AudioClip, VoiceBank};
