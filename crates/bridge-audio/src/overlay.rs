//! The overlay desk: clips in, voices out (stage 9, step J).
//!
//! Studio decides when a sound plays, and Bridge plays what it is told. The desk is the control
//! side of the mixer's [`VoiceBank`]. It loads and caches decoded clips, hands voices to the
//! mixer, and tells Studio when a voice ended, with `overlay.voice.ended`.
//!
//! It has two threads. `overlay-voices` looks at the mixer's finished voices, at the Program view
//! and at the clients every 20 ms. `audio-clips` decodes one clip at a time, the ones that
//! voices wait for before the ones it only expects. The commands themselves
//! ([`OverlayVoices`]) change a state under one mutex and return at once: they never wait for a
//! decode or a device, and the mixer never takes the mutex.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use bridge_contract::{OverlayVoiceEnded, VoiceEndReason, source_error_code};
use bridge_platform::LiveError;
use bridge_project::ProjectId;
use bridge_session::{OverlayVoices, ProgramView, VoiceRequest};
use tokio::sync::{mpsc, watch};

use crate::voices::{
    AudioClip, Finished, MAX_VOICES, Voice, VoiceBank, VoiceCommand, VoiceLink, VoiceSettings, voice_bank, voice_gain,
};

/// Decoded clips kept for the next start: 256 MiB.
const CACHE_BYTES: usize = 256 * 1024 * 1024;
/// How often the desk looks at the mixer's finished voices, the view and the clients.
const TICK: Duration = Duration::from_millis(20);
/// How long the clip thread sleeps when there is nothing to load.
const IDLE: Duration = Duration::from_millis(250);

/// Decodes an audio file of the asset cache to a clip.
pub trait ClipLoader: Send + Sync {
    /// Decodes the file with this digest. Blocks until it is done, which takes seconds for a
    /// long file. An error carries a `source_error_code`: `asset_missing` when the file is not in
    /// the cache, `decode_failed` when it cannot be decoded or is too long.
    fn load(&self, sha256: &str) -> Result<AudioClip, LiveError>;

    /// Ends a running [`ClipLoader::load`] early. Called when the desk is dropped.
    fn cancel(&self) {}
}

/// What the desk needs.
pub struct OverlayConfig {
    /// Decodes the files.
    pub loader: Arc<dyn ClipLoader>,
    /// What Program shows: the document, for the sounds to decode ahead of their start and for
    /// the project that voices belong to.
    pub view: watch::Receiver<ProgramView>,
    /// Where `overlay.voice.ended` goes.
    pub events: mpsc::UnboundedSender<OverlayVoiceEnded>,
    /// Whether any Studio is connected. Loops end when nobody is: after a reload nobody knows
    /// their ids any more.
    pub listening: Box<dyn Fn() -> bool + Send>,
}

impl std::fmt::Debug for OverlayConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("OverlayConfig").finish_non_exhaustive()
    }
}

/// A start that waits for its clip.
struct Waiting {
    request: VoiceRequest,
    sha256: String,
    /// Starts are served in this order.
    order: u64,
}

enum Entry {
    Waiting(Waiting),
    Playing {
        slot: usize,
        generation: u64,
        looping: bool,
    },
}

/// A slot of the bank that holds a voice.
struct SlotInfo {
    generation: u64,
    /// The voice Studio knows by this id. `None` after it was told the voice ended: the slot is
    /// freed when the mixer lets the voice go.
    owner: Option<String>,
}

struct Cached {
    clip: Arc<AudioClip>,
    used: u64,
    bytes: usize,
}

/// A clip to decode.
struct Job {
    sha256: String,
    /// Nobody waits for it yet.
    ahead: bool,
}

struct State {
    commands: rtrb::Producer<VoiceCommand>,
    finished: rtrb::Consumer<Finished>,
    events: mpsc::UnboundedSender<OverlayVoiceEnded>,
    voices: HashMap<String, Entry>,
    slots: Vec<Option<SlotInfo>>,
    generation: u64,
    arrivals: u64,
    clips: HashMap<String, Cached>,
    clock: u64,
    cache_bytes: usize,
    budget: usize,
    project: Option<ProjectId>,
    /// Digests of the sounds of the document, to decode before they are asked for.
    expected: Vec<String>,
    /// Digests that were tried ahead since the document last changed.
    tried: HashSet<String>,
    /// Decodes whose result [`State::loaded`] has dealt with. Tests wait for it, because a loader
    /// can only say that a decode began.
    #[cfg(test)]
    settled: usize,
}

impl State {
    fn new(link: VoiceLink, events: mpsc::UnboundedSender<OverlayVoiceEnded>, budget: usize) -> Self {
        Self {
            commands: link.commands,
            finished: link.finished,
            events,
            voices: HashMap::new(),
            slots: (0..MAX_VOICES).map(|_| None).collect(),
            generation: 0,
            arrivals: 0,
            clips: HashMap::new(),
            clock: 0,
            cache_bytes: 0,
            budget,
            project: None,
            expected: Vec::new(),
            tried: HashSet::new(),
            #[cfg(test)]
            settled: 0,
        }
    }

    fn emit(&self, instance_id: &str, reason: VoiceEndReason, code: Option<&str>) {
        // The receiver is gone at shutdown.
        let _ = self.events.send(OverlayVoiceEnded {
            instance_id: instance_id.to_owned(),
            reason,
            code: code.map(str::to_owned),
        });
    }

    /// `overlay.voice.start`. Returns whether the clip thread has work.
    fn start(&mut self, request: VoiceRequest) -> bool {
        self.retire(&request.instance_id.clone(), VoiceEndReason::Stopped);
        let Some(sha256) = request.sha256.clone() else {
            self.emit(
                &request.instance_id,
                VoiceEndReason::Failed,
                Some(source_error_code::ASSET_MISSING),
            );
            return false;
        };
        if let Some(clip) = self.cached(&sha256) {
            self.begin(&request, clip);
            return false;
        }
        self.arrivals += 1;
        let order = self.arrivals;
        self.voices.insert(
            request.instance_id.clone(),
            Entry::Waiting(Waiting { request, sha256, order }),
        );
        true
    }

    /// Ends a voice for Studio now, and fades it out in the mixer.
    fn retire(&mut self, instance_id: &str, reason: VoiceEndReason) {
        let Some(entry) = self.voices.remove(instance_id) else {
            return;
        };
        if let Entry::Playing { slot, generation, .. } = entry {
            if let Some(info) = self.slots[slot].as_mut().filter(|info| info.generation == generation) {
                info.owner = None;
            }
            if self.commands.push(VoiceCommand::Stop { slot, generation }).is_err() {
                tracing::warn!(instance_id, "the voice queue is full; the voice plays on");
            }
        }
        self.emit(instance_id, reason, None);
    }

    fn gain(&mut self, instance_id: &str, volume_db: f64, muted: bool) {
        match self.voices.get_mut(instance_id) {
            Some(Entry::Waiting(waiting)) => {
                waiting.request.volume_db = volume_db;
                waiting.request.muted = muted;
            }
            Some(Entry::Playing { slot, generation, .. }) => {
                let command = VoiceCommand::Gain {
                    slot: *slot,
                    generation: *generation,
                    gain: voice_gain(volume_db, muted),
                };
                if self.commands.push(command).is_err() {
                    tracing::warn!(instance_id, "the voice queue is full; a gain change was lost");
                }
            }
            None => {}
        }
    }

    fn cached(&mut self, sha256: &str) -> Option<Arc<AudioClip>> {
        self.clock += 1;
        let cached = self.clips.get_mut(sha256)?;
        cached.used = self.clock;
        Some(Arc::clone(&cached.clip))
    }

    /// Gives `clip` to the mixer in a free slot, or tells Studio why not.
    fn begin(&mut self, request: &VoiceRequest, clip: Arc<AudioClip>) {
        let id = &request.instance_id;
        let Some(slot) = self.slots.iter().position(Option::is_none) else {
            self.emit(id, VoiceEndReason::Failed, Some(source_error_code::UNSUPPORTED));
            return;
        };
        self.generation += 1;
        let generation = self.generation;
        let settings = VoiceSettings {
            volume_db: request.volume_db,
            muted: request.muted,
            looping: request.looping,
            playback_rate: request.playback_rate,
            start_sec: request.start_time_sec,
            end_sec: request.end_time_sec,
        };
        let voice = Box::new(Voice::new(clip, &settings, generation));
        if self.commands.push(VoiceCommand::Start { slot, voice }).is_err() {
            self.emit(id, VoiceEndReason::Failed, Some(source_error_code::UNSUPPORTED));
            return;
        }
        self.slots[slot] = Some(SlotInfo {
            generation,
            owner: Some(id.clone()),
        });
        self.voices.insert(
            id.clone(),
            Entry::Playing {
                slot,
                generation,
                looping: request.looping,
            },
        );
    }

    /// Takes the voices the mixer let go of, tells Studio about the ones that ended on their own
    /// and frees their slots.
    fn collect_finished(&mut self) {
        while let Ok(done) = self.finished.pop() {
            let Finished {
                slot,
                generation,
                aborted,
                voice,
            } = done;
            let owner = match self.slots.get_mut(slot) {
                Some(place) if place.as_ref().is_some_and(|info| info.generation == generation) => {
                    place.take().and_then(|info| info.owner)
                }
                _ => None,
            };
            if let Some(id) = owner {
                self.voices.remove(&id);
                let reason = if aborted {
                    VoiceEndReason::Stopped
                } else {
                    VoiceEndReason::Ended
                };
                self.emit(&id, reason, None);
            }
            // A start the mixer could not place has no slot of ours: nothing to free.
            drop(voice);
        }
    }

    /// A new view: a different document, or none, ends every voice, and the sounds of the document are
    /// decoded ahead of their start.
    fn on_view(&mut self, view: &ProgramView) {
        let project = view.project.as_ref().map(|loaded| loaded.project.id.clone());
        // A first document ends nothing: the commands need one to be accepted.
        if project != self.project && self.project.is_some() {
            let ids: Vec<String> = self.voices.keys().cloned().collect();
            for id in ids {
                self.retire(&id, VoiceEndReason::Stopped);
            }
        }
        self.project = project;
        self.expected.clear();
        self.tried.clear();
        if let Some(loaded) = &view.project {
            for sound in &loaded.project.audio_mixer.overlay.sounds {
                let digest = loaded
                    .project
                    .asset(&sound.asset_id)
                    .and_then(|asset| asset.sha256())
                    .map(str::to_owned);
                if let Some(digest) = digest
                    && !self.expected.contains(&digest)
                {
                    self.expected.push(digest);
                }
            }
        }
    }

    /// Nobody is connected: the loops end, as nobody knows their ids.
    fn end_loops(&mut self) {
        let loops: Vec<String> = self
            .voices
            .iter()
            .filter(|(_, entry)| match entry {
                Entry::Waiting(waiting) => waiting.request.looping,
                Entry::Playing { looping, .. } => *looping,
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in loops {
            self.retire(&id, VoiceEndReason::Stopped);
        }
    }

    /// The next clip to decode: one that a start waits for, the oldest first, or else one of the
    /// document, as long as the cache has room.
    fn next_job(&mut self) -> Option<Job> {
        let waiting = self
            .voices
            .values()
            .filter_map(|entry| match entry {
                Entry::Waiting(waiting) => Some(waiting),
                Entry::Playing { .. } => None,
            })
            .min_by_key(|waiting| waiting.order);
        if let Some(waiting) = waiting {
            return Some(Job {
                sha256: waiting.sha256.clone(),
                ahead: false,
            });
        }
        if self.cache_bytes >= self.budget {
            return None;
        }
        let next = self
            .expected
            .iter()
            .find(|digest| !self.clips.contains_key(*digest) && !self.tried.contains(*digest))?
            .clone();
        self.tried.insert(next.clone());
        Some(Job {
            sha256: next,
            ahead: true,
        })
    }

    /// A decode ended. Every start that waited for the file begins or fails.
    fn loaded(&mut self, job: &Job, result: Result<AudioClip, LiveError>) {
        #[cfg(test)]
        {
            self.settled += 1;
        }
        let mut waiting: Vec<(u64, String)> = self
            .voices
            .iter()
            .filter_map(|(id, entry)| match entry {
                Entry::Waiting(waiting) if waiting.sha256 == job.sha256 => Some((waiting.order, id.clone())),
                _ => None,
            })
            .collect();
        waiting.sort_unstable();
        let clip = match result {
            Ok(clip) => {
                let bytes = clip.samples.len() * std::mem::size_of::<f32>();
                let clip = Arc::new(clip);
                // Decoding ahead never pushes the cache over its size, and never evicts.
                if !job.ahead || !waiting.is_empty() || self.cache_bytes + bytes <= self.budget {
                    self.clock += 1;
                    self.cache_bytes += bytes;
                    self.clips.insert(
                        job.sha256.clone(),
                        Cached {
                            clip: Arc::clone(&clip),
                            used: self.clock,
                            bytes,
                        },
                    );
                    self.evict();
                }
                clip
            }
            Err(error) => {
                if !job.ahead || !waiting.is_empty() {
                    tracing::warn!(sha256 = %job.sha256, code = error.code, "{}", error.message);
                }
                for (_, id) in waiting {
                    self.voices.remove(&id);
                    self.emit(&id, VoiceEndReason::Failed, Some(error.code));
                }
                return;
            }
        };
        for (_, id) in waiting {
            if let Some(Entry::Waiting(entry)) = self.voices.remove(&id) {
                self.begin(&entry.request, Arc::clone(&clip));
            }
        }
    }

    /// Drops the least recently used clips until the cache fits. A clip a voice plays stays.
    fn evict(&mut self) {
        while self.cache_bytes > self.budget {
            let Some(oldest) = self
                .clips
                .iter()
                .filter(|(_, cached)| Arc::strong_count(&cached.clip) == 1)
                .min_by_key(|(_, cached)| cached.used)
                .map(|(digest, _)| digest.clone())
            else {
                return;
            };
            if let Some(cached) = self.clips.remove(&oldest) {
                self.cache_bytes -= cached.bytes;
            }
        }
    }
}

struct Shared {
    state: Mutex<State>,
    /// The clip thread has work.
    work: Condvar,
    /// The desk thread wakes up early, to stop.
    tick: Condvar,
    stop: AtomicBool,
    loader: Arc<dyn ClipLoader>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The desk. Dropping it stops both threads.
pub struct OverlayDesk {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for OverlayDesk {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("OverlayDesk").finish_non_exhaustive()
    }
}

#[cfg(test)]
impl OverlayDesk {
    /// Decodes whose result the cache has dealt with.
    fn settled(&self) -> usize {
        self.shared.lock().settled
    }

    /// The digests in the cache, sorted, and the bytes they take.
    fn cached(&self) -> (Vec<String>, usize) {
        let state = self.shared.lock();
        let mut digests: Vec<String> = state.clips.keys().cloned().collect();
        digests.sort();
        (digests, state.cache_bytes)
    }
}

impl OverlayDesk {
    /// Starts `overlay-voices` and `audio-clips`. The bank goes to the mixer
    /// ([`MixerConfig::voices`](crate::MixerConfig)).
    pub fn spawn(config: OverlayConfig) -> std::io::Result<(Arc<Self>, VoiceBank)> {
        Self::spawn_with_cache(config, CACHE_BYTES)
    }

    fn spawn_with_cache(config: OverlayConfig, budget: usize) -> std::io::Result<(Arc<Self>, VoiceBank)> {
        let OverlayConfig {
            loader,
            mut view,
            events,
            listening,
        } = config;
        let (bank, link) = voice_bank();
        let shared = Arc::new(Shared {
            state: Mutex::new(State::new(link, events, budget)),
            work: Condvar::new(),
            tick: Condvar::new(),
            stop: AtomicBool::new(false),
            loader,
        });
        // The first look at the view sees the document that is already there.
        view.mark_changed();
        let desk = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("overlay-voices".to_owned())
                .spawn(move || run_desk(&shared, &mut view, &*listening))?
        };
        let clips = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("audio-clips".to_owned())
                .spawn(move || run_clips(&shared))
        };
        let clips = match clips {
            Ok(clips) => clips,
            Err(error) => {
                shared.stop.store(true, Ordering::Relaxed);
                shared.tick.notify_all();
                let _ = desk.join();
                return Err(error);
            }
        };
        Ok((
            Arc::new(Self {
                shared,
                threads: vec![desk, clips],
            }),
            bank,
        ))
    }
}

impl Drop for OverlayDesk {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // A decode in progress ends, so the join does not wait for it.
        self.shared.loader.cancel();
        self.shared.tick.notify_all();
        self.shared.work.notify_all();
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                tracing::warn!("an overlay thread panicked");
            }
        }
    }
}

impl OverlayVoices for OverlayDesk {
    fn start(&self, voice: VoiceRequest) {
        if self.shared.lock().start(voice) {
            self.shared.work.notify_one();
        }
    }

    fn stop(&self, instance_id: &str) {
        self.shared.lock().retire(instance_id, VoiceEndReason::Stopped);
    }

    fn gain(&self, instance_id: &str, volume_db: f64, muted: bool) {
        self.shared.lock().gain(instance_id, volume_db, muted);
    }
}

/// The thread `overlay-voices`.
fn run_desk(shared: &Shared, view: &mut watch::Receiver<ProgramView>, listening: &dyn Fn() -> bool) {
    while !shared.stop.load(Ordering::Relaxed) {
        let changed = view
            .has_changed()
            .unwrap_or(false)
            .then(|| view.borrow_and_update().clone());
        let listening = listening();
        let mut state = shared.lock();
        state.collect_finished();
        if let Some(view) = changed {
            state.on_view(&view);
            shared.work.notify_one();
        }
        if !listening {
            state.end_loops();
        }
        let _ = shared
            .tick
            .wait_timeout(state, TICK)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// The thread `audio-clips`: one decode at a time.
fn run_clips(shared: &Shared) {
    loop {
        let job = {
            let mut state = shared.lock();
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(job) = state.next_job() {
                    break job;
                }
                state = shared
                    .work
                    .wait_timeout(state, IDLE)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        };
        let result = shared.loader.load(&job.sha256);
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        shared.lock().loaded(&job, result);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::testing::{fixture, view};

    const CODE_MISSING: &str = source_error_code::ASSET_MISSING;

    /// A loader that serves what a test put in it, as `load` finds it, and counts the loads.
    #[derive(Default)]
    struct FakeLoader {
        clips: Mutex<HashMap<String, Result<AudioClip, LiveError>>>,
        /// Digests whose decode does not end until the test lets it.
        held: Mutex<HashSet<String>>,
        loads: Mutex<Vec<String>>,
        cancelled: AtomicBool,
        started: AtomicUsize,
    }

    impl FakeLoader {
        fn serve(&self, digest: &str, frames: usize, value: f32) {
            let clip = AudioClip {
                channels: 1,
                samples: vec![value; frames].into(),
            };
            self.clips.lock().expect("clips").insert(digest.to_owned(), Ok(clip));
        }

        fn fail(&self, digest: &str, code: &'static str) {
            let error = LiveError {
                code,
                message: "a test failure".to_owned(),
            };
            self.clips.lock().expect("clips").insert(digest.to_owned(), Err(error));
        }

        fn hold(&self, digest: &str) {
            self.held.lock().expect("held").insert(digest.to_owned());
        }

        fn release(&self, digest: &str) {
            self.held.lock().expect("held").remove(digest);
        }

        fn loads_of(&self, digest: &str) -> usize {
            self.loads
                .lock()
                .expect("loads")
                .iter()
                .filter(|load| *load == digest)
                .count()
        }
    }

    impl ClipLoader for FakeLoader {
        fn load(&self, sha256: &str) -> Result<AudioClip, LiveError> {
            self.started.fetch_add(1, Ordering::SeqCst);
            while self.held.lock().expect("held").contains(sha256) && !self.cancelled.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(2));
            }
            self.loads.lock().expect("loads").push(sha256.to_owned());
            match self.clips.lock().expect("clips").get(sha256) {
                Some(Ok(clip)) => Ok(AudioClip {
                    channels: clip.channels,
                    samples: Arc::clone(&clip.samples),
                }),
                Some(Err(error)) => Err(error.clone()),
                None => Err(LiveError {
                    code: CODE_MISSING,
                    message: "not served".to_owned(),
                }),
            }
        }

        fn cancel(&self) {
            self.cancelled.store(true, Ordering::SeqCst);
        }
    }

    struct Bench {
        desk: Arc<OverlayDesk>,
        bank: VoiceBank,
        loader: Arc<FakeLoader>,
        events: mpsc::UnboundedReceiver<OverlayVoiceEnded>,
        view: watch::Sender<ProgramView>,
        listening: Arc<AtomicBool>,
    }

    fn bench() -> Bench {
        bench_with_cache(CACHE_BYTES)
    }

    fn bench_with_cache(budget: usize) -> Bench {
        let loader = Arc::new(FakeLoader::default());
        let (events_tx, events) = mpsc::unbounded_channel();
        let (view_tx, view_rx) = watch::channel(ProgramView::default());
        let listening = Arc::new(AtomicBool::new(true));
        let (desk, bank) = OverlayDesk::spawn_with_cache(
            OverlayConfig {
                loader: Arc::clone(&loader) as Arc<dyn ClipLoader>,
                view: view_rx,
                events: events_tx,
                listening: Box::new({
                    let listening = Arc::clone(&listening);
                    move || listening.load(Ordering::SeqCst)
                }),
            },
            budget,
        )
        .expect("desk");
        Bench {
            desk,
            bank,
            loader,
            events,
            view: view_tx,
            listening,
        }
    }

    fn request(id: &str, digest: &str) -> VoiceRequest {
        VoiceRequest {
            instance_id: id.to_owned(),
            sha256: Some(digest.to_owned()),
            volume_db: 0.0,
            muted: false,
            looping: false,
            playback_rate: 1.0,
            start_time_sec: 0.0,
            end_time_sec: None,
        }
    }

    fn looping(id: &str, digest: &str) -> VoiceRequest {
        VoiceRequest {
            looping: true,
            ..request(id, digest)
        }
    }

    fn ended(id: &str, reason: VoiceEndReason, code: Option<&str>) -> OverlayVoiceEnded {
        OverlayVoiceEnded {
            instance_id: id.to_owned(),
            reason,
            code: code.map(str::to_owned),
        }
    }

    impl Bench {
        /// Renders mixer blocks until `done` holds. The desk thread sees finished voices a tick
        /// later, so the loop waits in real time.
        fn pump_until(&mut self, what: &str, mut done: impl FnMut(&mut Self, &[f32]) -> bool) {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                let block = self.bank.render(0).to_vec();
                if done(self, &block) {
                    return;
                }
                assert!(Instant::now() < until, "timed out waiting for {what}");
                thread::sleep(Duration::from_millis(5));
            }
        }

        /// The sound of the next block.
        fn peak(&mut self) -> f32 {
            self.bank
                .render(0)
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
        }

        fn sounds(&mut self) -> bool {
            self.peak() > 0.0
        }

        /// Pumps blocks until `done` is true.
        fn wait_until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
            self.pump_until(what, |bench, _| done(bench));
        }

        fn wait_for_sound(&mut self) {
            self.pump_until("a voice to sound", |_, block| block.iter().any(|sample| *sample != 0.0));
        }

        fn event(&mut self) -> OverlayVoiceEnded {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                self.bank.render(0);
                if let Ok(event) = self.events.try_recv() {
                    return event;
                }
                assert!(Instant::now() < until, "no event");
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn no_event_for(&mut self, millis: u64) {
            let until = Instant::now() + Duration::from_millis(millis);
            while Instant::now() < until {
                self.bank.render(0);
                if let Ok(event) = self.events.try_recv() {
                    panic!("an event nobody expected: {event:?}");
                }
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn busy_slots(&self) -> usize {
            self.desk.shared.lock().slots.iter().flatten().count()
        }

        /// Starts voices of `digest` and waits until it sounds, then stops them.
        fn warm(&mut self, digest: &str) {
            let id = format!("warm-{digest}");
            let busy = self.busy_slots();
            self.desk.start(request(&id, digest));
            self.pump_until("the voice to begin", |bench, _| bench.busy_slots() > busy);
            self.desk.stop(&id);
            assert_eq!(self.event(), ended(&id, VoiceEndReason::Stopped, None));
            // Let the fade end, so the voice lets go of the clip.
            self.pump_until("the fade to end", |bench, _| bench.busy_slots() == busy);
        }
    }

    #[test]
    fn a_voice_plays_and_ends_on_its_own() {
        let mut bench = bench();
        bench.loader.serve("a", 4_800, 0.5);
        bench.desk.start(request("v1", "a"));
        bench.wait_for_sound();
        assert!((bench.peak() - 0.5).abs() < 1e-6, "mono at unity");
        assert_eq!(bench.event(), ended("v1", VoiceEndReason::Ended, None));
        assert!(!bench.sounds());
        bench.no_event_for(100);
    }

    #[test]
    fn a_clip_that_is_cached_starts_without_waiting_for_the_clip_thread() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.25);
        bench.warm("a");
        let loads = bench.loader.loads_of("a");
        bench.desk.start(request("v1", "a"));
        // The command is in the queue before `start` returned: the very next block has it.
        assert!(bench.sounds());
        assert_eq!(bench.loader.loads_of("a"), loads, "no second decode");
    }

    #[test]
    fn a_second_start_with_the_same_id_stops_the_first_and_plays() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.5);
        bench.desk.start(looping("v1", "a"));
        bench.wait_for_sound();
        bench.desk.start(request("v1", "a"));
        assert_eq!(bench.event(), ended("v1", VoiceEndReason::Stopped, None));
        // The old voice fades out and the new one plays at once: one voice at unity.
        let mut last = 0.0;
        for _ in 0..3 {
            last = bench.peak();
        }
        assert!((last - 0.5).abs() < 1e-6, "{last}");
        bench.no_event_for(100);
    }

    #[test]
    fn a_clip_that_ends_while_its_stop_waits_is_told_as_stopped_once() {
        let mut bench = bench();
        bench.loader.serve("a", 1_000, 0.5);
        bench.warm("a");
        bench.desk.start(request("v1", "a"));
        assert!(bench.sounds());
        bench.desk.stop("v1");
        // The clip has 520 frames left, less than the stop waits.
        bench.bank.render(1_472);
        assert_eq!(bench.event(), ended("v1", VoiceEndReason::Stopped, None));
        bench.pump_until("the slot to be free", |bench, _| bench.busy_slots() == 0);
        bench.no_event_for(100);
    }

    #[test]
    fn a_stop_while_the_clip_decodes_removes_the_waiting_start() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.5);
        bench.loader.hold("a");
        bench.desk.start(request("v1", "a"));
        thread::sleep(Duration::from_millis(50));
        bench.desk.stop("v1");
        assert_eq!(bench.event(), ended("v1", VoiceEndReason::Stopped, None));
        bench.loader.release("a");
        bench.no_event_for(200);
        assert!(!bench.sounds(), "the voice never started");
    }

    #[test]
    fn a_gain_change_while_the_clip_decodes_updates_the_waiting_start() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.5);
        bench.loader.hold("a");
        let mut muted = request("v1", "a");
        muted.muted = true;
        bench.desk.start(muted);
        thread::sleep(Duration::from_millis(50));
        bench.desk.gain("v1", -6.0, false);
        bench.loader.release("a");
        bench.wait_for_sound();
        let peak = bench.peak();
        assert!((peak - 0.5 * 10_f32.powf(-6.0 / 20.0)).abs() < 1e-5, "{peak}");
    }

    #[test]
    fn a_gain_change_reaches_a_playing_voice() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.5);
        bench.desk.start(request("v1", "a"));
        bench.wait_for_sound();
        bench.desk.gain("v1", -6.0, false);
        for _ in 0..3 {
            bench.peak();
        }
        assert!((bench.peak() - 0.5 * 10_f32.powf(-6.0 / 20.0)).abs() < 1e-5);
        bench.desk.gain("v1", 0.0, true);
        for _ in 0..3 {
            bench.peak();
        }
        assert!(!bench.sounds(), "muted");
    }

    #[test]
    fn a_slow_decode_does_not_delay_a_clip_that_is_cached() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.5);
        bench.loader.serve("b", 480_000, 0.25);
        bench.warm("b");
        bench.loader.hold("a");
        bench.desk.start(request("slow", "a"));
        thread::sleep(Duration::from_millis(50));
        bench.desk.start(request("quick", "b"));
        assert!(bench.sounds(), "b plays while a decodes");
        assert_eq!(bench.loader.loads_of("a"), 0, "a is still in its decode");
        bench.loader.release("a");
        bench.pump_until("both voices to sound", |_, block| {
            block.iter().any(|sample| *sample > 0.7)
        });
    }

    /// A document whose overlay sounds are the files `digests`, in this order.
    fn document_with_sounds(digests: &[String]) -> serde_json::Value {
        let mut doc = fixture();
        let assets = doc["project"]["assets"].as_array_mut().expect("assets");
        let mut sounds = Vec::new();
        for (index, digest) in digests.iter().enumerate() {
            let id = format!("asset-{index}");
            assets.push(json!({
                "id": id, "name": "x.mp3", "type": "audio",
                "location": { "kind": "storageKey", "key": "assets/x.mp3" },
                "availability": "available",
                "metadata": { "sha256": digest }
            }));
            sounds.push(json!({
                "id": format!("sound-{index}"), "name": "s", "assetId": id, "volumeDb": 0,
                "muted": false, "loop": false, "startTimeSec": 0, "playbackRate": 1
            }));
        }
        doc["project"]["audioMixer"]["overlay"]["sounds"] = json!(sounds);
        doc
    }

    #[test]
    fn a_start_that_waits_is_decoded_before_a_clip_the_document_expects() {
        let mut bench = bench();
        let digests = ["aa".repeat(32), "bb".repeat(32)];
        for digest in digests.iter().map(String::as_str).chain(["b"]) {
            bench.loader.serve(digest, 4_800, 0.5);
        }
        // The first clip of the document decodes, held, and the second waits behind it.
        bench.loader.hold(&digests[0]);
        bench.view.send_replace(view(&document_with_sounds(&digests), 1));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(bench.loader.started.load(Ordering::SeqCst), 1);
        bench.desk.start(request("v1", "b"));
        thread::sleep(Duration::from_millis(50));
        bench.loader.release(&digests[0]);
        bench.pump_until("every clip to load", |bench, _| {
            bench.loader.loads.lock().expect("loads").len() == 3
        });
        let loads = bench.loader.loads.lock().expect("loads").clone();
        assert_eq!(loads, vec![digests[0].clone(), "b".to_owned(), digests[1].clone()]);
    }

    #[test]
    fn the_cache_drops_the_clip_used_longest_ago_and_keeps_what_a_voice_plays() {
        // 480 frames of 4 bytes: three clips fit in a budget of 6 000 bytes, a fourth does not.
        let mut bench = bench_with_cache(6_000);
        for digest in ["a", "b", "c", "d"] {
            bench.loader.serve(digest, 480, 0.5);
        }
        // `a` plays as a loop, so a voice holds it.
        bench.desk.start(looping("held", "a"));
        bench.wait_for_sound();
        bench.warm("b");
        bench.warm("c");
        assert_eq!(bench.loader.loads_of("b"), 1);
        // `b` is the oldest that no voice holds. `d` pushes it out; `a` stays though it is older.
        bench.warm("d");
        bench.warm("b");
        assert_eq!(bench.loader.loads_of("b"), 2, "b was dropped and decoded again");
        bench.warm("d");
        assert_eq!(bench.loader.loads_of("d"), 1, "d was kept");
        bench.desk.start(request("again", "a"));
        assert_eq!(bench.loader.loads_of("a"), 1, "a stayed: a voice played it");
    }

    #[test]
    fn clips_of_the_document_are_decoded_ahead_without_evicting() {
        let mut bench = bench_with_cache(4_000);
        let digests = ["aa".repeat(32), "bb".repeat(32), "cc".repeat(32)];
        for digest in &digests {
            // 480 frames of 4 bytes is 1 920 bytes: two clips fit, the third would not.
            bench.loader.serve(digest, 480, 0.5);
        }
        let doc = document_with_sounds(&digests);
        bench.view.send_replace(view(&doc, 1));
        // All three were tried, and the cache has dealt with each result. A loader only says that a
        // decode began, so the cache is asked.
        bench.wait_until("three decodes to settle", |bench| bench.desk.settled() == 3);
        assert_eq!(bench.loader.loads_of(&digests[2]), 1, "it was tried");
        // The third did not fit and was not kept, and nothing was evicted for it.
        assert_eq!(
            bench.desk.cached(),
            (vec![digests[0].clone(), digests[1].clone()], 3_840)
        );
        // Starting the first two decodes nothing again.
        bench.desk.start(request("v0", &digests[0]));
        bench.desk.start(request("v1", &digests[1]));
        bench.wait_for_sound();
        assert_eq!(bench.loader.loads_of(&digests[0]), 1);
        assert_eq!(bench.loader.loads_of(&digests[1]), 1);
        // Starting the third decodes it again, because it was not kept. This start is not
        // decoding ahead, so it keeps its clip. The cache goes over its budget, because the clips of
        // the two voices that play are not evicted.
        bench.desk.start(request("v2", &digests[2]));
        bench.pump_until("the third sounds", |bench, _| bench.loader.loads_of(&digests[2]) == 2);
        bench.wait_until("the third to settle", |bench| bench.desk.settled() == 4);
        let (kept, _) = bench.desk.cached();
        assert!(kept.contains(&digests[2]), "the started clip stays while it plays");
        // The two voices of the first clips still play them, so nothing can be evicted for the third.
        assert_eq!(kept.len(), 3, "a clip that a voice plays is never evicted");
    }

    #[test]
    fn a_new_project_ends_every_voice_and_a_new_revision_ends_none() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.1);
        let doc = fixture();
        bench.view.send_replace(view(&doc, 1));
        thread::sleep(Duration::from_millis(60));
        bench.desk.start(looping("v1", "a"));
        bench.wait_for_sound();
        bench.view.send_replace(view(&doc, 2));
        bench.no_event_for(150);
        assert!(bench.sounds(), "a new revision of the same project keeps the voice");
        let mut other = fixture();
        other["project"]["id"] = json!("another-project");
        bench.desk.start(looping("v2", "a"));
        bench.view.send_replace(view(&other, 1));
        let mut events = vec![bench.event(), bench.event()];
        events.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        assert_eq!(
            events,
            vec![
                ended("v1", VoiceEndReason::Stopped, None),
                ended("v2", VoiceEndReason::Stopped, None)
            ]
        );
        bench.pump_until("silence", |_, block| block.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn unloading_the_document_ends_every_voice() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.1);
        bench.view.send_replace(view(&fixture(), 1));
        thread::sleep(Duration::from_millis(60));
        bench.desk.start(request("v1", "a"));
        bench.wait_for_sound();
        bench.view.send_replace(ProgramView::default());
        assert_eq!(bench.event(), ended("v1", VoiceEndReason::Stopped, None));
    }

    #[test]
    fn a_loop_ends_when_nobody_listens_and_a_one_shot_does_not() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.1);
        bench.desk.start(looping("loop", "a"));
        bench.desk.start(request("once", "a"));
        bench.wait_for_sound();
        bench.listening.store(false, Ordering::SeqCst);
        assert_eq!(bench.event(), ended("loop", VoiceEndReason::Stopped, None));
        bench.no_event_for(150);
        assert!(bench.sounds(), "the one-shot plays on");
        bench.listening.store(true, Ordering::SeqCst);
        bench.desk.start(looping("again", "a"));
        bench.no_event_for(150);
    }

    #[test]
    fn a_loop_that_waits_for_its_clip_ends_without_listeners_too() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.1);
        bench.loader.hold("a");
        bench.listening.store(false, Ordering::SeqCst);
        bench.desk.start(looping("loop", "a"));
        assert_eq!(bench.event(), ended("loop", VoiceEndReason::Stopped, None));
        bench.loader.release("a");
        bench.no_event_for(150);
        assert!(!bench.sounds());
    }

    #[test]
    fn every_failure_has_its_code() {
        let mut bench = bench();
        // No digest in the document.
        let mut none = request("none", "x");
        none.sha256 = None;
        bench.desk.start(none);
        assert_eq!(
            bench.event(),
            ended("none", VoiceEndReason::Failed, Some("asset_missing"))
        );
        // The file is not in the cache, or cannot be decoded.
        bench.loader.fail("gone", source_error_code::ASSET_MISSING);
        bench.desk.start(request("gone", "gone"));
        assert_eq!(
            bench.event(),
            ended("gone", VoiceEndReason::Failed, Some("asset_missing"))
        );
        bench.loader.fail("broken", source_error_code::DECODE_FAILED);
        bench.desk.start(request("broken", "broken"));
        assert_eq!(
            bench.event(),
            ended("broken", VoiceEndReason::Failed, Some("decode_failed"))
        );
        // 64 voices play, the 65th does not fit.
        bench.loader.serve("a", 480_000, 0.001);
        for index in 0..MAX_VOICES {
            bench.desk.start(looping(&format!("voice-{index}"), "a"));
        }
        bench.wait_for_sound();
        bench.desk.start(looping("one-too-many", "a"));
        assert_eq!(
            bench.event(),
            ended("one-too-many", VoiceEndReason::Failed, Some("unsupported"))
        );
    }

    #[test]
    fn a_failed_load_is_not_cached_and_the_next_start_tries_again() {
        let mut bench = bench();
        bench.loader.fail("a", source_error_code::DECODE_FAILED);
        bench.desk.start(request("v1", "a"));
        assert_eq!(
            bench.event(),
            ended("v1", VoiceEndReason::Failed, Some("decode_failed"))
        );
        bench.loader.serve("a", 4_800, 0.5);
        bench.desk.start(request("v2", "a"));
        bench.wait_for_sound();
        assert_eq!(bench.loader.loads_of("a"), 2);
    }

    #[test]
    fn two_starts_of_one_clip_share_one_decode() {
        let mut bench = bench();
        bench.loader.serve("a", 4_800, 0.25);
        bench.loader.hold("a");
        bench.desk.start(request("v1", "a"));
        bench.desk.start(request("v2", "a"));
        thread::sleep(Duration::from_millis(50));
        bench.loader.release("a");
        bench.pump_until("both to sound", |_, block| block.iter().any(|sample| *sample > 0.4));
        assert_eq!(bench.loader.loads_of("a"), 1);
    }

    #[test]
    fn a_panic_of_the_mixer_ends_the_voices_as_stopped() {
        let mut bench = bench();
        bench.loader.serve("a", 480_000, 0.1);
        bench.desk.start(looping("v1", "a"));
        bench.wait_for_sound();
        bench.bank.abort_all();
        assert_eq!(bench.event(), ended("v1", VoiceEndReason::Stopped, None));
        // The slot is free again.
        bench.desk.start(request("v2", "a"));
        bench.wait_for_sound();
    }

    #[test]
    fn dropping_the_desk_ends_a_decode_in_progress_quickly() {
        let bench = bench();
        bench.loader.serve("a", 480_000, 0.1);
        bench.loader.hold("a");
        bench.desk.start(request("v1", "a"));
        while bench.loader.started.load(Ordering::SeqCst) == 0 {
            thread::sleep(Duration::from_millis(2));
        }
        let loader = Arc::clone(&bench.loader);
        let started = Instant::now();
        drop(bench);
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        assert!(loader.cancelled.load(Ordering::SeqCst));
    }
}
