//! The mix plan: what the mixer plays, computed from the document and the Program scene.
//!
//! Gains are linear target values. The mixer ramps between them.

use std::collections::HashSet;

use bridge_contract::{DeviceId, SourceId};
use bridge_platform::is_visual_source;
use bridge_project::{
    AssetId, AudioChannel, AudioEffect, AudioEffectKind, ChannelId, Compressor, EffectId, ElementKind, EqBand,
    EqFilter, HighPass, Limiter, NoiseGate, Project, Scene, SourceKind,
};
use bridge_session::{LiveMix, ProgramView};

use crate::gain::db_to_gain;
use crate::routing::{ChannelRouteInput, OverlayRouteInput, route_channel, route_overlay_bus, scene_has_solo};

/// `AudioSource.deviceId` for system audio (D6).
pub const SYSTEM_DEVICE_ID: &str = "system";
/// `AudioSource.deviceId` for a browser tab of the operator (D6). A page Bridge renders is a `browser`
/// source and plays as [`SourceInput::Page`].
pub const BROWSER_TAB_DEVICE_ID: &str = "moonbase:browser-tab";

/// What the mixer plays.
#[derive(Debug, Clone, PartialEq)]
pub struct MixPlan {
    /// Channels in document order.
    pub channels: Vec<ChannelPlan>,
    /// The master bus.
    pub master: MasterPlan,
    /// The overlay sound bus.
    pub overlay: OverlayBusPlan,
    /// What the plan left out, for the log. Never fatal.
    pub issues: Vec<PlanIssue>,
}

/// One mixer channel: sources → trim → effects → fader → pan → mute → sends.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelPlan {
    /// Channel id.
    pub id: ChannelId,
    /// Audio sources that have an input, in `sourceIds` order.
    pub sources: Vec<SourcePlan>,
    /// Input gain: `db_to_gain` of `trimDb` clamped to −24…24.
    pub trim: f64,
    /// Enabled, known effects in chain order.
    pub effects: Vec<EffectPlan>,
    /// Fader: `db_to_gain` of `faderDb` clamped to −60…12. −60 dB is 0.001, never 0.
    pub fader: f64,
    /// Pan, clamped to −1…1.
    pub pan: f64,
    /// 0.0 when muted, 1.0 otherwise. Applied before both sends.
    pub mute: f64,
    /// 1.0 or 0.0 from `route_channel`.
    pub program_send: f64,
    /// 1.0 or 0.0 from `route_channel`.
    pub monitor_send: f64,
    /// As in the document. Positive values delay the program only; a negative one plays as 0.
    pub sync_offset_ms: f64,
    /// `global`, or a visible `audioVisual` of the channel is in the Program scene, or a visible
    /// element of the Program scene shows a video or a web page of the channel.
    pub enabled_in_scene: bool,
}

/// One source of a channel.
#[derive(Debug, Clone, PartialEq)]
pub struct SourcePlan {
    /// Source id.
    pub source_id: SourceId,
    /// What to capture.
    pub input: SourceInput,
}

/// What an `audio` source captures.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceInput {
    /// An input device, by endpoint id.
    Device(DeviceId),
    /// System audio (`deviceId: "system"`).
    System,
    /// Audio of a browser tab. Bridge cannot play it.
    BrowserTab,
    /// A file in the asset cache.
    File(AssetId),
    /// The sound of a video, or of an animation that is a video file. It plays while a visible
    /// element of the Program scene shows the source: the sound of the picture on the screen.
    Video(SourceId),
    /// The sound of a web page, under the same condition.
    Page(SourceId),
}

/// One enabled effect of a chain.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectPlan {
    /// Effect id.
    pub id: EffectId,
    /// Type and parameters.
    pub params: EffectParams,
}

/// Parameters of a known effect.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectParams {
    /// `eq-band`.
    EqBand(EqBand),
    /// `high-pass`.
    HighPass(HighPass),
    /// `compressor`.
    Compressor(Compressor),
    /// `noise-gate`.
    NoiseGate(NoiseGate),
    /// `limiter`.
    Limiter(Limiter),
}

/// The master bus: sum → effects → volume → mute → program.
#[derive(Debug, Clone, PartialEq)]
pub struct MasterPlan {
    /// Enabled, known effects in chain order.
    pub effects: Vec<EffectPlan>,
    /// Linear volume, clamped to 0…1. It is not in dB.
    pub volume: f64,
    /// 0.0 when muted, 1.0 otherwise.
    pub mute: f64,
}

/// The overlay bus: effects → fader → mute.
///
/// Its program send feeds the master input. Its monitor send feeds the monitor sum.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayBusPlan {
    /// Enabled, known effects in chain order.
    pub effects: Vec<EffectPlan>,
    /// Fader: `db_to_gain` of `faderDb` clamped to −60…12.
    pub fader: f64,
    /// 0.0 when muted, 1.0 otherwise.
    pub mute: f64,
    /// 1.0 or 0.0 from `route_overlay_bus`, with `any_channel_solo` from the scene.
    pub program_send: f64,
    /// 1.0 or 0.0 from `route_overlay_bus`.
    pub monitor_send: f64,
}

/// An effect chain, named in a [`PlanIssue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chain {
    /// The chain of one channel.
    Channel(ChannelId),
    /// The master bus.
    Master,
    /// The overlay bus.
    Overlay,
}

/// Something the plan left out. Bridge logs it once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanIssue {
    /// An effect type this Bridge does not know. Bypassed.
    UnknownEffect {
        /// Chain the effect is in.
        chain: Chain,
        /// The effect.
        effect_id: EffectId,
        /// Its `type` string.
        kind: String,
    },
    /// An `eq-band` with a filter this Bridge does not know. Bypassed.
    UnknownEqFilter {
        /// Chain the effect is in.
        chain: Chain,
        /// The effect.
        effect_id: EffectId,
    },
    /// A channel lists a source that has no sound: a picture, a camera, a screen.
    NotAudio {
        /// The channel.
        channel_id: ChannelId,
        /// The source.
        source_id: SourceId,
    },
    /// A source already taken by an earlier channel. The first channel keeps it.
    SourceInTwoChannels {
        /// The later channel.
        channel_id: ChannelId,
        /// The source.
        source_id: SourceId,
    },
    /// A channel with a negative `syncOffsetMs`. Bridge cannot play a channel earlier, so it plays
    /// as 0: another channel can be delayed instead.
    NegativeSyncOffset(ChannelId),
}

const fn send(on: bool) -> f64 {
    if on { 1.0 } else { 0.0 }
}

fn trim_gain(db: f64) -> f64 {
    db_to_gain(db.clamp(-24.0, 24.0))
}

fn fader_gain(db: f64) -> f64 {
    db_to_gain(db.clamp(-60.0, 12.0))
}

impl MixPlan {
    /// The plan for what Program shows now. `None` before the first `session.load`.
    pub fn from_view(view: &ProgramView) -> Option<Self> {
        let loaded = view.project.as_ref()?;
        Some(Self::new(&loaded.project, view.scene()))
    }

    /// Puts the values of `mixer.set` over those of the document.
    pub(crate) fn apply_live(&mut self, live: &LiveMix) {
        for channel in &mut self.channels {
            let Some(strip) = live.channel(&channel.id) else {
                continue;
            };
            if let Some(db) = strip.trim_db() {
                channel.trim = trim_gain(db);
            }
            if let Some(db) = strip.level() {
                channel.fader = fader_gain(db);
            }
            if let Some(pan) = strip.pan() {
                channel.pan = pan.clamp(-1.0, 1.0);
            }
            if let Some(muted) = strip.muted() {
                channel.mute = send(!muted);
            }
        }
        if let Some(volume) = live.master().level() {
            self.master.volume = volume.clamp(0.0, 1.0);
        }
        if let Some(muted) = live.master().muted() {
            self.master.mute = send(!muted);
        }
        if let Some(db) = live.overlay().level() {
            self.overlay.fader = fader_gain(db);
        }
        if let Some(muted) = live.overlay().muted() {
            self.overlay.mute = send(!muted);
        }
    }

    /// `program` is the Program scene. `None` (no scenes) enables only `global` channels.
    pub fn new(project: &Project, program: Option<&Scene>) -> Self {
        let mut issues = Vec::new();
        let mixer = &project.audio_mixer;

        // Studio checks only `element.visibility`: a group has no flag of its own.
        let shown: HashSet<&ChannelId> = program
            .into_iter()
            .flat_map(|scene| &scene.elements)
            .filter(|element| element.visibility)
            .filter_map(|element| match &element.kind {
                ElementKind::AudioVisual(channel) => Some(&channel.channel_id),
                _ => None,
            })
            .collect();

        // The videos and web pages a visible element of the scene shows. Their sound plays with them.
        let shown_sources: HashSet<&SourceId> = program
            .into_iter()
            .flat_map(|scene| &scene.elements)
            .filter(|element| element.visibility)
            .filter_map(|element| element.source_id())
            .filter(|id| project.source(id).is_some_and(is_visual_source))
            .collect();

        let enabled: Vec<bool> = mixer
            .channels
            .iter()
            .map(|channel| {
                channel.global
                    || shown.contains(&channel.id)
                    || channel.source_ids.iter().any(|id| shown_sources.contains(id))
            })
            .collect();
        let route_inputs: Vec<ChannelRouteInput> = mixer
            .channels
            .iter()
            .zip(&enabled)
            .map(|(channel, &enabled_in_scene)| ChannelRouteInput {
                enabled_in_scene,
                monitoring: channel.monitoring,
                solo: channel.solo,
                any_solo_in_scene: false,
            })
            .collect();
        let any_solo = scene_has_solo(&route_inputs);

        let mut claimed: HashSet<SourceId> = HashSet::new();
        let mut channels = Vec::with_capacity(mixer.channels.len());
        for (channel, input) in mixer.channels.iter().zip(route_inputs) {
            let route = route_channel(ChannelRouteInput {
                any_solo_in_scene: any_solo,
                ..input
            });
            let sources = channel_sources(project, channel, &mut claimed, &mut issues);
            if channel.sync_offset_ms < 0.0 {
                issues.push(PlanIssue::NegativeSyncOffset(channel.id.clone()));
            }
            channels.push(ChannelPlan {
                id: channel.id.clone(),
                sources,
                trim: trim_gain(channel.trim_db),
                effects: effects(&channel.effects, &Chain::Channel(channel.id.clone()), &mut issues),
                fader: fader_gain(channel.fader_db),
                pan: channel.pan.clamp(-1.0, 1.0),
                mute: send(!channel.muted),
                program_send: send(route.program),
                monitor_send: send(route.monitor),
                sync_offset_ms: channel.sync_offset_ms,
                enabled_in_scene: input.enabled_in_scene,
            });
        }

        let master = MasterPlan {
            effects: effects(&mixer.master.effects, &Chain::Master, &mut issues),
            volume: mixer.master.volume.clamp(0.0, 1.0),
            mute: send(!mixer.master.muted),
        };
        let bus = &mixer.overlay;
        let bus_route = route_overlay_bus(OverlayRouteInput {
            monitoring: bus.monitoring,
            solo: bus.solo,
            any_channel_solo: any_solo,
        });
        let overlay = OverlayBusPlan {
            effects: effects(&bus.effects, &Chain::Overlay, &mut issues),
            fader: fader_gain(bus.fader_db),
            mute: send(!bus.muted),
            program_send: send(bus_route.program),
            monitor_send: send(bus_route.monitor),
        };

        Self {
            channels,
            master,
            overlay,
            issues,
        }
    }

    /// Every source input of every channel, played or not (D5: all of them are opened).
    pub fn inputs(&self) -> impl Iterator<Item = &SourcePlan> {
        self.channels.iter().flat_map(|channel| &channel.sources)
    }
}

/// The audio sources of one channel that have an input. `claimed` holds the sources of earlier
/// channels.
fn channel_sources(
    project: &Project,
    channel: &AudioChannel,
    claimed: &mut HashSet<SourceId>,
    issues: &mut Vec<PlanIssue>,
) -> Vec<SourcePlan> {
    let mut sources = Vec::new();
    for source_id in &channel.source_ids {
        // `bridge-project` already reported a missing source.
        let Some(source) = project.source(source_id) else {
            continue;
        };
        if is_visual_source(source) {
            // One input for the source, whatever number of elements show it: the key is taken from
            // the first visible element when the mixer opens it.
            if claimed.insert(source_id.clone()) {
                let input = match &source.kind {
                    SourceKind::Browser(_) => SourceInput::Page(source_id.clone()),
                    _ => SourceInput::Video(source_id.clone()),
                };
                sources.push(SourcePlan {
                    source_id: source_id.clone(),
                    input,
                });
            } else {
                issues.push(PlanIssue::SourceInTwoChannels {
                    channel_id: channel.id.clone(),
                    source_id: source_id.clone(),
                });
            }
            continue;
        }
        let SourceKind::Audio(audio) = &source.kind else {
            issues.push(PlanIssue::NotAudio {
                channel_id: channel.id.clone(),
                source_id: source_id.clone(),
            });
            continue;
        };
        if !claimed.insert(source_id.clone()) {
            issues.push(PlanIssue::SourceInTwoChannels {
                channel_id: channel.id.clone(),
                source_id: source_id.clone(),
            });
            continue;
        }
        // `deviceId` wins over `assetId`.
        let input = match (&audio.device_id, &audio.asset_id) {
            (Some(device), _) => match device.as_ref() {
                SYSTEM_DEVICE_ID => SourceInput::System,
                BROWSER_TAB_DEVICE_ID => SourceInput::BrowserTab,
                _ => SourceInput::Device(device.clone()),
            },
            (None, Some(asset)) => SourceInput::File(asset.clone()),
            (None, None) => continue,
        };
        sources.push(SourcePlan {
            source_id: source_id.clone(),
            input,
        });
    }
    sources
}

/// The enabled, known effects of one chain, in order.
fn effects(chain: &[AudioEffect], at: &Chain, issues: &mut Vec<PlanIssue>) -> Vec<EffectPlan> {
    let mut plan = Vec::new();
    for effect in chain.iter().filter(|effect| effect.enabled) {
        let params = match &effect.kind {
            AudioEffectKind::Unknown { kind } => {
                issues.push(PlanIssue::UnknownEffect {
                    chain: at.clone(),
                    effect_id: effect.id.clone(),
                    kind: kind.clone(),
                });
                continue;
            }
            AudioEffectKind::EqBand(band) if band.filter == EqFilter::Unknown => {
                issues.push(PlanIssue::UnknownEqFilter {
                    chain: at.clone(),
                    effect_id: effect.id.clone(),
                });
                continue;
            }
            AudioEffectKind::EqBand(band) => EffectParams::EqBand(band.clone()),
            AudioEffectKind::HighPass(params) => EffectParams::HighPass(params.clone()),
            AudioEffectKind::Compressor(params) => EffectParams::Compressor(params.clone()),
            AudioEffectKind::NoiseGate(params) => EffectParams::NoiseGate(params.clone()),
            AudioEffectKind::Limiter(params) => EffectParams::Limiter(params.clone()),
        };
        plan.push(EffectPlan {
            id: effect.id.clone(),
            params,
        });
    }
    plan
}
