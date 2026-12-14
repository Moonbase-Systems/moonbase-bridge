//! Program mix of MoonBase Bridge.
//!
//! [`MixPlan`] turns the loaded document and the Program scene into what the mixer plays, in the
//! order of Studio's Web Audio graph (`docs/stage-9-audio.md`, D8): sources → trim → effects → fader
//! → pan → mute → program and monitor sends. It is a pure function, so routing is tested without
//! devices or threads. DSP, the mixer thread, and `PcmBus` follow in later steps.

mod block;
#[expect(dead_code, reason = "the mixer engine uses it in the next commit")]
mod drift;
mod gain;
mod plan;
mod routing;

pub use block::{BLOCK_FRAMES, BLOCK_NS, CHANNELS, SAMPLE_RATE};
pub use gain::db_to_gain;
pub use plan::{
    BROWSER_TAB_DEVICE_ID, Chain, ChannelPlan, EffectParams, EffectPlan, MasterPlan, MixPlan, OverlayBusPlan,
    PlanIssue, SYSTEM_DEVICE_ID, SourceInput, SourcePlan,
};
pub use routing::{ChannelRouteInput, OverlayRouteInput, Route, route_channel, route_overlay_bus, scene_has_solo};
