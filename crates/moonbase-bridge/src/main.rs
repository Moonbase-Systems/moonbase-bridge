//! Moonbase Bridge: local execution engine for Moonbase Studio.
//!
//! The process has no operator window. Studio shows its state.

// Release builds on Windows start without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod arenas;
mod benchmark;
mod browser_engine;
mod cli;
mod desktop;
mod director_frames;
mod director_sound;
mod films;
mod hotkeys;
mod levels;
mod logging;
mod monitor_events;
mod previews;
mod recording_folder;
mod shutdown;
mod source_events;
mod stats;
mod usage;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use bridge_audio::{
    AudioSourceEvent, Mixer, MixerConfig, MonitorConfig, OverlayConfig, OverlayDesk, PcmBus, VoiceBank,
};
use bridge_contract::{
    CONTRACT_VERSION, Capabilities, Device, EncoderInfo, FEATURE_ASSET_UPLOAD, FEATURE_AUDIO_MIX,
    FEATURE_AUDIO_MONITOR, FEATURE_BENCHMARK, FEATURE_BROWSER_AUDIO, FEATURE_BROWSER_SOURCE, FEATURE_CAMERA_CAPTURE,
    FEATURE_DIRECTOR, FEATURE_DIRECTOR_MODULES, FEATURE_DIRECTOR_PLUGINS, FEATURE_GLOBAL_HOTKEYS,
    FEATURE_MEDIA_CONTROL, FEATURE_MIXER_CONTROL, FEATURE_OVERLAY_SOUNDS, FEATURE_PROGRAM_PREVIEW, FEATURE_RECORDING,
    FEATURE_RECORDING_OPEN_FOLDER, FEATURE_SCENE_PREVIEW, FEATURE_SCENE_TRANSITIONS, FEATURE_SCREEN_CAPTURE,
    FEATURE_SCREEN_PICK, FEATURE_SIMULATED_STUDIO, FEATURE_SOURCE_PREVIEW, FEATURE_SOURCE_STILL, FEATURE_SYSTEM_AUDIO,
    FEATURE_VISUAL_AUDIO, FEATURE_WINDOW_CAPTURE, MonitorStatePayload, OverlayVoiceEnded, RecordingState, RendererInfo,
    SceneId, ServerFrame, SessionState, SourceId,
};
use bridge_encoder::{
    AudioClips, AudioFileSessions, FfmpegConfig, FfmpegOutput, FfmpegRecorder, Input, RecorderConfig, ShutdownTrigger,
    SimulatedCameras, Telemetry, VideoSessions, shutdown_pair,
};
use bridge_platform::{
    AudioManager, CaptureSupport, DeviceWatcher, GpuShareSlot, PageSound, SimulatedDevices, SimulatedMicrophones,
    SimulatedStudio, SourceManager, SyncTestAudio, SyncTestSessions, TestToneSessions, TickHint, VisualSoundSessions,
    VisualSounds, capture_support, test_tone_key,
};
use bridge_render::{
    AssetDir, BrowserEngineSlot, Compositor, FrameBus, PreviewSubscription, ProgramHooks, ProgramRenderer,
    RendererSetup, Size, SoftwareAdapter, SourceEvent,
};
use bridge_server::{
    Application as _, AssetStore, Config, ConnectionId, DirectorCameraSource, DirectorSoundSource, LateFeatures,
    PreviewMeter, PreviewPixels, PreviewSource, PreviewWatch, ProgramPreview, Publisher, SceneChoice, Server,
};
use bridge_session::{Clock, LiveMix, Output, ProgramView, SessionApp, SimulatedOutput};
use bridge_tray::api::Exit;
use clap::Parser;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{mpsc, watch};

use bridge_modules::Installer;

use crate::benchmark::{Benchmark, FfmpegSpeeds, Speeds};
use crate::cli::{CapturePathChoice, Cli};
use crate::films::FilmDesk;
use crate::hotkeys::{HotkeysService, Registrar};
use crate::monitor_events::LastMonitor;
use crate::previews::Hub;
use crate::recording_folder::RecordingFolder;
use crate::source_events::OpenErrors;

/// How long the simulated output takes to go live.
const SIMULATED_CONNECT: Duration = Duration::from_millis(500);

/// Feature flag Studio reads to label a simulated stream.
const FEATURE_SIMULATED_OUTPUT: &str = "simulated_output";

/// Limit for `ffmpeg -version` and each test encode of the probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `ffmpeg` gets to finish when Bridge exits.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(6);

/// How long the recorder gets to finish its file when Bridge exits: its own grace period (15 s)
/// and a second for the checks around it.
const RECORDER_SHUTDOWN_WAIT: Duration = Duration::from_secs(16);
/// How long the exit waits for the director plugin, which has 3 s to leave.
const DIRECTOR_SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

fn rfc3339_now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// The output chosen on the command line.
enum OutputChoice {
    Simulated,
    Ffmpeg {
        config: FfmpegConfig,
        telemetry: watch::Sender<Telemetry>,
        shutdown: bridge_encoder::ShutdownSignal,
        /// `None` when Bridge cannot record (see [`recording_announced`]).
        recorder: Option<Box<RecorderSetup>>,
        /// `None` when Bridge cannot measure (see [`benchmark::announced`]).
        benchmark: Option<Box<BenchmarkSetup>>,
    },
}

/// What the benchmark needs, ready before the session exists.
struct BenchmarkSetup {
    speeds: Arc<dyn Speeds>,
    encoders: Vec<EncoderInfo>,
    /// Filled when the benchmark is built, so `main` can stop it at exit.
    slot: Arc<OnceLock<Benchmark>>,
}

/// What the recorder needs, ready before the session exists.
struct RecorderSetup {
    config: RecorderConfig,
    telemetry: watch::Sender<Telemetry>,
    shutdown: bridge_encoder::ShutdownSignal,
    /// `recording.openFolder` is advertised, so Bridge answers it.
    open_folder: bool,
}

/// What the global hotkeys need, ready before the session exists. The keys are registered when
/// [`App::new`] reads the stored list.
struct HotkeysSetup {
    registrar: Arc<dyn Registrar>,
    /// Indexes of the pressed keys, from the hotkey thread.
    presses: std::sync::mpsc::Receiver<usize>,
    file: PathBuf,
    /// Filled when the service is built, so `run` can give the keys back at exit.
    slot: Arc<OnceLock<HotkeysService>>,
}

/// The hotkey thread, when this system can register keys and `--no-hotkeys` is not set. Adds
/// `global_hotkeys` to the features then. A thread that does not start leaves Bridge without them.
fn open_hotkeys(cli: &Cli, features: &mut Vec<String>) -> Result<Option<HotkeysSetup>> {
    if cli.no_hotkeys || !bridge_platform::can_register_hotkeys() {
        return Ok(None);
    }
    let file = cli
        .hotkeys_file
        .clone()
        .map_or_else(logging::default_hotkeys_file, Ok)?;
    let (sender, presses) = std::sync::mpsc::channel();
    let started = bridge_platform::Hotkeys::start(Box::new(move |index| {
        let _ = sender.send(index);
    }));
    let registrar = match started {
        Ok(hotkeys) => Arc::new(hotkeys),
        Err(error) => {
            tracing::warn!(%error, "cannot start the hotkey thread; there are no global hotkeys");
            return Ok(None);
        }
    };
    features.push(FEATURE_GLOBAL_HOTKEYS.to_owned());
    Ok(Some(HotkeysSetup {
        registrar,
        presses,
        file,
        slot: Arc::default(),
    }))
}

/// Registers the stored keys and starts the thread that acts on a press. A press does what
/// `program.setScene` with `keepAuto` does.
fn start_hotkeys(
    setup: HotkeysSetup,
    publisher: &Publisher,
    session: &Session,
    director: Option<&bridge_director::Handle>,
    program: &watch::Receiver<ProgramView>,
) -> HotkeysService {
    let HotkeysSetup {
        registrar,
        presses,
        file,
        slot,
    } = setup;
    let publisher = publisher.clone();
    let service = HotkeysService::start(
        file,
        registrar,
        Arc::new(move |payload| publisher.publish(&ServerFrame::HotkeysState { payload })),
    );
    let _ = slot.set(service.clone());
    let (session, director) = (session.clone(), director.cloned());
    let listening = hotkeys::listen(presses, &service, program.clone(), move |scene| {
        operator_scene(&session, director.as_ref(), scene, true)
    });
    if let Err(error) = listening {
        tracing::error!(%error, "cannot start the hotkey press thread; a pressed hotkey does nothing");
    }
    service
}

/// The scene the operator picked. With a director, the pick goes through it: an accepted one turns
/// it to manual or, with `keep_auto`, keeps or pauses `auto`, under the director's lock.
fn operator_scene(
    session: &Session,
    director: Option<&bridge_director::Handle>,
    scene: &SceneId,
    keep_auto: bool,
) -> Result<(), bridge_contract::ErrorPayload> {
    let apply = || session.set_program_scene(scene.clone());
    match director {
        Some(director) => director.operator_scene(scene, keep_auto, apply),
        None => apply(),
    }
}

/// `capabilities.effects`: what Program Output draws, nothing without a renderer.
fn drawn_effects(has_renderer: bool) -> Vec<String> {
    let drawn: &[&str] = if has_renderer {
        bridge_render::DRAWN_EFFECTS
    } else {
        &[]
    };
    drawn.iter().map(|&kind| kind.to_owned()).collect()
}

/// Whether Bridge advertises `recording`: Program is drawn (a renderer), `ffmpeg` is there with at
/// least one working H.264 encoder, and the output is a real one. The simulated output pretends
/// to publish and writes nothing, so it cannot record either.
const fn recording_announced(simulate: bool, has_renderer: bool, has_ffmpeg: bool, encoders: usize) -> bool {
    !simulate && has_renderer && has_ffmpeg && encoders > 0
}

/// Plugs the recorder into the session.
fn set_recorder(app: &SessionApp<FfmpegOutput>, setup: RecorderSetup) {
    let RecorderSetup {
        config,
        telemetry,
        shutdown,
        open_folder: _,
    } = setup;
    app.set_recorder(|reporter| Arc::new(FfmpegRecorder::new(config, reporter, telemetry, Some(shutdown))));
}

/// What decides whether Bridge can record, and what it records from.
struct RecorderInputs<'a> {
    simulate: bool,
    /// Program frames. `None` without a renderer.
    frames: Option<FrameBus>,
    ffmpeg: Option<&'a Path>,
    encoders: &'a [EncoderInfo],
    /// The recorder's copy of the mix.
    record: &'a PcmBus,
    dir: &'a Path,
    /// This system can open a folder in a file manager ([`bridge_platform::can_open_folders`]).
    can_open_folder: bool,
}

/// The recorder, when Bridge can record, and the trigger that finishes its file at exit. Adds
/// `recording` to the features then, and only then.
fn recorder_setup(inputs: RecorderInputs<'_>, features: &mut Vec<String>) -> Option<(RecorderSetup, ShutdownTrigger)> {
    let RecorderInputs {
        simulate,
        frames,
        ffmpeg,
        encoders,
        record,
        dir,
        can_open_folder,
    } = inputs;
    if !recording_announced(simulate, frames.is_some(), ffmpeg.is_some(), encoders.len()) {
        return None;
    }
    let config = RecorderConfig::new(
        ffmpeg?.to_owned(),
        encoders.to_vec(),
        frames?,
        record.clone(),
        dir.to_owned(),
        Arc::new(local_file_stamp),
    );
    let (trigger, shutdown) = shutdown_pair();
    features.push(FEATURE_RECORDING.to_owned());
    if can_open_folder {
        features.push(FEATURE_RECORDING_OPEN_FOLDER.to_owned());
    }
    Some((
        RecorderSetup {
            config,
            telemetry: watch::channel(Telemetry::default()).0,
            shutdown,
            open_folder: can_open_folder,
        },
        trigger,
    ))
}

/// `YYYYMMDD-HHMMSS` of `time`, for the name of a recording.
fn file_stamp(time: OffsetDateTime) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second()
    )
}

/// The file stamp in the user's time zone. Where the zone cannot be read, in UTC.
fn local_file_stamp() -> String {
    file_stamp(OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc()))
}

/// The GPU side of Program Output, ready before the session exists.
struct Render {
    compositor: Compositor,
    bus: FrameBus,
    /// Captures for the editor's source previews. `None` when the manager did not start.
    sources: Option<Arc<SourceManager>>,
    /// Opens the compositor again after its GPU device was lost (D12).
    setup: RendererSetup,
    /// Bridge controls films: `media.control` is wired to `sources`, and `media_control` is advertised.
    films: bool,
    /// Where `preview.setScene` puts its scene, for the renderer alone. `None` with
    /// `--no-scene-preview`: then `scene_preview` is not advertised.
    scene_preview: Option<watch::Sender<Option<SceneId>>>,
}

/// The channel of the scene preview, unless the command line turns it off.
fn scene_preview_channel(cli: &Cli) -> Option<watch::Sender<Option<SceneId>>> {
    (!cli.no_scene_preview).then(|| watch::Sender::new(None))
}

/// Who sent a source report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reporter {
    Renderer,
    Mix,
}

/// Keeps a failed film from being reported twice, once by the renderer and once by the mix, which
/// both watch its decoder. An error that the other reporter already sent for the same source and
/// code, and has not recovered, is dropped, and so is the second recovery. Each reporter still
/// says its own errors again for a new document revision.
#[derive(Debug, Default)]
struct OneReport {
    open: HashMap<SourceId, (String, Reporter)>,
}

impl OneReport {
    /// Whether to send an error from `by`.
    fn error(&mut self, source: &SourceId, code: &str, by: Reporter) -> bool {
        match self.open.get(source) {
            Some((open_code, first)) if open_code == code && *first != by => false,
            _ => {
                self.open.insert(source.clone(), (code.to_owned(), by));
                true
            }
        }
    }

    /// Whether to send a recovery.
    fn recovered(&mut self, source: &SourceId) -> bool {
        self.open.remove(source).is_some()
    }
}

/// Sends the source reports of the renderer and of the audio mixer to every Studio connection, and
/// keeps the open ones for the snapshot of the next.
fn forward_source_events(
    publisher: Publisher,
    open_errors: OpenErrors,
) -> (
    mpsc::UnboundedSender<SourceEvent>,
    mpsc::UnboundedSender<AudioSourceEvent>,
) {
    let (events, mut receiver) = mpsc::unbounded_channel();
    let (audio_events, mut audio_receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut once = OneReport::default();
        loop {
            let (frame, by) = tokio::select! {
                Some(event) = receiver.recv() => (match event {
                    SourceEvent::Error(payload) => ServerFrame::SourceError { payload },
                    SourceEvent::Recovered(payload) => ServerFrame::SourceRecovered { payload },
                }, Reporter::Renderer),
                Some(event) = audio_receiver.recv() => (match event {
                    AudioSourceEvent::Error(payload) => ServerFrame::SourceError { payload },
                    AudioSourceEvent::Recovered(payload) => ServerFrame::SourceRecovered { payload },
                }, Reporter::Mix),
                else => break,
            };
            let send = match &frame {
                ServerFrame::SourceError { payload } => once.error(&payload.source_id, &payload.code, by),
                ServerFrame::SourceRecovered { payload } => once.recovered(&payload.source_id),
                _ => true,
            };
            if !send {
                continue;
            }
            open_errors.publish(&publisher, &frame);
        }
    });
    (events, audio_events)
}

/// What the program mix needs from `main`.
struct AudioSetup {
    pcm: PcmBus,
    /// The recorder's own copy of the mix.
    record: PcmBus,
    /// The capture sessions. `None` when they did not start, and then the program stays silent.
    sessions: Option<Arc<AudioManager>>,
    /// `--audio-test-tone`.
    test_tone: bool,
    /// Bridge advertises `audio_mix` and sends `audio.levels`.
    announce: bool,
    /// Bridge plays the headphone monitor and advertises `audio_monitor`.
    monitor: bool,
    /// What system audio reports: the endpoint it captures when process loopback is not available.
    loopback: bridge_platform::LoopbackState,
    /// Whether web pages have sound.
    pages: PageSound,
    /// Decodes the clips of the overlay sounds. Set only when Bridge advertises `overlay_sounds`.
    clips: Option<Arc<AudioClips>>,
}

/// What audio files need: `ffmpeg` to decode them and the asset store that holds them.
#[derive(Debug, Default)]
struct AudioFiles {
    ffmpeg: Option<PathBuf>,
    /// `None` when the asset directory did not open.
    assets: Option<PathBuf>,
    /// Where the sound of films and web pages goes: the mix registers its sinks here, and the video
    /// decoders of the renderer and the browser engine write to them.
    sounds: VisualSounds,
    /// `--simulate-studio`: its microphones are played from files.
    simulation: Option<Arc<SimulatedStudio>>,
}

impl AudioFiles {
    /// Audio files and overlay sounds need the same two things.
    fn new(ffmpeg: Option<PathBuf>, store: Option<&AssetStore>) -> Self {
        Self {
            ffmpeg,
            assets: store.map(|store| store.dir().to_owned()),
            sounds: VisualSounds::default(),
            simulation: None,
        }
    }
}

/// Whether Bridge advertises `media_control`: a renderer that draws films from a source manager,
/// the asset store they are read from, and an `ffmpeg` that decodes them. The mix is not needed.
const fn film_control_announced(manager: bool, assets: bool, decoder: bool) -> bool {
    manager && assets && decoder
}

/// Whether Bridge advertises `overlay_sounds`: the mix is announced, the asset store is open, and
/// an `ffmpeg` was found. The same three things make audio files play.
const fn overlay_announced(announce: bool, assets: bool, decoder: bool) -> bool {
    announce && assets && decoder
}

/// Whether Bridge advertises `director`: it reads the meters of `audio.levels`, so it needs the mix.
const fn director_announced(audio_announced: bool) -> bool {
    audio_announced
}

impl AudioSetup {
    /// Starts the sessions now, because `audio_mix` is decided before the server binds.
    ///
    /// The program is the mix unless `--test-pattern` publishes a sine instead, and with a renderer
    /// or a simulated output, because without one `with_audio` is not wired. Then Bridge
    /// advertises `audio_mix` and sends `audio.levels`, only where the platform opens audio
    /// devices. It
    /// also advertises `system_audio`, and `audio_monitor` with the monitor, unless `--no-monitor`,
    /// and `overlay_sounds` when the asset store is open and `ffmpeg` is there. No output has to
    /// exist yet: one can be plugged in later.
    ///
    /// A simulated studio brings its own microphones, so the mix runs also where the system has no
    /// audio. The monitor and system audio need the system's and stay off there.
    fn new(cli: &Cli, has_renderer: bool, features: &mut Vec<String>, files: AudioFiles) -> Self {
        let test_tone = cli.audio_test_tone;
        let loopback = bridge_platform::LoopbackState::default();
        let mut factory = bridge_platform::system_audio_sessions_with(loopback.clone());
        if let Some(assets) = &files.assets {
            // A file source plays the file of the asset store, decoded by `ffmpeg`.
            factory = Box::new(AudioFileSessions::new(files.ffmpeg.clone(), assets.clone(), factory));
        }
        // The sound of a video layer has no device: its decoder writes into the sink that the mix
        // registers here. Nothing asks for it until the mix has a video source (V4).
        factory = Box::new(VisualSoundSessions::new(files.sounds.clone(), factory));
        if cli.av_sync_test {
            factory = Box::new(SyncTestAudio::new(factory));
            tracing::warn!("the camera and microphone moonbase:sync-test flash and beep together (--av-sync-test)");
        }
        if let Some(simulation) = &files.simulation {
            factory = Box::new(SimulatedMicrophones::new(Arc::clone(simulation), factory));
        }
        if test_tone {
            factory = Box::new(TestToneSessions::new(factory));
            tracing::warn!("the program mix carries a 1 kHz test tone at -12 dBFS (--audio-test-tone)");
        }
        let sessions = AudioManager::spawn(factory)
            .inspect_err(
                |error| tracing::error!(%error, "cannot start the audio sessions; the program mix stays silent"),
            )
            .ok()
            .map(Arc::new);
        let carries_mix = !cli.test_pattern && (cli.simulate_output || has_renderer);
        let system_audio = capture_support().audio;
        let announce = (system_audio || files.simulation.is_some()) && carries_mix && sessions.is_some();
        let monitor = announce && system_audio && !cli.no_monitor;
        if announce {
            features.push(FEATURE_AUDIO_MIX.to_owned());
            features.push(FEATURE_MIXER_CONTROL.to_owned());
        }
        if monitor {
            features.push(FEATURE_AUDIO_MONITOR.to_owned());
        }
        if director_announced(announce) {
            features.push(FEATURE_DIRECTOR.to_owned());
            features.push(FEATURE_DIRECTOR_PLUGINS.to_owned());
        }
        // Not tied to the monitor or to an output: without process loopback the capture falls back
        // on the loopback of the default output, and with no output it reports `source.error`.
        if announce && system_audio {
            features.push(FEATURE_SYSTEM_AUDIO.to_owned());
        }
        // The mix, the asset store and `ffmpeg` as for `overlay_sounds`, and a renderer, because the
        // sound is the sound of the picture it draws.
        if overlay_announced(announce && has_renderer, files.assets.is_some(), files.ffmpeg.is_some()) {
            features.push(FEATURE_VISUAL_AUDIO.to_owned());
        }
        let clips = overlay_announced(announce, files.assets.is_some(), files.ffmpeg.is_some())
            .then(|| files.ffmpeg.zip(files.assets))
            .flatten()
            .map(|(ffmpeg, assets)| Arc::new(AudioClips::new(ffmpeg, assets)));
        if clips.is_some() {
            features.push(FEATURE_OVERLAY_SOUNDS.to_owned());
        }
        Self {
            pcm: PcmBus::new(),
            record: PcmBus::new(),
            sessions,
            test_tone,
            announce,
            monitor,
            loopback,
            pages: PageSound::default(),
            clips,
        }
    }
}

/// The session with its output, and the renderer that draws its Program scene.
struct App {
    session: Session,
    publisher: Publisher,
    /// Source errors that are still open, repeated after every snapshot.
    open_errors: OpenErrors,
    /// The newest `monitor.state`, repeated after every snapshot.
    last_monitor: LastMonitor,
    program: watch::Receiver<ProgramView>,
    /// The benchmark of the wizard. `None` when Bridge does not advertise it.
    benchmark: Option<Benchmark>,
    /// What decides whether the benchmark may start. `None` without an `ffmpeg` output.
    encoder_use: Option<EncoderUse>,
    /// `recording.openFolder`. `None` when Bridge does not advertise it.
    recording_folder: Option<RecordingFolder>,
    /// `director.plugins.openFolder`. `None` without a director or where folders cannot be opened.
    directors_folder: Option<RecordingFolder>,
    /// Dropping it stops the render thread.
    _renderer: Option<ProgramRenderer>,
    /// Dropping it stops the mixer threads.
    _mixer: Option<Mixer>,
    /// The downloadable packages. `None` when Bridge does not advertise `director_modules`.
    modules: Option<bridge_modules::ModulesHandle>,
    /// The automatic scene choice. `None` when Bridge does not advertise `director`.
    director: Option<bridge_director::Handle>,
    /// The global hotkeys. `None` when Bridge does not advertise `global_hotkeys`.
    hotkeys: Option<HotkeysService>,
    /// The scene of the scene preview, chosen among the connections. `None` when Bridge does not
    /// advertise `scene_preview`.
    scene_preview: Option<SceneChoice>,
    /// Dropping it stops the device polling thread.
    _devices: Option<DeviceWatcher>,
}

/// The benchmark, and the slot `main` stops it through at exit.
fn build_benchmark(setup: BenchmarkSetup, publisher: &Publisher, clock: &Clock) -> Benchmark {
    let BenchmarkSetup { speeds, encoders, slot } = setup;
    let benchmark = Benchmark::new(Arc::new(publisher.clone()), speeds, encoders, Arc::clone(clock));
    let _ = slot.set(benchmark.clone());
    benchmark
}

/// The session and the recording, as far as they hold an encoder.
struct EncoderUse {
    session: watch::Receiver<SessionState>,
    recording: watch::Receiver<RecordingState>,
}

impl EncoderUse {
    fn of(app: &SessionApp<FfmpegOutput>) -> Self {
        Self {
            session: app.session_state(),
            recording: app.recording_state(),
        }
    }
}

/// What the sampler and `recording.openFolder` need from the recorder's setup: the channels of its
/// numbers, and the folder when opening it is advertised.
#[expect(clippy::type_complexity, reason = "a pair of two small options, used once")]
fn recorder_wiring(
    setup: Option<&RecorderSetup>,
) -> (
    Option<(watch::Receiver<Telemetry>, watch::Receiver<Option<u64>>)>,
    Option<PathBuf>,
) {
    let feed = setup.map(|setup| (setup.telemetry.subscribe(), setup.config.free.subscribe()));
    let folder = setup
        .filter(|setup| setup.open_folder)
        .map(|setup| setup.config.dir.clone());
    (feed, folder)
}

/// The recorder's numbers for the sampler. `None` when Bridge cannot record.
fn recording_feed(
    feed: Option<(watch::Receiver<Telemetry>, watch::Receiver<Option<u64>>)>,
    held: Option<&EncoderUse>,
) -> Option<stats::RecordingFeed> {
    let ((telemetry, free), held) = feed.zip(held)?;
    Some(stats::RecordingFeed {
        state: held.recording.clone(),
        telemetry,
        free,
    })
}

/// The voices need the mixer: without it the port stays unset and Studio hears `not_supported`.
/// The session keeps the desk alive.
fn set_overlay(session: &Session, mixing: bool, desk: Option<Arc<OverlayDesk>>) {
    let Some(desk) = desk.filter(|_| mixing) else {
        return;
    };
    match session {
        Session::Simulated(app) => app.set_overlay(desk),
        Session::Ffmpeg(app) => app.set_overlay(desk),
    }
}

/// The session. A cheap handle: the tray keeps a clone to stop a stream or a recording.
#[derive(Clone)]
enum Session {
    Simulated(Arc<SessionApp<SimulatedOutput>>),
    Ffmpeg(Arc<SessionApp<FfmpegOutput>>),
}

impl Session {
    /// Switch Program as `program.setScene` does, without Bridge's own handling of the command.
    fn set_program_scene(&self, scene: SceneId) -> Result<(), bridge_contract::ErrorPayload> {
        match self {
            Self::Simulated(app) => app.set_program_scene(scene),
            Self::Ffmpeg(app) => app.set_program_scene(scene),
        }
    }

    fn state(&self) -> watch::Receiver<SessionState> {
        match self {
            Self::Simulated(app) => app.session_state(),
            Self::Ffmpeg(app) => app.session_state(),
        }
    }

    fn live_mix(&self) -> watch::Receiver<LiveMix> {
        match self {
            Self::Simulated(app) => app.live_mix(),
            Self::Ffmpeg(app) => app.live_mix(),
        }
    }

    fn recording(&self) -> watch::Receiver<RecordingState> {
        match self {
            Self::Simulated(app) => app.recording_state(),
            Self::Ffmpeg(app) => app.recording_state(),
        }
    }

    /// The command, as the session runs it.
    async fn handle(&self, command: bridge_contract::ClientFrame) -> Result<(), bridge_contract::ErrorPayload> {
        match self {
            Self::Simulated(app) => app.handle(command).await,
            Self::Ffmpeg(app) => app.handle(command).await,
        }
    }
}

/// Filled when the application is built, so the tray can reach the session.
pub(crate) type SessionSlot = Arc<std::sync::Mutex<Option<Session>>>;

impl App {
    #[expect(
        clippy::too_many_lines,
        reason = "the start of every part of Bridge, in the order it needs"
    )]
    #[expect(clippy::too_many_arguments, reason = "the parts `run` made, handed over once")]
    fn new(
        publisher: Publisher,
        modules: ModulesSetup,
        choice: OutputChoice,
        render: Option<Render>,
        devices: Option<DeviceWatcher>,
        previews: Option<&Arc<Hub>>,
        meter: Option<Arc<PreviewMeter>>,
        audio: AudioSetup,
        hotkeys: Option<HotkeysSetup>,
        plugins: DirectorSetup,
    ) -> Self {
        let clock: Clock = Arc::new(rfc3339_now);
        let on_air = Arc::clone(&modules.on_air);
        let modules = start_modules(modules, &publisher);
        let device_list = devices.as_ref().map(DeviceWatcher::devices);
        let monitor_devices = device_list.clone();
        let (session, program, telemetry, benchmark, encoder_use, recorder_feed, folder) = match choice {
            OutputChoice::Simulated => {
                let app = SessionApp::new(publisher.clone(), Arc::clone(&clock), |reporter| {
                    SimulatedOutput::new(reporter, SIMULATED_CONNECT)
                });
                let app = Arc::new(wire(app, device_list));
                let program = app.program();
                let (_, telemetry) = watch::channel(Telemetry::default());
                (Session::Simulated(app), program, telemetry, None, None, None, None)
            }
            OutputChoice::Ffmpeg {
                config,
                telemetry,
                shutdown,
                recorder,
                benchmark,
            } => {
                let receiver = telemetry.subscribe();
                // Before `set_recorder` consumes the setup.
                let (recorder_feed, folder) = recorder_wiring(recorder.as_deref());
                let app = SessionApp::new(publisher.clone(), Arc::clone(&clock), |reporter| {
                    FfmpegOutput::new(config, reporter, telemetry, Some(shutdown))
                });
                if let Some(setup) = recorder {
                    set_recorder(&app, *setup);
                }
                let encoder_use = EncoderUse::of(&app);
                let benchmark = benchmark.map(|setup| build_benchmark(*setup, &publisher, &clock));
                let app = Arc::new(wire(app, device_list));
                let program = app.program();
                (
                    Session::Ffmpeg(app),
                    program,
                    receiver,
                    benchmark,
                    Some(encoder_use),
                    recorder_feed,
                    folder,
                )
            }
        };
        if let Some(hub) = previews {
            hub.set_program(program.clone());
        }
        let open_errors = OpenErrors::default();
        let (events, audio_events) = forward_source_events(publisher.clone(), open_errors.clone());
        let last_monitor = LastMonitor::default();
        let monitor = audio
            .monitor
            .then(|| monitor_config(&publisher, &last_monitor, monitor_devices));
        let announce = audio.announce;
        // Read before `audio` moves into the mixer.
        let director_on = director_announced(announce);
        let (desk, voices) = audio
            .clips
            .clone()
            .and_then(|clips| spawn_overlay(&publisher, program.clone(), clips))
            .unzip();
        let counter = publisher.clone();
        let attended = usage::spawn(usage::Inputs {
            session: session.state(),
            recording: session.recording(),
            clients: Arc::new(move || counter.subscribers()),
            bus: render.as_ref().map(|render| render.bus.clone()),
            on_air,
        });
        let mixer = start_mixer(
            program.clone(),
            session.live_mix(),
            audio,
            audio_events,
            monitor,
            voices,
            attended.clone(),
        );
        let pictures = Arc::clone(&plugins.pictures);
        let heard = Arc::clone(&plugins.heard);
        let plugins = director_on.then_some(plugins);
        let director = start_levels(announce, plugins, mixer.as_ref(), &session, &program, &publisher);
        let sources = render.as_ref().and_then(|r| r.sources.clone());
        director_frames::start(&pictures, director.as_ref(), sources, &program, &attended);
        let sound = mixer.as_ref().map(|mixer| mixer.stats().sound());
        director_sound::start(&heard, director.as_ref(), sound);
        set_overlay(&session, mixer.is_some(), desk);
        set_films(&session, render.as_ref());
        let hotkeys = hotkeys.map(|setup| start_hotkeys(setup, &publisher, &session, director.as_ref(), &program));
        let renderer_view = program.clone();
        let scene_preview = render.as_ref().and_then(|render| render.scene_preview.clone());
        let preview_scene = scene_preview.as_ref().map(watch::Sender::subscribe);
        let renderer = render.and_then(|render| {
            let hooks = ProgramHooks {
                events: Some(events),
                rebuild: Some(Box::new(render.setup)),
                preview_scene,
                ..ProgramHooks::default()
            };
            ProgramRenderer::spawn_with(render.compositor, renderer_view, render.bus, hooks)
                .inspect_err(|error| tracing::error!(%error, "cannot start the Program Output thread"))
                .ok()
        });
        stats::spawn(stats::Inputs {
            publisher: publisher.clone(),
            session: session.state(),
            telemetry,
            render: renderer.as_ref().map(|renderer| renderer.stats().clone()),
            mix: mixer.as_ref().map(|mixer| mixer.stats().clone()),
            previews: meter,
            clock,
            recording: recording_feed(recorder_feed, encoder_use.as_ref()),
        });
        Self {
            session,
            publisher,
            open_errors,
            last_monitor,
            program,
            benchmark,
            encoder_use,
            recording_folder: folder.map(|dir| RecordingFolder::new(dir, Arc::new(bridge_platform::open_folder))),
            directors_folder: director
                .as_ref()
                .filter(|_| bridge_platform::can_open_folders())
                .map(|director| {
                    RecordingFolder::directors(
                        director.plugins_dir().to_owned(),
                        Arc::new(bridge_platform::open_folder),
                    )
                }),
            _renderer: renderer,
            _mixer: mixer,
            modules,
            director,
            hotkeys,
            scene_preview: scene_preview.map(SceneChoice::new),
            _devices: devices,
        }
    }
}

impl App {
    /// The command, as the session runs it.
    async fn pass_on(&self, command: bridge_contract::ClientFrame) -> Result<(), bridge_contract::ErrorPayload> {
        self.session.handle(command).await
    }

    /// Why a benchmark may not start now, if a stream or a recording holds the encoder.
    fn encoder_busy(&self) -> Option<&'static str> {
        let held = self.encoder_use.as_ref()?;
        let (session, recording) = (*held.session.borrow(), *held.recording.borrow());
        benchmark::busy(session, recording)
    }
}

impl bridge_server::Application for App {
    async fn snapshot(&self) -> bridge_server::Snapshot {
        let snapshot = match &self.session {
            Session::Simulated(app) => app.snapshot().await,
            Session::Ffmpeg(app) => app.snapshot().await,
        };
        // The new socket is already subscribed, so these reach it after the snapshot. Studio
        // clears its errors at the handshake and Bridge reports each problem once.
        let view = self.program.borrow().clone();
        self.open_errors.repeat(&self.publisher, &view);
        self.last_monitor.repeat(&self.publisher);
        if let Some(director) = &self.director {
            director.repeat();
        }
        if let Some(modules) = &self.modules {
            modules.repeat();
        }
        if let Some(hotkeys) = &self.hotkeys {
            hotkeys.repeat();
        }
        if let Some(benchmark) = &self.benchmark {
            benchmark.repeat();
        }
        snapshot
    }

    async fn handle_from(
        &self,
        connection: ConnectionId,
        command: bridge_contract::ClientFrame,
    ) -> Result<(), bridge_contract::ErrorPayload> {
        // The renderer's own. Only it may hear of the scene: the mixer follows Program alone.
        // Without a preview the session answers `not_supported`.
        if let bridge_contract::ClientFrame::PreviewSetScene { payload, .. } = &command
            && let Some(preview) = &self.scene_preview
        {
            preview.set(connection, payload.scene_id.clone());
            return Ok(());
        }
        self.handle(command).await
    }

    fn disconnected(&self, connection: ConnectionId) {
        if let Some(preview) = &self.scene_preview {
            preview.set(connection, None);
        }
    }

    async fn handle(&self, command: bridge_contract::ClientFrame) -> Result<(), bridge_contract::ErrorPayload> {
        // The packages are Bridge's own and do not depend on the director. Without them the command
        // goes on to the session, which answers `not_supported`.
        if let bridge_contract::ClientFrame::DirectorModulesInstall { payload, .. } = &command
            && let Some(modules) = &self.modules
        {
            return modules.install(&payload.id);
        }
        if let bridge_contract::ClientFrame::DirectorModulesChoose { payload, .. } = &command
            && let Some(modules) = &self.modules
        {
            return modules.choose(&payload.id, payload.version.as_deref());
        }
        // Bridge's own keys. Without them the session answers `not_supported`.
        if let bridge_contract::ClientFrame::HotkeysSet { payload, .. } = &command
            && let Some(hotkeys) = &self.hotkeys
        {
            return hotkeys.set(payload);
        }
        // The director first: `director.setMode` and `director.pause` are Bridge's own, and an accepted `program.setScene`
        // from Studio turns the director to manual (or, with `keepAuto`, keeps or pauses `auto`)
        // under the director's lock. Without the director both go on to the session as before
        // (`director.setMode` and `director.pause` are `not_supported`).
        if let bridge_contract::ClientFrame::DirectorSetMode { payload, .. } = &command
            && let Some(director) = &self.director
        {
            return director.set_mode(payload.mode);
        }
        if let bridge_contract::ClientFrame::DirectorPause { .. } = &command
            && let Some(director) = &self.director
        {
            return director.pause();
        }
        if let bridge_contract::ClientFrame::ProgramSetScene { payload, .. } = &command
            && let Some(director) = &self.director
        {
            return operator_scene(&self.session, Some(director), &payload.scene_id, payload.keep_auto);
        }
        if let Some(director) = &self.director {
            match &command {
                bridge_contract::ClientFrame::DirectorCancelNext { payload, .. } => {
                    director.cancel_next(&payload.id);
                    return Ok(());
                }
                bridge_contract::ClientFrame::DirectorPluginsRescan { .. } => {
                    director.rescan();
                    return Ok(());
                }
                bridge_contract::ClientFrame::DirectorPluginsRestart { .. } => return director.restart(),
                _ => {}
            }
        }
        if let bridge_contract::ClientFrame::DirectorPluginsOpenFolder { .. } = command
            && let Some(folder) = &self.directors_folder
        {
            return folder.open().await;
        }
        // Bridge's own folder, nothing from the command. Without the feature the session answers
        // `not_supported`.
        if let bridge_contract::ClientFrame::RecordingOpenFolder { .. } = command
            && let Some(folder) = &self.recording_folder
        {
            return folder.open().await;
        }
        // Without a benchmark the command goes straight to the session, which answers
        // `benchmark.*` with `not_supported`.
        let Some(benchmark) = &self.benchmark else {
            return self.pass_on(command).await;
        };
        benchmark
            .handle(command, || self.encoder_busy(), |command| self.pass_on(command))
            .await
    }
}

/// What the director host needs beyond the session.
struct DirectorSetup {
    plugins_dir: PathBuf,
    data_dir: PathBuf,
    /// `http://127.0.0.1:{port}`, set once the server listens.
    media_url: Arc<OnceLock<String>>,
    pictures: Arc<director_frames::Pictures>,
    heard: Arc<director_sound::Heard>,
}

impl DirectorSetup {
    fn new(cli: &Cli) -> Result<Self> {
        let plugins_dir = match &cli.directors_dir {
            Some(dir) => std::path::absolute(dir).context("cannot use --directors-dir")?,
            None => logging::default_directors_dir()?,
        };
        let modules_dir = match &cli.modules_dir {
            Some(dir) => std::path::absolute(dir).context("cannot use --modules-dir")?,
            None => logging::default_modules_dir()?,
        };
        Ok(Self {
            plugins_dir,
            data_dir: logging::director_data_dir(&modules_dir),
            media_url: Arc::default(),
            pictures: Arc::default(),
            heard: Arc::default(),
        })
    }
}

/// The `audio.levels` task, which also feeds the director. The director runs whenever it is
/// advertised, also if the mixer did not start: its plugin then gets no readings.
fn start_levels(
    announce: bool,
    plugins: Option<DirectorSetup>,
    mixer: Option<&Mixer>,
    session: &Session,
    program: &watch::Receiver<ProgramView>,
    publisher: &Publisher,
) -> Option<bridge_director::Handle> {
    let director = plugins.and_then(|plugins| start_director(plugins, session, program, publisher));
    if announce && let Some(mixer) = mixer {
        levels::spawn(publisher.clone(), mixer.stats().clone(), director.clone());
    }
    director
}

/// Starts the director host. A failure leaves Bridge without automatic choice.
fn start_director(
    setup: DirectorSetup,
    session: &Session,
    program: &watch::Receiver<ProgramView>,
    publisher: &Publisher,
) -> Option<bridge_director::Handle> {
    let switch_session = session.clone();
    let states = publisher.clone();
    let plugins = publisher.clone();
    let ports = bridge_director::Ports {
        program: program.clone(),
        session: session.state(),
        switch: Box::new(move |scene| {
            tracing::info!(scene = %scene, "the director switches Program");
            switch_session.set_program_scene(scene.clone())
        }),
        publish: Arc::new(move |payload, delivery| {
            let frame = ServerFrame::DirectorState {
                payload: payload.clone(),
            };
            match delivery {
                bridge_director::Delivery::Reliable => states.publish(&frame),
                bridge_director::Delivery::Lossy => states.publish_lossy(&frame),
            }
        }),
        publish_plugins: Arc::new(move |payload| {
            plugins.publish(&ServerFrame::DirectorPluginsState {
                payload: payload.clone(),
            });
        }),
    };
    let config = bridge_director::HostConfig {
        plugins_dir: setup.plugins_dir,
        data_dir: setup.data_dir,
        bridge_version: env!("CARGO_PKG_VERSION").to_owned(),
        media_url: setup.media_url,
        can_open_folder: bridge_platform::can_open_folders(),
        timeouts: bridge_director::Timeouts::default(),
    };
    bridge_director::spawn(ports, config)
        .inspect_err(|error| tracing::error!(%error, "cannot start the director; the automatic choice is off"))
        .ok()
}

/// The program mix (stage 9). It runs with or without audio sources; the frame writer of each
/// `ffmpeg` run subscribes to `pcm`. With `test_tone` the mix carries a 1 kHz tone from a fake
/// session, whatever the document says.
fn start_mixer(
    view: watch::Receiver<ProgramView>,
    live: watch::Receiver<LiveMix>,
    audio: AudioSetup,
    events: mpsc::UnboundedSender<AudioSourceEvent>,
    monitor: Option<MonitorConfig>,
    voices: Option<VoiceBank>,
    attended: watch::Receiver<bool>,
) -> Option<Mixer> {
    Mixer::spawn(MixerConfig {
        view,
        live,
        sessions: audio.sessions?,
        pcm: audio.pcm,
        record: Some(audio.record),
        events: Some(events),
        test_tone: audio.test_tone.then(test_tone_key),
        monitor,
        loopback: audio.loopback.clone(),
        voices,
        pages: audio.pages.clone(),
        attended: Some(attended),
    })
    .inspect_err(|error| tracing::error!(%error, "cannot start the mixer; the program mix stays silent"))
    .ok()
}

/// Wires `media.control` to the source manager the renderer draws films from, when Bridge
/// advertises it.
fn set_films(session: &Session, render: Option<&Render>) {
    let Some(sources) = render
        .filter(|render| render.films)
        .and_then(|render| render.sources.clone())
    else {
        return;
    };
    let desk = Arc::new(FilmDesk::new(sources));
    match session {
        Session::Simulated(app) => app.set_films(desk),
        Session::Ffmpeg(app) => app.set_films(desk),
    }
}

/// The overlay desk: the voices Studio starts, and `overlay.voice.ended` going back to every
/// Studio connection. Its loops end while no Studio is connected.
fn spawn_overlay(
    publisher: &Publisher,
    view: watch::Receiver<ProgramView>,
    clips: Arc<AudioClips>,
) -> Option<(Arc<OverlayDesk>, VoiceBank)> {
    let (events, mut receiver) = mpsc::unbounded_channel::<OverlayVoiceEnded>();
    let counter = publisher.clone();
    let spawned = OverlayDesk::spawn(OverlayConfig {
        loader: clips,
        view,
        events,
        listening: Box::new(move || counter.subscribers() > 0),
    })
    .inspect_err(|error| tracing::error!(%error, "cannot start the overlay sounds; Studio plays them itself"))
    .ok()?;
    tokio::spawn({
        let publisher = publisher.clone();
        async move {
            while let Some(payload) = receiver.recv().await {
                publisher.publish(&ServerFrame::OverlayVoiceEnded { payload });
            }
        }
    });
    Some(spawned)
}

/// The headphone monitor: it plays on the output the document chooses, while a Studio is
/// connected, and every change of its state goes to Studio as `monitor.state`.
fn monitor_config(
    publisher: &Publisher,
    last: &LastMonitor,
    devices: Option<watch::Receiver<Vec<Device>>>,
) -> MonitorConfig {
    let (events, mut receiver) = mpsc::unbounded_channel::<MonitorStatePayload>();
    tokio::spawn({
        let (publisher, last) = (publisher.clone(), last.clone());
        async move {
            while let Some(payload) = receiver.recv().await {
                last.publish(&publisher, payload);
            }
        }
    });
    let counter = publisher.clone();
    MonitorConfig {
        outputs: bridge_platform::system_audio_outputs(),
        devices,
        clients: Arc::new(move || counter.subscribers()),
        events: Some(events),
    }
}

/// Reads the pack of `--simulate-studio`. A pack that cannot be played stops Bridge at its start,
/// rather than running with half a studio.
fn load_simulation(cli: &Cli, decoder: bool) -> Result<Option<Arc<SimulatedStudio>>> {
    let Some(dir) = &cli.simulate_studio else {
        return Ok(None);
    };
    let studio =
        SimulatedStudio::load(dir).with_context(|| format!("cannot simulate the studio of {}", dir.display()))?;
    anyhow::ensure!(
        decoder || studio.cameras().is_empty(),
        "cannot simulate the studio: ffmpeg is needed to play the cameras and was not found"
    );
    tracing::warn!(
        dir = %dir.display(),
        cameras = studio.cameras().len(),
        microphones = studio.microphones().len(),
        "devices with ids \"sim:\" play recorded files (--simulate-studio)"
    );
    Ok(Some(Arc::new(studio)))
}

/// Opens the GPU for Program Output. `None` leaves Bridge without a renderer.
///
/// The source manager starts first, reading the renderer's share from a slot: the renderer may
/// be rebuilt on another device later, and capture follows it (D12).
fn open_renderer(
    cli: &Cli,
    assets: Option<AssetDir>,
    ffmpeg: Option<PathBuf>,
    sounds: &VisualSounds,
    browser: Option<(&bridge_platform::BrowserSettings, &BrowserEngineSlot)>,
    simulation: Option<&Arc<SimulatedStudio>>,
) -> Option<(Render, RendererInfo)> {
    let (assets_open, decoder_found) = (assets.is_some(), ffmpeg.is_some());
    let slot = GpuShareSlot::resetting();
    let tick_hint = Arc::new(TickHint::new());
    let mut sessions = match browser {
        Some((settings, _)) => {
            let settings = bridge_platform::BrowserSettings {
                sounds: sounds.clone(),
                ..settings.clone()
            };
            bridge_platform::system_sessions_with_browser(slot.clone(), settings)
        }
        None => bridge_platform::system_sessions_with(slot.clone()),
    };
    if cli.av_sync_test {
        // The camera `moonbase:sync-test` flashes; the audio side is wired in `AudioSetup`.
        sessions = Box::new(SyncTestSessions::new(sessions));
    }
    if let (Some(simulation), Some(ffmpeg)) = (simulation, &ffmpeg) {
        sessions = Box::new(SimulatedCameras::new(Arc::clone(simulation), ffmpeg.clone(), sessions));
    }
    if let Some(assets) = &assets {
        // Video files are sources like the devices, decoded by `ffmpeg`.
        sessions = Box::new(
            VideoSessions::new(ffmpeg, assets.dir.clone(), sessions, Arc::clone(&tick_hint))
                .with_sounds(sounds.clone()),
        );
    }
    let sources = match SourceManager::spawn(sessions) {
        Ok(sources) => Some(Arc::new(sources)),
        Err(error) => {
            tracing::error!(%error, "cannot start the source manager; screens stay empty");
            None
        }
    };
    if let Some(sources) = &sources {
        // The mix subscribes to the film or the page it plays, so it runs while the renderer sleeps.
        sounds.set_pictures(sources);
    }
    let mut setup = RendererSetup::new(cli.gpu.clone(), cli.capture_path == CapturePathChoice::Auto);
    setup.assets = assets;
    setup.sources.clone_from(&sources);
    setup.share = Some(slot);
    setup.tick_hint = Some(tick_hint);
    if let Some((_, engine)) = browser {
        setup.browser_engine = Arc::clone(engine);
    }
    // The loop resizes to the loaded profile; this is only the first target.
    match setup.open(Size::new(1920.0, 1080.0), SoftwareAdapter::Allow) {
        Ok(compositor) => {
            let info = compositor.info().clone();
            // A test pattern replaces Program, so no film is on air.
            let films = !cli.test_pattern && film_control_announced(sources.is_some(), assets_open, decoder_found);
            let render = Render {
                compositor,
                bus: FrameBus::new(),
                sources,
                setup,
                films,
                scene_preview: scene_preview_channel(cli),
            };
            Some((render, info))
        }
        Err(error) => {
            tracing::error!(%error, "no GPU for Program Output; stream.start needs --test-pattern");
            None
        }
    }
}

/// The asset directory as the renderer reads it.
fn render_assets(store: &AssetStore) -> AssetDir {
    AssetDir {
        dir: store.dir().to_owned(),
        arrivals: store.arrivals(),
    }
}

/// Finds `ffmpeg` and the encoders that work with it.
async fn discover_ffmpeg(explicit: Option<&PathBuf>) -> (Option<PathBuf>, Vec<EncoderInfo>) {
    let Some(ffmpeg) = bridge_encoder::locate(explicit.map(PathBuf::as_path)) else {
        if let Some(path) = explicit {
            tracing::warn!(path = %path.display(), "--ffmpeg is not a file; streaming is off");
        } else {
            tracing::warn!(
                "{} not found next to Bridge or on PATH; streaming is off",
                bridge_encoder::EXE_NAME
            );
        }
        return (None, Vec::new());
    };
    let Some(version) = bridge_encoder::version(&ffmpeg, PROBE_TIMEOUT).await else {
        tracing::warn!(ffmpeg = %ffmpeg.display(), "ffmpeg -version failed; streaming is off");
        return (None, Vec::new());
    };
    tracing::info!(ffmpeg = %ffmpeg.display(), %version, "ffmpeg found");
    let encoders = bridge_encoder::probe_encoders(&ffmpeg, bridge_encoder::candidates(), PROBE_TIMEOUT).await;
    if encoders.is_empty() {
        tracing::warn!("no H.264 encoder works with this ffmpeg; streaming is off");
    }
    (Some(ffmpeg), encoders)
}

/// The folders Bridge uses. The asset store is opened. The recording folder is only named: it is
/// made when a recording starts, so a Bridge that never records leaves nothing in Videos.
fn open_folders(cli: &Cli) -> Result<(PathBuf, PathBuf, Option<Arc<AssetStore>>)> {
    let asset_dir = cli.asset_dir.clone().map_or_else(logging::default_asset_dir, Ok)?;
    let recording_dir = cli
        .recording_dir
        .clone()
        .map_or_else(logging::default_recording_dir, Ok)?;
    let assets = AssetStore::open(&asset_dir)
        .inspect_err(|error| {
            tracing::error!(%error, dir = %asset_dir.display(), "cannot open the asset directory; pictures stay empty");
        })
        .ok()
        .map(Arc::new);
    Ok((asset_dir, recording_dir, assets))
}

/// The installers of the packages, and the versions of the browser engine where it is one of them.
type OpenModules = (Vec<Installer>, Option<bridge_modules::Versions>);

/// The installers of the downloadable packages, when this platform has any and the folder opens.
/// The check of the files on disk and the thread are started later, in [`App::new`], where the
/// publisher exists.
fn open_modules(dir: &Path) -> OpenModules {
    #[cfg(target_arch = "x86_64")]
    {
        let fetcher: Arc<dyn bridge_modules::Fetcher> =
            Arc::new(bridge_modules::HttpsFetcher::new(env!("CARGO_PKG_VERSION")));
        open_modules_with(dir, &fetcher)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = dir;
        OpenModules::default()
    }
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
fn open_modules_with(dir: &Path, fetcher: &Arc<dyn bridge_modules::Fetcher>) -> OpenModules {
    let Some(platform) = bridge_modules::Platform::current() else {
        return OpenModules::default();
    };
    bridge_modules::open_packages(dir, platform, env!("CARGO_PKG_VERSION"), fetcher)
        .inspect_err(|error| {
            tracing::error!(%error, dir = %dir.display(), "cannot open the modules folder; packages are off");
        })
        .unwrap_or_default()
}

/// The downloadable packages before the server runs.
struct ModulesSetup {
    dir: PathBuf,
    /// Empty when there are none.
    installers: Vec<Installer>,
    /// The versions of the browser engine, where it is a package.
    versions: Option<Box<bridge_modules::Versions>>,
    /// Whether the engine may update by itself.
    update: bool,
    /// Set while a stream or a recording runs.
    on_air: Arc<AtomicBool>,
    /// The browser engine, where it is one of them and there is a renderer to draw pages.
    browser: Option<browser_engine::Waiting>,
}

/// The installers of the packages and the folder they use.
fn modules_setup(cli: &Cli) -> Result<ModulesSetup> {
    let dir = cli.modules_dir.clone().map_or_else(logging::default_modules_dir, Ok)?;
    let (installers, versions) = open_modules(&dir);
    let engine = installers
        .iter()
        .find(|installer| installer.package().id == bridge_contract::director_module::BROWSER)
        .map(Installer::target);
    let browser = browser_engine::settings(cli, engine).map(|settings| {
        let (slot, sound) = browser_engine::slots(&settings, &installers);
        browser_engine::Waiting {
            settings,
            slot,
            sound,
            mixed: false,
            late: LateFeatures::default(),
        }
    });
    Ok(ModulesSetup {
        dir,
        installers,
        versions: versions.map(Box::new),
        update: !cli.no_update_check,
        on_air: Arc::default(),
        browser,
    })
}

impl ModulesSetup {
    /// Adds `director_modules` when there are packages. Independent of the director: it is also there
    /// without the mixer.
    fn announce(&self, features: &mut Vec<String>) {
        if !self.installers.is_empty() {
            features.push(FEATURE_DIRECTOR_MODULES.to_owned());
        }
    }

    /// Gives the sound of web pages to the mix, and adds `browser_audio` when Bridge advertises the mix
    /// and the engine is there. An engine that comes later adds it then.
    fn mix_pages(&mut self, audio: &mut AudioSetup, features: &mut Vec<String>) {
        let Some(browser) = &mut self.browser else {
            return;
        };
        audio.pages = browser.sound.clone();
        browser.mixed = audio.announce;
        if browser.mixed && browser.sound.port().is_some() {
            features.push(FEATURE_BROWSER_AUDIO.to_owned());
        }
    }
}

/// Starts the modules thread. A failure turns the packages off: the command then lands in the
/// session, which answers `not_supported`. The feature was announced by then (a thread that cannot
/// start is rare, and it is logged).
fn start_modules(setup: ModulesSetup, publisher: &Publisher) -> Option<bridge_modules::ModulesHandle> {
    if setup.installers.is_empty() {
        return None;
    }
    let publisher = publisher.clone();
    let publish: bridge_modules::PublishModules = Arc::new(move |payload| {
        publisher.publish(&bridge_contract::ServerFrame::DirectorModulesState {
            payload: payload.clone(),
        });
    });
    let engine = setup
        .versions
        .zip(setup.browser.as_ref())
        .and_then(|(versions, browser)| {
            let on_air = setup.on_air;
            let busy = Arc::new(move || on_air.load(Ordering::Relaxed));
            let trial = browser_engine::trial(browser.settings.clone())?;
            Some((*versions, bridge_modules::EngineUpdates::new(setup.update, busy, trial)))
        });
    let modules = bridge_modules::spawn_with(setup.installers, engine, publish)
        .inspect_err(|error| tracing::error!(%error, "cannot start the modules thread; packages are off"))
        .ok();
    if let Some(browser) = setup.browser {
        browser_engine::follow(browser, modules.clone());
    }
    modules
}

/// The output Bridge runs, the encoders that work with it, and what finishes their files at exit.
struct Chosen {
    output: OutputChoice,
    encoders: Vec<EncoderInfo>,
    stream_trigger: Option<ShutdownTrigger>,
    recorder_trigger: Option<ShutdownTrigger>,
    /// The benchmark, once the session exists. Stopped before the `ffmpeg` processes at exit.
    benchmark: Option<Arc<OnceLock<Benchmark>>>,
}

/// Picks the simulated output, or finds `ffmpeg` and builds the stream's output and the recorder.
async fn choose_output(
    cli: &Cli,
    render: Option<&Render>,
    audio: &AudioSetup,
    recording_dir: &Path,
    features: &mut Vec<String>,
) -> Chosen {
    if cli.simulate_output {
        features.push(FEATURE_SIMULATED_OUTPUT.to_owned());
        return Chosen {
            output: OutputChoice::Simulated,
            encoders: Vec::new(),
            stream_trigger: None,
            recorder_trigger: None,
            benchmark: None,
        };
    }
    if let Some(node) = &cli.vaapi_device {
        bridge_encoder::force_vaapi_device(node.clone());
    }
    let (ffmpeg, working) = discover_ffmpeg(cli.ffmpeg.as_ref()).await;
    let (stream_trigger, shutdown) = shutdown_pair();
    let (telemetry, _) = watch::channel(Telemetry::default());
    let (recorder, recorder_trigger) = recorder_setup(
        RecorderInputs {
            simulate: cli.simulate_output,
            frames: render.map(|render| render.bus.clone()),
            ffmpeg: ffmpeg.as_deref(),
            encoders: &working,
            record: &audio.record,
            dir: recording_dir,
            can_open_folder: bridge_platform::can_open_folders(),
        },
        features,
    )
    .unzip();
    let encoders = working.clone();
    let slot = Arc::new(OnceLock::new());
    let program = render.is_some() && !cli.test_pattern;
    let benchmark = benchmark::announced(cli.simulate_output, program, ffmpeg.is_some(), working.len())
        .then(|| {
            features.push(FEATURE_BENCHMARK.to_owned());
            ffmpeg.clone().map(|ffmpeg| {
                Box::new(BenchmarkSetup {
                    speeds: Arc::new(FfmpegSpeeds::new(ffmpeg, cli.gpu.clone())),
                    encoders: working.clone(),
                    slot: Arc::clone(&slot),
                })
            })
        })
        .flatten();
    let announced = benchmark.is_some();
    let mut config = FfmpegConfig::new(ffmpeg, working);
    if !cli.test_pattern {
        // Without a renderer the input stays Program Output, so `stream.start` explains why it
        // cannot start (`render_unavailable`) instead of publishing a test pattern.
        config.input = Input::RawPipe;
        if let Some(render) = render {
            config = config.with_program(render.bus.clone()).with_audio(audio.pcm.clone());
        }
    }
    Chosen {
        output: OutputChoice::Ffmpeg {
            config,
            telemetry,
            shutdown,
            recorder: recorder.map(Box::new),
            benchmark,
        },
        encoders,
        stream_trigger: Some(stream_trigger),
        recorder_trigger,
        benchmark: announced.then_some(slot),
    }
}

fn main() -> Result<()> {
    // Before the runtime starts its threads.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    arenas::limit();
    start()
}

#[tokio::main]
async fn start() -> Result<()> {
    let cli = Cli::parse();
    let log_dir = cli.log_dir.clone().map_or_else(logging::default_log_dir, Ok)?;
    let _log_guard = logging::init(&log_dir, &cli.log_filter)?;
    // Before the ffmpeg probe: a second start only points at the running Bridge.
    let slot = SessionSlot::default();
    let desktop = match desktop::Desktop::start(&cli, &log_dir, &slot) {
        desktop::Started::AlreadyRunning => {
            tracing::info!(
                port = cli.port,
                "already running; the running Bridge was told and this start exits"
            );
            return Ok(());
        }
        desktop::Started::Desktop(desktop) => desktop,
    };
    // The release build has no console, so without this line a busy port looks like nothing happened.
    let result = run(cli, &log_dir, desktop.as_ref(), &slot)
        .await
        .inspect_err(|error| tracing::error!(error = format!("{error:#}"), "bridge cannot run and exits"));
    let exit = match (result, desktop.as_ref()) {
        (Ok(exit), _) => exit,
        (Err(error), Some(desktop)) => {
            // The tray shows the error and waits for Quit or Restart instead of vanishing.
            desktop.fail(desktop::fail_reason(&error));
            desktop.wait_for_exit().await
        }
        (Err(error), None) => return Err(error),
    };
    if let Some(desktop) = desktop {
        desktop.finish(exit);
    }
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "the start and the end of Bridge, in order")]
async fn run(cli: Cli, log_dir: &Path, desktop: Option<&desktop::Desktop>, slot: &SessionSlot) -> Result<Exit> {
    let origins = cli.origins.len();
    let simulate = cli.simulate_output;
    let test_pattern = cli.test_pattern;
    let (asset_dir, recording_dir, assets) = open_folders(&cli)?;
    let asset_dir_for_render = assets.as_deref().map(render_assets);
    // Video files need it even when nothing is streamed. `discover_ffmpeg` says when it is missing.
    let decoder = bridge_encoder::locate(cli.ffmpeg.as_deref());
    let simulation = load_simulation(&cli, decoder.is_some())?;
    let mut audio_files = AudioFiles::new(decoder.clone(), assets.as_deref());
    audio_files.simulation.clone_from(&simulation);
    // Before the renderer and the features: both ask capture what this system can do.
    match logging::default_state_dir() {
        Ok(dir) => bridge_platform::configure_state_dir(dir),
        Err(error) => tracing::warn!(%error, "picked screens are not kept after a restart"),
    }
    let mut modules = modules_setup(&cli)?;
    let browser = modules
        .browser
        .as_ref()
        .map(|browser| (&browser.settings, &browser.slot));
    let (render, renderer_info) = open_renderer(
        &cli,
        asset_dir_for_render,
        decoder,
        &audio_files.sounds,
        browser,
        simulation.as_ref(),
    )
    .unzip();
    if render.is_none() {
        // Nothing to draw a page on, so an engine that comes later turns nothing on.
        modules.browser = None;
    }

    if !cli.no_hotkeys {
        // Beside the portal questions below, not after them.
        bridge_platform::begin_hotkeys_probe();
    }
    let (mut features, preview) = preview_and_features(render.as_ref(), assets.is_some());
    let scene_preview = scene_preview_source(render.as_ref(), &mut features);
    let meter = Arc::default();
    let hub = source_preview_hub(render.as_ref(), cli.max_previews, &mut features);
    let source_previews = hub.as_ref().map(|hub| Hub::source(hub, &meter));
    let mut audio = AudioSetup::new(&cli, render.is_some(), &mut features, audio_files);
    modules.mix_pages(&mut audio, &mut features);
    let Chosen {
        output: choice,
        encoders,
        stream_trigger: trigger,
        recorder_trigger,
        benchmark,
    } = choose_output(&cli, render.as_ref(), &audio, &recording_dir, &mut features).await;

    modules.announce(&mut features);
    if simulation.is_some() {
        features.push(FEATURE_SIMULATED_STUDIO.to_owned());
    }
    let modules_dir = modules.dir.clone();
    let late_features = modules
        .browser
        .as_ref()
        .map_or_else(LateFeatures::default, |browser| browser.late.clone());
    let hotkeys = open_hotkeys(&cli, &mut features)?;
    let hotkeys_slot = hotkeys.as_ref().map(|setup| Arc::clone(&setup.slot));

    let mut backend = bridge_platform::system_backend();
    if let Some(simulation) = &simulation {
        backend = Box::new(SimulatedDevices::new(backend, simulation));
    }
    let devices = DeviceWatcher::spawn(backend, bridge_platform::POLL_INTERVAL)
        .inspect_err(|error| tracing::error!(%error, "cannot start the device list; Studio sees no devices"))
        .ok();

    let plugins = DirectorSetup::new(&cli)?;
    let directors_dir = plugins.plugins_dir.clone();
    let media_url = Arc::clone(&plugins.media_url);
    let pictures = Arc::clone(&plugins.pictures);
    let heard = Arc::clone(&plugins.heard);
    let session_slot = Arc::clone(slot);
    let (server, _publisher) = Server::bind(
        Config {
            port: cli.port,
            origins: cli.origins,
            bridge_version: env!("CARGO_PKG_VERSION").to_owned(),
            assets: assets.clone(),
            preview,
            scene_preview,
            source_previews,
            director_cameras: Some(DirectorCameraSource(Arc::clone(&pictures) as _)),
            director_sound: Some(DirectorSoundSource(Arc::clone(&heard) as _)),
            capabilities: Capabilities {
                device_platform: bridge_platform::device_platform(),
                encoders: encoders.clone(),
                features,
                project_format_versions: bridge_project::SUPPORTED_FORMAT_VERSIONS.to_vec(),
                effects: drawn_effects(renderer_info.is_some()),
                renderer: renderer_info.clone(),
            },
            late_features,
        },
        move |publisher| {
            let app = App::new(
                publisher,
                modules,
                choice,
                render,
                devices,
                hub.as_ref(),
                Some(meter),
                audio,
                hotkeys,
                plugins,
            );
            *session_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(app.session.clone());
            app
        },
    )
    .await?;
    if let Some(desktop) = desktop {
        desktop.server_started(server.local_addr().port(), server.connections(), slot);
    }
    let addr = server.local_addr();
    let _ = media_url.set(format!("http://127.0.0.1:{}", addr.port()));

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        contract = %CONTRACT_VERSION,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        %addr,
        origins,
        simulate_output = simulate,
        test_pattern,
        renderer = ?renderer_info.as_ref().map(|info| format!("{} ({})", info.adapter, info.backend)),
        encoders = ?encoders.iter().map(|encoder| encoder.id.as_str()).collect::<Vec<_>>(),
        log_dir = %log_dir.display(),
        asset_dir = %asset_dir.display(),
        recording_dir = %recording_dir.display(),
        modules_dir = %modules_dir.display(),
        directors_dir = %directors_dir.display(),
        "bridge started",
    );

    // Why the server stops: a signal, or the tray's Quit, Restart or update.
    let reason: Arc<OnceLock<Exit>> = Arc::default();
    let why = Arc::clone(&reason);
    let tray_exit = desktop.map(desktop::Desktop::exit_watch);
    let outcome = server.serve(wait_for_stop(tray_exit, why)).await;
    // First, and also after a failure: a Bridge started next must find the keys free.
    if let Some(hotkeys) = hotkeys_slot.as_ref().and_then(|slot| slot.get()) {
        hotkeys.close();
    }
    outcome.context("http server failed")?;
    let exit = reason.get().copied().unwrap_or(Exit::Quit);
    if let Some(desktop) = desktop {
        desktop.stopping();
    }
    slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    wind_down(
        pictures.director().cloned(),
        benchmark.as_ref().and_then(|slot| slot.get()),
        trigger,
        recorder_trigger,
    )
    .await;
    tracing::info!("bridge stopped");
    Ok(exit)
}

/// Waits for a signal or for the tray's Quit, Restart or update, and keeps which came first.
async fn wait_for_stop(tray_exit: Option<watch::Receiver<Option<Exit>>>, why: Arc<OnceLock<Exit>>) {
    let exit = tokio::select! {
        result = shutdown::wait_for_signal() => {
            if let Err(error) = result {
                tracing::error!(%error, "cannot wait for a shutdown signal");
            }
            Exit::Quit
        }
        exit = desktop::wait_for_exit(tray_exit) => exit,
    };
    let _ = why.set(exit);
}

/// Stops what runs outside the server, at exit.
async fn wind_down(
    director: Option<bridge_director::Handle>,
    benchmark: Option<&Benchmark>,
    trigger: Option<ShutdownTrigger>,
    recorder_trigger: Option<ShutdownTrigger>,
) {
    // The benchmark's encoder goes first, so it cannot hold a hardware session while the others
    // finish.
    if let Some(benchmark) = benchmark {
        benchmark.stop("no_clients").await;
    }
    // Both finish at once: a recording that needs its grace period does not delay the stream's.
    tokio::join!(
        async {
            if let Some(trigger) = trigger {
                trigger.shutdown(SHUTDOWN_WAIT).await;
            }
        },
        async {
            if let Some(trigger) = recorder_trigger {
                trigger.shutdown(RECORDER_SHUTDOWN_WAIT).await;
            }
        },
        async {
            // The plugin gets its closed stdin and its time to exit.
            if let Some(director) = director {
                let stopped = tokio::task::spawn_blocking(move || director.shutdown(DIRECTOR_SHUTDOWN_WAIT)).await;
                if let Err(error) = stopped {
                    tracing::warn!(%error, "cannot stop the director");
                }
            }
        }
    );
}

/// Serves the platform's devices, where windows are captured its window list, and where the system
/// has its own dialog the picker to Studio.
fn wire<O: Output>(app: SessionApp<O>, devices: Option<watch::Receiver<Vec<Device>>>) -> SessionApp<O> {
    let app = match devices {
        Some(list) => app.with_devices(list),
        None => app,
    };
    let app = if capture_support().window {
        app.with_windows(Arc::new(bridge_platform::list_windows))
    } else {
        app
    };
    match bridge_platform::screen_picker() {
        Some(picker) => app.with_screen_picker(picker),
        None => app,
    }
}

/// Whether there is a captured source a preview can show.
const fn previews_supported(support: CaptureSupport) -> bool {
    support.screen || support.window || support.camera
}

/// Source previews, where sources are captured (with a renderer).
fn source_preview_hub(render: Option<&Render>, max: usize, features: &mut Vec<String>) -> Option<Arc<Hub>> {
    let manager = render?.sources.clone()?;
    let hub = previews_supported(capture_support()).then(|| Arc::new(Hub::new(manager, max)))?;
    features.push(FEATURE_SOURCE_PREVIEW.to_owned());
    features.push(FEATURE_SOURCE_STILL.to_owned());
    Some(hub)
}

/// Feature flags and the preview source that follow from a renderer and an asset directory.
fn preview_and_features(render: Option<&Render>, assets: bool) -> (Vec<String>, Option<PreviewSource>) {
    let mut features = Vec::new();
    if assets {
        features.push(FEATURE_ASSET_UPLOAD.to_owned());
    }
    let preview = render.map(|render| PreviewSource(Arc::new(LivePreview(render.bus.clone()))));
    if preview.is_some() {
        features.push(FEATURE_PROGRAM_PREVIEW.to_owned());
    }
    if render.is_some() {
        features.push(FEATURE_SCENE_TRANSITIONS.to_owned());
    }
    if render.is_some_and(|render| render.films) {
        features.push(FEATURE_MEDIA_CONTROL.to_owned());
    }
    if render.is_some() {
        capture_features(capture_support(), &mut features);
    }
    if render.is_some_and(|render| render.setup.browser_engine.get().is_some()) {
        features.push(FEATURE_BROWSER_SOURCE.to_owned());
    }
    (features, preview)
}

/// The feature of each kind of source this platform captures.
fn capture_features(support: CaptureSupport, features: &mut Vec<String>) {
    let kinds = [
        (support.screen, FEATURE_SCREEN_CAPTURE),
        (support.window, FEATURE_WINDOW_CAPTURE),
        (support.pick, FEATURE_SCREEN_PICK),
        (support.camera, FEATURE_CAMERA_CAPTURE),
    ];
    features.extend(
        kinds
            .into_iter()
            .filter(|(supported, _)| *supported)
            .map(|(_, name)| name.to_owned()),
    );
}

/// `GET /preview.mjpeg`, and its `scene_preview` feature: with a renderer, unless
/// `--no-scene-preview`.
fn scene_preview_source(render: Option<&Render>, features: &mut Vec<String>) -> Option<PreviewSource> {
    let render = render.filter(|render| render.scene_preview.is_some())?;
    features.push(FEATURE_SCENE_PREVIEW.to_owned());
    Some(PreviewSource(Arc::new(LiveScenePreview(render.bus.clone()))))
}

/// `GET /program.mjpeg` reading the renderer's preview frames.
struct LivePreview(FrameBus);

impl ProgramPreview for LivePreview {
    fn watch(&self, width: u32) -> Box<dyn PreviewWatch> {
        Box::new(LiveWatch(self.0.open_preview(width)))
    }
}

/// `GET /preview.mjpeg` reading the pictures of the previewed scene.
struct LiveScenePreview(FrameBus);

impl ProgramPreview for LiveScenePreview {
    fn watch(&self, width: u32) -> Box<dyn PreviewWatch> {
        Box::new(LiveWatch(self.0.open_scene_preview(width)))
    }
}

struct LiveWatch(PreviewSubscription);

impl PreviewWatch for LiveWatch {
    fn latest(&self) -> Option<Arc<PreviewPixels>> {
        self.0
            .latest()
            .map(|frame| Arc::new(PreviewPixels::memory(frame.width, frame.height, frame.data.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn director_data_stays_beside_a_moved_modules_folder() {
        let base = std::env::temp_dir().join("second-bridge");
        let modules = base.join("modules").display().to_string();
        let cli = Cli::try_parse_from(["moonbase-bridge", "--modules-dir", &modules]).unwrap();
        assert_eq!(DirectorSetup::new(&cli).unwrap().data_dir, base.join("director-data"));
    }

    #[test]
    fn drawn_effects_are_listed_only_with_a_renderer() {
        assert_eq!(drawn_effects(true), bridge_render::DRAWN_EFFECTS);
        assert!(drawn_effects(false).is_empty());
    }

    fn encoder(id: &str) -> EncoderInfo {
        bridge_encoder::info(bridge_encoder::spec(id).expect("known encoder"))
    }

    /// Features after `recorder_setup` with the given pieces, and whether a recorder came back.
    fn recording(simulate: bool, renderer: bool, ffmpeg: bool, encoders: &[EncoderInfo]) -> (Vec<String>, bool) {
        recording_with((simulate, renderer, ffmpeg), encoders, false)
    }

    fn recording_with(
        (simulate, renderer, ffmpeg): (bool, bool, bool),
        encoders: &[EncoderInfo],
        open_folder: bool,
    ) -> (Vec<String>, bool) {
        let mut features = Vec::new();
        let path = PathBuf::from("ffmpeg");
        let record = PcmBus::new();
        let setup = recorder_setup(
            RecorderInputs {
                simulate,
                frames: renderer.then(FrameBus::new),
                ffmpeg: ffmpeg.then_some(path.as_path()),
                encoders,
                record: &record,
                dir: Path::new("/never/made"),
                can_open_folder: open_folder,
            },
            &mut features,
        );
        (features, setup.is_some())
    }

    #[test]
    fn a_film_that_fails_is_reported_once_whoever_sees_it_first() {
        let film = SourceId::from("film");
        let other = SourceId::from("other");
        let mut once = OneReport::default();
        // The renderer first: the mix says the same and is not heard.
        assert!(once.error(&film, "asset_missing", Reporter::Renderer));
        assert!(!once.error(&film, "asset_missing", Reporter::Mix));
        // The renderer says it again for a new revision.
        assert!(once.error(&film, "asset_missing", Reporter::Renderer));
        // Another cause, or another source, is a report of its own.
        assert!(once.error(&film, "decode_failed", Reporter::Mix));
        assert!(once.error(&other, "decode_failed", Reporter::Mix));
        // One recovery, not two.
        assert!(once.recovered(&film));
        assert!(!once.recovered(&film));
        // The mix first, while the renderer sleeps, and the renderer wakes to the same failure.
        let mut once = OneReport::default();
        assert!(once.error(&film, "asset_missing", Reporter::Mix));
        assert!(!once.error(&film, "asset_missing", Reporter::Renderer));
        assert!(once.recovered(&film));
        assert!(!once.recovered(&film));
        // A recovery nobody reported is nothing.
        assert!(!OneReport::default().recovered(&film));
    }

    #[test]
    fn recording_is_advertised_only_with_a_renderer_ffmpeg_an_encoder_and_a_real_output() {
        let x264 = [encoder(bridge_encoder::LIBX264)];
        let (features, has) = recording(false, true, true, &x264);
        assert!(has);
        assert_eq!(features, [FEATURE_RECORDING]);
        // Every missing piece takes the flag away, and the recorder with it.
        for (simulate, renderer, ffmpeg, encoders) in [
            (true, true, true, &x264[..]),
            (false, false, true, &x264[..]),
            (false, true, false, &x264[..]),
            (false, true, true, &[][..]),
        ] {
            let (features, has) = recording(simulate, renderer, ffmpeg, encoders);
            assert!(features.is_empty(), "{simulate} {renderer} {ffmpeg} {}", encoders.len());
            assert!(!has);
        }
    }

    #[test]
    fn opening_the_folder_is_advertised_only_with_a_recorder_and_a_system_that_can() {
        let x264 = [encoder(bridge_encoder::LIBX264)];
        let (features, _) = recording_with((false, true, true), &x264, true);
        assert_eq!(features, [FEATURE_RECORDING, FEATURE_RECORDING_OPEN_FOLDER]);
        let (features, _) = recording_with((false, true, true), &x264, false);
        assert_eq!(features, [FEATURE_RECORDING]);
        // Without a recorder the flag stays away, whatever the system can do.
        for (simulate, renderer, ffmpeg, encoders) in [
            (true, true, true, &x264[..]),
            (false, false, true, &x264[..]),
            (false, true, false, &x264[..]),
            (false, true, true, &[][..]),
        ] {
            let (features, has) = recording_with((simulate, renderer, ffmpeg), encoders, true);
            assert!(features.is_empty() && !has, "{simulate} {renderer} {ffmpeg}");
        }
    }

    #[test]
    fn asking_for_the_recorder_makes_no_folder() {
        let root = std::env::temp_dir().join(format!("moonbase-no-folder-{}", std::process::id()));
        let dir = root.join("Videos").join("Moonbase");
        let mut features = Vec::new();
        let path = PathBuf::from("ffmpeg");
        let record = PcmBus::new();
        let _ = recorder_setup(
            RecorderInputs {
                simulate: false,
                frames: Some(FrameBus::new()),
                ffmpeg: Some(path.as_path()),
                encoders: &[encoder(bridge_encoder::LIBX264)],
                record: &record,
                dir: &dir,
                can_open_folder: true,
            },
            &mut features,
        );
        assert!(!root.exists());
    }

    #[test]
    fn file_stamps_are_sortable_and_have_fixed_width() {
        let time = OffsetDateTime::from_unix_timestamp(1_767_225_600 + 3 * 3600 + 4 * 60 + 5).unwrap();
        assert_eq!(file_stamp(time), "20260101-030405");
        assert_eq!(local_file_stamp().len(), "20260101-030405".len());
    }

    fn advertised(arguments: &[&str]) -> Vec<String> {
        advertised_with(arguments, AudioFiles::default())
    }

    fn advertised_with(arguments: &[&str], files: AudioFiles) -> Vec<String> {
        let cli = Cli::try_parse_from(arguments).unwrap();
        let mut features = Vec::new();
        let _audio = AudioSetup::new(&cli, false, &mut features, files);
        features
    }

    #[test]
    fn scene_transitions_are_advertised_with_a_renderer() {
        let has = |features: &[String]| features.iter().any(|name| name == FEATURE_SCENE_TRANSITIONS);
        assert!(!has(&preview_and_features(None, true).0));
        let Ok(gpu) = bridge_render::Gpu::new() else {
            return;
        };
        let render = Render {
            compositor: Compositor::new(gpu, bridge_render::Size::new(200.0, 100.0)),
            bus: FrameBus::new(),
            sources: None,
            setup: RendererSetup::new(None, false),
            films: false,
            scene_preview: None,
        };
        assert!(has(&preview_and_features(Some(&render), false).0));
    }

    #[test]
    fn scene_preview_is_announced_with_a_renderer_and_not_with_no_scene_preview() {
        let announced = |render: Option<&Render>| {
            let mut features = Vec::new();
            let source = scene_preview_source(render, &mut features);
            assert_eq!(source.is_some(), features == [FEATURE_SCENE_PREVIEW]);
            source.is_some()
        };
        assert!(!announced(None));
        let channel = |arguments: &[&str]| scene_preview_channel(&Cli::try_parse_from(arguments).unwrap());
        assert!(channel(&["moonbase-bridge"]).is_some());
        assert!(channel(&["moonbase-bridge", "--no-scene-preview"]).is_none());
        let Ok(gpu) = bridge_render::Gpu::new() else {
            return;
        };
        let mut render = Render {
            compositor: Compositor::new(gpu, bridge_render::Size::new(200.0, 100.0)),
            bus: FrameBus::new(),
            sources: None,
            setup: RendererSetup::new(None, false),
            films: false,
            scene_preview: channel(&["moonbase-bridge"]),
        };
        assert!(announced(Some(&render)));
        render.scene_preview = channel(&["moonbase-bridge", "--no-scene-preview"]);
        assert!(!announced(Some(&render)));
    }

    #[test]
    fn browser_source_needs_a_renderer_and_the_engine() {
        let has = |features: &[String]| features.iter().any(|name| name == FEATURE_BROWSER_SOURCE);
        // No renderer: nothing to draw a page on.
        assert!(!has(&preview_and_features(None, true).0));
        let Ok(gpu) = bridge_render::Gpu::new() else {
            return;
        };
        let render = Render {
            compositor: Compositor::new(gpu, bridge_render::Size::new(200.0, 100.0)),
            bus: FrameBus::new(),
            sources: None,
            setup: RendererSetup::new(None, false),
            films: false,
            scene_preview: None,
        };
        // A renderer, but no engine (no WebView2 runtime, or its package is not there): off.
        assert!(!has(&preview_and_features(Some(&render), true).0));
        render
            .setup
            .browser_engine
            .set(bridge_render::BrowserEngine { bridge_port: 9473 })
            .unwrap();
        assert!(has(&preview_and_features(Some(&render), true).0));
    }

    fn files(ffmpeg: bool, assets: bool) -> AudioFiles {
        AudioFiles {
            ffmpeg: ffmpeg.then(|| PathBuf::from("ffmpeg")),
            assets: assets.then(|| PathBuf::from("assets")),
            sounds: VisualSounds::default(),
            simulation: None,
        }
    }

    #[test]
    fn each_capture_feature_and_the_previews_follow_the_platform() {
        let none = CaptureSupport::default();
        let advertised = |support| {
            let mut features = Vec::new();
            capture_features(support, &mut features);
            features
        };
        assert_eq!(advertised(none), Vec::<String>::new());
        assert!(!previews_supported(CaptureSupport {
            audio: true,
            pick: true,
            ..none
        }));
        for (support, name) in [
            (CaptureSupport { screen: true, ..none }, FEATURE_SCREEN_CAPTURE),
            (CaptureSupport { window: true, ..none }, FEATURE_WINDOW_CAPTURE),
            (CaptureSupport { camera: true, ..none }, FEATURE_CAMERA_CAPTURE),
        ] {
            assert_eq!(advertised(support), [name]);
            assert!(previews_supported(support), "{name}");
        }
        // The dialog is not a source: without a screen or a window there is nothing to show.
        let pick = CaptureSupport { pick: true, ..none };
        assert_eq!(advertised(pick), [FEATURE_SCREEN_PICK]);
    }

    #[test]
    fn system_audio_is_advertised_with_the_mix_even_without_the_monitor() {
        let audio = capture_support().audio;
        let both = advertised(&["moonbase-bridge", "--simulate-output"]);
        assert_eq!(both.iter().any(|name| name == FEATURE_AUDIO_MIX), audio);
        assert_eq!(both.iter().any(|name| name == FEATURE_AUDIO_MONITOR), audio);
        assert_eq!(both.iter().any(|name| name == FEATURE_SYSTEM_AUDIO), audio);
        let silent = advertised(&["moonbase-bridge", "--simulate-output", "--no-monitor"]);
        assert!(!silent.iter().any(|name| name == FEATURE_AUDIO_MONITOR));
        assert_eq!(silent.iter().any(|name| name == FEATURE_SYSTEM_AUDIO), audio);
    }

    #[test]
    fn a_simulated_studio_brings_the_mix_to_a_system_without_audio() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("a.wav"), wav_of_silence()).expect("wav");
        let pack = r#"{"schema":1,"durationSeconds":1,"fps":25,"cameras":[],"microphones":[{"file":"a.wav"}]}"#;
        std::fs::write(dir.path().join(bridge_platform::PACK_FILE), pack).expect("pack");
        let mut with = files(false, false);
        with.simulation = Some(Arc::new(SimulatedStudio::load(dir.path()).expect("pack")));
        let features = advertised_with(&["moonbase-bridge", "--simulate-output"], with);
        let has = |name: &str| features.iter().any(|feature| feature == name);
        assert!(has(FEATURE_AUDIO_MIX) && has(FEATURE_DIRECTOR), "{features:?}");
        // These need the sound system itself.
        assert_eq!(has(FEATURE_AUDIO_MONITOR), capture_support().audio);
        assert_eq!(has(FEATURE_SYSTEM_AUDIO), capture_support().audio);
    }

    /// 48 kHz mono, no samples.
    fn wav_of_silence() -> Vec<u8> {
        let mut file = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        file.extend(48_000_u32.to_le_bytes());
        file.extend(96_000_u32.to_le_bytes());
        file.extend(b"\x02\0\x10\0data\0\0\0\0");
        file
    }

    #[test]
    fn director_is_announced_with_audio_mix_only() {
        assert!(director_announced(true));
        assert!(!director_announced(false));
        let audio = capture_support().audio;
        let features = advertised(&["moonbase-bridge", "--simulate-output"]);
        assert_eq!(features.iter().any(|name| name == FEATURE_DIRECTOR), audio);
        assert_eq!(
            features.iter().any(|name| name == FEATURE_DIRECTOR),
            features.iter().any(|name| name == FEATURE_AUDIO_MIX)
        );
        let pattern = advertised(&["moonbase-bridge", "--simulate-output", "--test-pattern"]);
        assert!(!pattern.iter().any(|name| name == FEATURE_DIRECTOR));
    }

    #[test]
    fn nothing_audio_is_advertised_for_a_test_pattern() {
        let features = advertised(&["moonbase-bridge", "--simulate-output", "--test-pattern"]);
        assert!(
            !features
                .iter()
                .any(|name| name == FEATURE_SYSTEM_AUDIO || name == FEATURE_AUDIO_MIX || name == FEATURE_DIRECTOR)
        );
    }

    #[test]
    fn overlay_sounds_need_the_mix_the_asset_store_and_ffmpeg() {
        for announce in [false, true] {
            for assets in [false, true] {
                for decoder in [false, true] {
                    assert_eq!(
                        overlay_announced(announce, assets, decoder),
                        announce && assets && decoder,
                        "announce {announce}, assets {assets}, decoder {decoder}"
                    );
                }
            }
        }
    }

    #[test]
    fn overlay_sounds_are_advertised_only_when_all_three_are_there() {
        let simulate = ["moonbase-bridge", "--simulate-output"];
        let has = |features: &[String]| features.iter().any(|name| name == FEATURE_OVERLAY_SOUNDS);
        for (ffmpeg, assets) in [(false, false), (true, false), (false, true), (true, true)] {
            let features = advertised_with(&simulate, files(ffmpeg, assets));
            assert_eq!(
                has(&features),
                capture_support().audio && ffmpeg && assets,
                "ffmpeg {ffmpeg}, assets {assets}"
            );
        }
        let features = advertised_with(
            &["moonbase-bridge", "--simulate-output", "--test-pattern"],
            files(true, true),
        );
        assert!(!has(&features), "a test pattern carries no mix");
    }

    #[test]
    fn media_control_needs_the_manager_the_asset_store_and_ffmpeg_but_not_the_mix() {
        for (manager, assets, decoder) in [
            (true, true, true),
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            assert_eq!(
                film_control_announced(manager, assets, decoder),
                manager && assets && decoder,
                "{manager} {assets} {decoder}"
            );
        }
    }

    #[test]
    fn visual_audio_is_advertised_only_with_a_renderer_the_asset_store_and_ffmpeg() {
        let has = |features: &[String]| features.iter().any(|name| name == FEATURE_VISUAL_AUDIO);
        // `advertised_with` has no renderer, so a simulated output carries the mix but not this.
        for (ffmpeg, assets) in [(false, false), (true, false), (false, true), (true, true)] {
            let features = advertised_with(&["moonbase-bridge", "--simulate-output"], files(ffmpeg, assets));
            assert!(!has(&features), "no renderer: ffmpeg {ffmpeg}, assets {assets}");
        }
        // With a renderer, the other three decide.
        for (ffmpeg, assets) in [(false, false), (true, false), (false, true), (true, true)] {
            let cli = Cli::try_parse_from(["moonbase-bridge", "--simulate-output"]).unwrap();
            let mut features = Vec::new();
            let _audio = AudioSetup::new(&cli, true, &mut features, files(ffmpeg, assets));
            assert_eq!(
                has(&features),
                capture_support().audio && ffmpeg && assets,
                "ffmpeg {ffmpeg}, assets {assets}"
            );
        }
        let cli = Cli::try_parse_from(["moonbase-bridge", "--simulate-output", "--test-pattern"]).unwrap();
        let mut features = Vec::new();
        let _audio = AudioSetup::new(&cli, true, &mut features, files(true, true));
        assert!(!has(&features), "a test pattern carries no mix");
    }

    struct NoFetch;

    impl bridge_modules::Fetcher for NoFetch {
        fn fetch(
            &self,
            url: &str,
            _max_bytes: u64,
            _sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
        ) -> Result<(), bridge_modules::FetchError> {
            Err(bridge_modules::FetchError::Refused(url.to_owned()))
        }
    }

    #[test]
    fn director_modules_is_announced_only_on_supported_platforms() {
        let dir = tempfile::tempdir().unwrap();
        let no_fetch: Arc<dyn bridge_modules::Fetcher> = Arc::new(NoFetch);
        let (installers, versions) = open_modules_with(&dir.path().join("modules"), &no_fetch);
        assert_eq!(
            versions.is_some(),
            cfg!(all(target_os = "linux", target_arch = "x86_64"))
        );
        // The only package left is the engine of web pages, and only Linux x86-64 has it.
        assert_eq!(
            !installers.is_empty(),
            cfg!(all(target_os = "linux", target_arch = "x86_64"))
        );

        // A file where the folder should be: the packages are off.
        let file = dir.path().join("not-a-folder");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(open_modules_with(&file, &no_fetch).0.len(), 0);
    }

    /// Where keys can be registered this starts the hotkey thread; it registers nothing.
    #[test]
    fn global_hotkeys_is_announced_where_keys_can_be_registered_and_not_with_no_hotkeys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hotkeys.json");
        let open = |extra: &[&str]| {
            let base = ["moonbase-bridge", "--hotkeys-file", file.to_str().unwrap()];
            let cli = Cli::try_parse_from(base.iter().chain(extra)).unwrap();
            let mut features = Vec::new();
            let setup = open_hotkeys(&cli, &mut features).unwrap();
            (setup.is_some(), features)
        };
        let (started, features) = open(&[]);
        // Linux can where the desktop has the portal: not in CI, but on a developer's computer.
        let can = bridge_platform::can_register_hotkeys();
        assert_eq!(started, can);
        assert_eq!(features.iter().any(|f| f == FEATURE_GLOBAL_HOTKEYS), can);
        assert_eq!(open(&["--no-hotkeys"]), (false, Vec::new()));
    }

    #[test]
    fn the_feature_follows_the_installer() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("modules");
        let cli = Cli::try_parse_from(["moonbase-bridge", "--modules-dir", modules.to_str().unwrap()]).unwrap();
        let mut features = Vec::new();
        let setup = modules_setup(&cli).unwrap();
        setup.announce(&mut features);
        assert_eq!(setup.dir, modules);
        let announced = features.iter().any(|f| f == FEATURE_DIRECTOR_MODULES);
        assert_eq!(announced, !setup.installers.is_empty());
        assert_eq!(announced, cfg!(all(target_os = "linux", target_arch = "x86_64")));
    }
}
