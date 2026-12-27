//! The "audio-control" thread's state: sessions, slots, graph building, source reports, and
//! everything that logs.
//!
//! The mixer thread never waits for it. Every pass looks at the Program view, opens and releases
//! sessions, builds a new graph when the view changed, and sends the result to the mixer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bridge_contract::{SourceError, SourceId, SourceRecovered, source_error_code};
use bridge_platform::{
    AudioKey, AudioManager, AudioSubscription, FilmClock, LiveStatus, LoopbackState, PageSound, scene_page_key,
    scene_video_key,
};
use bridge_project::{AssetId, ChannelId, Project, Scene};
use bridge_session::{LiveMix, ProgramView};
use tokio::sync::mpsc;

use crate::block::MAX_INPUTS;
use crate::drift::{DriftCompensator, InputStats};
use crate::engine::{Command, Garbage, MixCounters};
use crate::graph::{Levels, MixGraph, Strip, Tap, Taps, build_graph, plan_levels};
use crate::meter::MeterBoard;
use crate::mixer::{AudioSourceEvent, MixStats};
use crate::pcm::PcmBus;
use crate::plan::{MixPlan, SourceInput};
use crate::sound::{ChannelSound, SoundBlock};

/// Why a source cannot be given a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyProblem {
    /// This Bridge cannot play it.
    Unsupported(&'static str),
    /// The file of the asset is not in the document or not in the cache.
    AssetMissing(AssetId),
    /// A video or a web page that nothing plays now: no visible element shows it in the Program scene,
    /// its picture cannot be opened, or pages have no sound here. Not reported here, because the renderer reports the picture.
    NoPicture,
}

/// The session key of a source.
///
/// `scene` is the Program scene. The key of a video or a web page is the key its picture has there.
/// `bridge_port` is there while pages have sound.
pub(crate) fn audio_key(
    input: &SourceInput,
    project: &Project,
    scene: Option<&Scene>,
    bridge_port: Option<u16>,
) -> Result<AudioKey, KeyProblem> {
    match input {
        SourceInput::Page(source_id) => scene
            .zip(bridge_port)
            .and_then(|(scene, port)| scene_page_key(project, scene, source_id, port))
            .and_then(Result::ok)
            .map(AudioKey::Page)
            .ok_or(KeyProblem::NoPicture),
        SourceInput::Video(source_id) => scene
            .and_then(|scene| scene_video_key(project, scene, source_id))
            .and_then(Result::ok)
            .map(AudioKey::Video)
            .ok_or(KeyProblem::NoPicture),
        SourceInput::Device(id) => Ok(AudioKey::Input { endpoint: id.0.clone() }),
        SourceInput::System => Ok(AudioKey::System),
        SourceInput::File(asset) => project
            .asset(asset)
            .and_then(|found| found.sha256())
            .map(|sha256| AudioKey::File {
                sha256: sha256.to_owned(),
            })
            .ok_or_else(|| KeyProblem::AssetMissing(asset.clone())),
        SourceInput::BrowserTab => Err(KeyProblem::Unsupported(
            "Bridge does not render browser sources, so their tab audio is silent",
        )),
    }
}

/// Sends each source problem once per cause and document revision, and its recovery (D7, D14).
#[derive(Debug, Default)]
pub(crate) struct AudioReports {
    events: Option<mpsc::UnboundedSender<AudioSourceEvent>>,
    reported: HashMap<SourceId, (String, u64)>,
}

impl AudioReports {
    pub(crate) fn new(events: Option<mpsc::UnboundedSender<AudioSourceEvent>>) -> Self {
        Self {
            events,
            reported: HashMap::new(),
        }
    }

    pub(crate) fn failed(&mut self, error: SourceError, revision: u64) {
        let cause = (error.code.clone(), revision);
        if self.reported.get(&error.source_id) == Some(&cause) {
            return;
        }
        tracing::warn!(source = %error.source_id, code = %error.code, "{}", error.message);
        self.reported.insert(error.source_id.clone(), cause);
        self.send(AudioSourceEvent::Error(error));
    }

    pub(crate) fn recovered(&mut self, source_id: &SourceId) {
        if self.reported.remove(source_id).is_some() {
            tracing::info!(source = %source_id, "audio source plays again");
            self.send(AudioSourceEvent::Recovered(SourceRecovered {
                source_id: source_id.clone(),
            }));
        }
    }

    fn send(&self, event: AudioSourceEvent) {
        if let Some(events) = &self.events {
            let _ = events.send(event);
        }
    }
}

/// A session the mixer reads, and the slot its compensator sits in.
struct Hold {
    slot: usize,
    subscription: AudioSubscription,
    stats: Arc<InputStats>,
}

/// The diagnostic tone: a session in the last slot that no document names.
struct ToneHold {
    slot: usize,
    subscription: AudioSubscription,
    stats: Arc<InputStats>,
    logged: bool,
}

/// One source of the current plan.
struct SourceRef {
    source_id: SourceId,
    /// The asset of a file source: it has no key while the document has no digest, and the
    /// session of its key may fail too.
    asset_id: Option<String>,
    key: Option<AudioKey>,
    /// A video or a web page: the renderer reports its picture, and the mix reports a failed decoder too,
    /// for a renderer that sleeps.
    visual: bool,
}

pub(crate) struct Control {
    manager: Arc<AudioManager>,
    commands: rtrb::Producer<Command>,
    pending: VecDeque<Command>,
    garbage: rtrb::Consumer<Garbage>,
    counters: Arc<MixCounters>,
    pcm: PcmBus,
    /// The recorder's bus, trimmed like `pcm` while nobody reads it.
    record: Option<PcmBus>,
    holds: HashMap<AudioKey, Hold>,
    tone: Option<ToneHold>,
    free_slots: Vec<usize>,
    sources: Vec<SourceRef>,
    graph_channels: Vec<ChannelId>,
    /// What `mixer.set` changed over the document.
    live: LiveMix,
    /// The gains the mixer was told last, for the strips of the graph queued last.
    levels: Vec<(Strip, Levels)>,
    /// The heard channels, what the mixer queued of them, and which hearing is which channel.
    sound: ChannelSound,
    sound_queue: Option<rtrb::Consumer<SoundBlock>>,
    heard: Vec<(ChannelId, u32)>,
    hearings: u32,
    revision: u64,
    reports: AudioReports,
    stats: MixStats,
    logged_slots_full: bool,
    logged_resampler: HashSet<AudioKey>,
    issues_logged_for: Option<u64>,
    seen_panics: u64,
    /// Where system audio reports a fallback on plain loopback (stage 9, I).
    loopback: LoopbackState,
    /// Whether `loopback` named an endpoint at the last pass.
    on_fallback: bool,
    /// Whether pages have sound. The engine may arrive while Bridge runs.
    pages: PageSound,
    /// Whether they had at the last pass.
    pages_heard: bool,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Control")
            .field("holds", &self.holds.len())
            .finish_non_exhaustive()
    }
}

impl Control {
    pub(crate) fn new(
        manager: Arc<AudioManager>,
        commands: rtrb::Producer<Command>,
        garbage: rtrb::Consumer<Garbage>,
        counters: Arc<MixCounters>,
        pcm: PcmBus,
        reports: AudioReports,
        stats: MixStats,
    ) -> Self {
        Self {
            manager,
            commands,
            pending: VecDeque::new(),
            garbage,
            counters,
            pcm,
            record: None,
            holds: HashMap::new(),
            tone: None,
            free_slots: (0..MAX_INPUTS).rev().collect(),
            sources: Vec::new(),
            graph_channels: Vec::new(),
            live: LiveMix::default(),
            levels: Vec::new(),
            sound: stats.sound.clone(),
            sound_queue: None,
            heard: Vec::new(),
            hearings: 0,
            revision: 0,
            reports,
            stats,
            logged_slots_full: false,
            logged_resampler: HashSet::new(),
            issues_logged_for: None,
            seen_panics: 0,
            loopback: LoopbackState::default(),
            on_fallback: false,
            pages: PageSound::default(),
            pages_heard: false,
        }
    }

    /// Follows `loopback`: while system audio is captured by plain loopback, the monitor plays
    /// Bridge's own sound too, so channels with system audio leave the monitor (stage 9, I).
    pub(crate) fn with_loopback(mut self, loopback: LoopbackState) -> Self {
        self.loopback = loopback;
        self
    }

    /// Plays the sound of web pages once `pages` is turned on.
    pub(crate) fn with_pages(mut self, pages: PageSound) -> Self {
        self.pages = pages;
        self
    }

    /// Trims the recorder's bus too.
    pub(crate) fn with_record(mut self, record: Option<PcmBus>) -> Self {
        self.record = record;
        self
    }

    /// Takes the sound of single channels from the mixer.
    pub(crate) fn with_sound_queue(mut self, queue: rtrb::Consumer<SoundBlock>) -> Self {
        self.sound_queue = Some(queue);
        self
    }

    /// The channels of the graph queued last that are to be heard, with a number for each new one.
    fn choose_taps(&mut self) -> Taps {
        let mut taps: Taps = [None; crate::sound::MAX_HEARD_CHANNELS];
        let mut heard = Vec::new();
        let present = self.sound.wanted().into_iter().filter_map(|channel| {
            let at = self.graph_channels.iter().position(|id| *id == channel)?;
            Some((at, channel))
        });
        for (slot, (at, channel)) in taps.iter_mut().zip(present) {
            let id = self.heard.iter().find(|(known, _)| *known == channel).map_or_else(
                || {
                    self.hearings = self.hearings.wrapping_add(1);
                    self.hearings
                },
                |(_, id)| *id,
            );
            *slot = Some(Tap { channel: at, id });
            heard.push((channel, id));
        }
        if heard != self.heard {
            self.sound.keep(&heard);
            self.heard = heard;
        }
        taps
    }

    /// Follows [`ChannelSound::hear`] and moves what the mixer queued into the histories. The
    /// thread calls it every 10 ms.
    pub(crate) fn take_sound(&mut self) {
        let before = self.heard.clone();
        let taps = self.choose_taps();
        if before != self.heard {
            self.pending.push_back(Command::Taps(taps));
            self.flush_commands();
        }
        if let Some(queue) = self.sound_queue.as_mut() {
            self.sound.take(queue, &self.heard);
        }
    }

    /// Plays the diagnostic tone from `key` in the last slot, which no document source gets.
    pub(crate) fn with_test_tone(mut self, key: Option<AudioKey>) -> Self {
        if let Some(key) = key {
            self.free_slots.retain(|&slot| slot != MAX_INPUTS - 1);
            self.tone = Some(ToneHold {
                slot: MAX_INPUTS - 1,
                subscription: self.manager.acquire(key),
                stats: Arc::new(InputStats::default()),
                logged: false,
            });
        }
        self
    }

    /// One pass. The thread calls it every 50 ms and whenever the view changed; tests call it with
    /// virtual time.
    pub(crate) fn tick(&mut self, view: &ProgramView, view_changed: bool) {
        while let Ok(item) = self.garbage.pop() {
            drop(item);
        }
        let panics = self.counters.panics.load(Ordering::Relaxed);
        if panics > self.seen_panics {
            self.seen_panics = panics;
            tracing::error!("the mixer panicked and restarts from the mix plan");
        }
        let forced = self.counters.rebuild.swap(false, Ordering::Relaxed);
        if forced {
            // The mixer has no graph any more, so nothing is carried over.
            self.graph_channels.clear();
        }
        let fallback = self.loopback.endpoint().is_some();
        let fallback_changed = fallback != self.on_fallback;
        if fallback_changed {
            self.on_fallback = fallback;
            if fallback {
                tracing::info!(
                    "system audio comes from plain loopback, which contains the monitor; channels with system audio \
                     leave the monitor"
                );
            }
        }
        let pages_heard = self.pages.port().is_some();
        let pages_changed = std::mem::replace(&mut self.pages_heard, pages_heard) != pages_heard;
        if view_changed || forced || fallback_changed || pages_changed {
            self.rebuild(view);
        }
        self.attach_readers();
        self.take_sound();
        self.report_status();
        self.flush_commands();
        self.pcm.trim_idle();
        if let Some(record) = &self.record {
            record.trim_idle();
        }
        self.publish_stats();
    }

    /// Takes new live values. They play from the next rebuild or [`Self::send_levels`].
    pub(crate) fn take_live(&mut self, live: LiveMix) {
        self.live = live;
    }

    /// Tells the mixer the gains the live values changed. `view` is the one of the last
    /// [`Self::tick`]; a newer one rebuilds the graph there instead.
    pub(crate) fn send_levels(&mut self, view: &ProgramView) {
        let Some(plan) = self.plan(view) else {
            return;
        };
        let levels = plan_levels(&plan);
        if levels.len() != self.levels.len() {
            // Not the graph the mixer has: the rebuild is on its way.
            return;
        }
        for (&(strip, now), &(_, before)) in levels.iter().zip(&self.levels) {
            if now != before {
                self.pending.push_back(Command::Levels { strip, levels: now });
            }
        }
        self.levels = levels;
        self.flush_commands();
    }

    /// What the mixer should play now.
    fn plan(&self, view: &ProgramView) -> Option<MixPlan> {
        let mut plan = MixPlan::from_view(view)?;
        plan.apply_live(&self.live);
        if self.on_fallback {
            keep_system_out_of_the_monitor(&mut plan);
        }
        Some(plan)
    }

    /// Whether "too many audio sources" was logged, for tests.
    #[cfg(test)]
    pub(crate) fn slots_full_logged(&self) -> bool {
        self.logged_slots_full
    }

    fn rebuild(&mut self, view: &ProgramView) {
        let plan = self.plan(view);
        self.levels = plan.as_ref().map(plan_levels).unwrap_or_default();
        self.revision = view.project.as_ref().map_or(0, |loaded| loaded.revision);
        if let Some(plan) = &plan {
            self.log_plan(plan);
        }
        let wanted = self.collect_sources(view, plan.as_ref());
        self.acquire_missing(&wanted);
        let slot_of: HashMap<SourceId, usize> = self
            .sources
            .iter()
            .filter_map(|source| {
                let hold = self.holds.get(source.key.as_ref()?)?;
                Some((source.source_id.clone(), hold.slot))
            })
            .collect();
        let input_of: HashMap<SourceId, Arc<InputStats>> = self
            .sources
            .iter()
            .filter_map(|source| {
                let hold = self.holds.get(source.key.as_ref()?)?;
                Some((source.source_id.clone(), Arc::clone(&hold.stats)))
            })
            .collect();
        let film_of: HashMap<SourceId, FilmClock> = self
            .sources
            .iter()
            .filter_map(|source| {
                let hold = self.holds.get(source.key.as_ref()?)?;
                matches!(source.key, Some(AudioKey::Video(_)))
                    .then(|| (source.source_id.clone(), hold.subscription.live().film_clock().clone()))
            })
            .collect();
        let board = plan.as_ref().map(|plan| {
            let previous = self
                .stats
                .meters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut board = MeterBoard::for_plan(plan, previous.as_ref());
            board.connect_inputs(plan, &input_of, &film_of);
            board
        });
        let mut graph = plan.map(|plan| {
            let mut graph = build_graph(&plan, &slot_of, &self.graph_channels);
            if let Some(board) = &board {
                graph.connect_meters(board);
            }
            Box::new(graph)
        });
        *self
            .stats
            .meters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = board;
        self.graph_channels = graph.as_ref().map(|graph| graph.channel_ids()).unwrap_or_default();
        // Set before the graph is queued: a rebuild, as at every change of Program, leaves no gap.
        let taps = self.choose_taps();
        if let Some(graph) = graph.as_mut() {
            graph.set_taps(&taps);
        }
        self.publish_reductions(graph.as_deref());
        self.pending.push_back(Command::Graph(graph));
        // Only now release sessions the new graph no longer reads.
        let stale: Vec<AudioKey> = self.holds.keys().filter(|key| !wanted.contains(key)).cloned().collect();
        for key in stale {
            if let Some(hold) = self.holds.remove(&key) {
                self.pending.push_back(Command::Input {
                    slot: hold.slot,
                    input: None,
                });
                self.free_slots.push(hold.slot);
                // Dropping the subscription starts the linger countdown.
            }
        }
    }

    /// Lists the compressors of the new graph for readers. A compressor that was in the old graph
    /// starts at its last reading, so the number does not flash to 0.
    fn publish_reductions(&self, graph: Option<&MixGraph>) {
        let meters = graph.map(MixGraph::reductions).unwrap_or_default();
        let mut list = self
            .stats
            .reductions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for meter in &meters {
            if let Some(before) = list
                .iter()
                .find(|before| before.chain == meter.chain && before.effect_id == meter.effect_id)
            {
                meter.cell.store(before.cell.load());
            }
        }
        *list = meters;
    }

    fn log_plan(&mut self, plan: &MixPlan) {
        if self.issues_logged_for != Some(self.revision) {
            self.issues_logged_for = Some(self.revision);
            for issue in &plan.issues {
                tracing::warn!(?issue, "the mix plan leaves something out");
            }
        }
    }

    /// Fills `self.sources` from the plan and returns the keys the plan needs, once each.
    fn collect_sources(&mut self, view: &ProgramView, plan: Option<&MixPlan>) -> Vec<AudioKey> {
        self.sources.clear();
        let mut wanted: Vec<AudioKey> = Vec::new();
        let (Some(plan), Some(loaded)) = (plan, view.project.as_ref()) else {
            return wanted;
        };
        // Ordinary sources take their slots first: a microphone never loses its slot to a video or a page.
        let (visual, ordinary): (Vec<_>, Vec<_>) = plan
            .channels
            .iter()
            .flat_map(|channel| &channel.sources)
            .partition(|source| is_visual(&source.input));
        for source in ordinary.into_iter().chain(visual) {
            let port = self.pages.port();
            match audio_key(&source.input, &loaded.project, view.scene(), port) {
                Ok(key) => {
                    if !wanted.contains(&key) {
                        wanted.push(key.clone());
                    }
                    // A file source names its asset, so a failed session reports it too.
                    let asset_id = match &source.input {
                        SourceInput::File(asset) => Some(asset.to_string()),
                        _ => None,
                    };
                    self.sources.push(SourceRef {
                        source_id: source.source_id.clone(),
                        asset_id,
                        key: Some(key),
                        visual: is_visual(&source.input),
                    });
                }
                // Silent: nothing plays this source now, or the renderer reports its picture.
                Err(KeyProblem::NoPicture) => {}
                Err(problem) => {
                    let (code, message, asset_id) = match problem {
                        KeyProblem::NoPicture => continue,
                        KeyProblem::Unsupported(message) => (source_error_code::UNSUPPORTED, message.to_owned(), None),
                        KeyProblem::AssetMissing(asset) => (
                            source_error_code::ASSET_MISSING,
                            "the audio file of this source is not in the project".to_owned(),
                            Some(asset.to_string()),
                        ),
                    };
                    self.reports.failed(
                        SourceError {
                            source_id: source.source_id.clone(),
                            element_id: None,
                            asset_id: asset_id.clone(),
                            code: code.to_owned(),
                            message,
                        },
                        self.revision,
                    );
                    self.sources.push(SourceRef {
                        source_id: source.source_id.clone(),
                        asset_id,
                        key: None,
                        visual: false,
                    });
                }
            }
        }
        wanted
    }

    fn acquire_missing(&mut self, wanted: &[AudioKey]) {
        for key in wanted {
            if self.holds.contains_key(key) {
                continue;
            }
            let Some(slot) = self.free_slots.pop() else {
                if !self.logged_slots_full {
                    self.logged_slots_full = true;
                    tracing::warn!(slots = MAX_INPUTS, "too many audio sources; the rest play silence");
                }
                continue;
            };
            self.holds.insert(
                key.clone(),
                Hold {
                    slot,
                    subscription: self.manager.acquire(key.clone()),
                    stats: Arc::new(InputStats::default()),
                },
            );
        }
    }

    /// Gives the mixer the compensator of every session that opened since the last pass.
    fn attach_readers(&mut self) {
        if let Some(tone) = &self.tone
            && let Some(reader) = tone.subscription.live().take_reader()
        {
            match DriftCompensator::new(reader, Arc::clone(&tone.stats)) {
                Ok(compensator) => self.pending.push_back(Command::Input {
                    slot: tone.slot,
                    input: Some(Box::new(compensator)),
                }),
                Err(error) => tracing::warn!(%error, "cannot convert the sample rate of the test tone"),
            }
        }
        for (key, hold) in &self.holds {
            let Some(reader) = hold.subscription.live().take_reader() else {
                continue;
            };
            match DriftCompensator::new(reader, Arc::clone(&hold.stats)) {
                Ok(compensator) => self.pending.push_back(Command::Input {
                    slot: hold.slot,
                    input: Some(Box::new(compensator)),
                }),
                Err(error) => {
                    if self.logged_resampler.insert(key.clone()) {
                        tracing::warn!(?key, %error, "cannot convert the sample rate of an audio source; it plays silence");
                    }
                }
            }
        }
    }

    fn report_status(&mut self) {
        if let Some(tone) = self.tone.as_mut()
            && let LiveStatus::Failed(error) = &*tone.subscription.live().status.borrow()
            && !tone.logged
        {
            tone.logged = true;
            tracing::warn!("the test tone failed: {}", error.message);
        }
        for (key, hold) in &self.holds {
            let status = hold.subscription.live().status.borrow().clone();
            for source in self.sources.iter().filter(|source| source.key.as_ref() == Some(key)) {
                match &status {
                    // The picture of a film fails in its decoder, which says so on the sound's sink
                    // too. The mix reports that, so Studio hears of a missing file while the
                    // renderer sleeps. Other failures of a video's sound are not source errors.
                    LiveStatus::Failed(error) if source.visual && !is_picture_failure(error.code) => {}
                    LiveStatus::Failed(error) => self.reports.failed(
                        SourceError {
                            source_id: source.source_id.clone(),
                            element_id: None,
                            asset_id: source.asset_id.clone(),
                            code: error.code.to_owned(),
                            message: error.message.clone(),
                        },
                        self.revision,
                    ),
                    LiveStatus::Live => self.reports.recovered(&source.source_id),
                    LiveStatus::Starting => {}
                }
            }
        }
    }

    fn flush_commands(&mut self) {
        while let Some(command) = self.pending.pop_front() {
            if let Err(rtrb::PushError::Full(command)) = self.commands.push(command) {
                self.pending.push_front(command);
                return;
            }
        }
    }

    fn publish_stats(&self) {
        let sources = self
            .sources
            .iter()
            .filter_map(|source| {
                let hold = self.holds.get(source.key.as_ref()?)?;
                Some((source.source_id.clone(), Arc::clone(&hold.stats)))
            })
            .collect();
        *self
            .stats
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sources;
    }
}

/// Whether the sound belongs to a picture that the renderer draws.
const fn is_visual(input: &SourceInput) -> bool {
    matches!(input, SourceInput::Video(_) | SourceInput::Page(_))
}

/// The codes with which a video decoder fails: the file is not there, or it does not decode.
fn is_picture_failure(code: &str) -> bool {
    code == source_error_code::ASSET_MISSING || code == source_error_code::DECODE_FAILED
}

/// Plain loopback captures everything the output plays, the monitor included. Sending that back
/// to the monitor would be a loop at unity gain, so the channels with system audio get no monitor
/// send. Program is untouched.
fn keep_system_out_of_the_monitor(plan: &mut MixPlan) {
    for channel in &mut plan.channels {
        if channel
            .sources
            .iter()
            .any(|source| matches!(source.input, SourceInput::System))
        {
            channel.monitor_send = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::ProjectBlob;
    use bridge_project::parse;
    use serde_json::{Value, json};

    use super::*;

    /// A video that only another scene than Program shows, the previewed one for instance, has no
    /// key: the mix opens nothing for it.
    #[test]
    fn a_video_shown_only_in_another_scene_has_no_picture() {
        const VIDEO_SOURCE: &str = "00000000-0000-4000-8000-000000000011";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../bridge-project/tests/fixtures/studio/elements-all.json");
        let mut document: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
        let project = &mut document["project"];
        for asset in project["assets"].as_array_mut().expect("assets") {
            asset["location"] = json!({ "kind": "storageKey", "key": "file" });
            asset["metadata"]["sha256"] = json!("a".repeat(64));
        }
        let mut other = project["scenes"][0].clone();
        other["id"] = json!("scene-without-video");
        other["elements"] = json!([]);
        project["scenes"].as_array_mut().expect("scenes").push(other);
        let Value::Object(map) = document else {
            panic!("an object");
        };
        let project = parse(&ProjectBlob(map)).expect("parse").project;
        let input = SourceInput::Video(SourceId::from(VIDEO_SOURCE));
        let key = |scene: usize| audio_key(&input, &project, project.scenes.get(scene), None);
        assert!(matches!(key(0), Ok(AudioKey::Video(video)) if !video.preview));
        assert!(matches!(key(1), Err(KeyProblem::NoPicture)));
    }
}
