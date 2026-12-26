//! `FfmpegRecorder` against `fake-ffmpeg`: no real encoder, no network. The name of the recording
//! folder picks the scenario, as the last segment of an address does for a stream.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bridge_audio::{Mixer, MixerConfig, PcmBus};
use bridge_contract::{ErrorCode, ErrorPayload};
use bridge_encoder::{
    DiskLimits, FfmpegConfig, FfmpegOutput, FfmpegRecorder, LIBX264, RecorderConfig, ShutdownTrigger, Telemetry, info,
    shutdown_pair, spec,
};
use bridge_platform::{AudioManager, FakeAudioSessions, test_tone_key, test_tone_script};
use bridge_render::FrameBus;
use bridge_session::{
    Output, OutputCommand, OutputEvent, ProgramView, Recorder, RecorderCommand, RecorderEvent, RecorderReporter,
    RecordingSettings, Reporter, StreamSettings,
};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const GIB: u64 = 1 << 30;
const STAMP: &str = "20260101-120000";
const FILE: &str = "Show-20260101-120000.mkv";

fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))
}

fn settings() -> RecordingSettings {
    RecordingSettings {
        project_name: "Show".to_owned(),
        width: 320,
        height: 180,
        frame_rate: 30.0,
        encoder: "auto".to_owned(),
    }
}

/// A recorder, its reports, and the folder it writes to. The folder is named after the scenario.
struct Rec {
    recorder: FfmpegRecorder,
    reports: mpsc::UnboundedReceiver<RecorderEvent>,
    telemetry: watch::Receiver<Telemetry>,
    /// Free bytes the recorder last read from its folder's disk.
    free_seen: watch::Receiver<Option<u64>>,
    dir: PathBuf,
    /// Free bytes the recorder sees.
    free: Arc<AtomicU64>,
    _root: tempfile::TempDir,
}

fn recorder_config(dir: &Path, frames: &FrameBus, pcm: &PcmBus, free: &Arc<AtomicU64>) -> RecorderConfig {
    let free = Arc::clone(free);
    let mut config = RecorderConfig::new(
        fake(),
        vec![info(spec(LIBX264).expect("x264"))],
        frames.clone(),
        pcm.clone(),
        dir.to_path_buf(),
        Arc::new(|| STAMP.to_owned()),
    );
    config.free_space = Arc::new(move |_| Ok(free.load(Ordering::SeqCst)));
    config.disk_check = Duration::from_millis(50);
    config.start_timeout = Duration::from_millis(800);
    config.stop_grace = Duration::from_millis(500);
    config
}

impl Rec {
    fn new(scenario: &str) -> Self {
        Self::with(scenario, |_| {})
    }

    fn with(scenario: &str, tune: impl FnOnce(&mut RecorderConfig)) -> Self {
        Self::build(scenario, tune, None, &FrameBus::new(), &PcmBus::new())
    }

    fn build(
        scenario: &str,
        tune: impl FnOnce(&mut RecorderConfig),
        shutdown: Option<bridge_encoder::ShutdownSignal>,
        frames: &FrameBus,
        pcm: &PcmBus,
    ) -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join(scenario);
        let free = Arc::new(AtomicU64::new(100 * GIB));
        let mut config = recorder_config(&dir, frames, pcm, &free);
        tune(&mut config);
        let (reporter, reports) = RecorderReporter::channel();
        let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
        let free_seen = config.free.subscribe();
        let recorder = FfmpegRecorder::new(config, reporter, telemetry_tx, shutdown);
        Self {
            recorder,
            reports,
            telemetry,
            free_seen,
            dir,
            free,
            _root: root,
        }
    }

    fn command(&self, command: RecorderCommand) {
        self.recorder.command(command);
    }

    async fn next(&mut self) -> RecorderEvent {
        timeout(Duration::from_secs(6), self.reports.recv())
            .await
            .expect("a report in time")
            .expect("reporter alive")
    }

    async fn silent_for(&mut self, wait: Duration) {
        if let Ok(Some(event)) = timeout(wait, self.reports.recv()).await {
            panic!("unexpected report {event:?}");
        }
    }

    /// Start, `Opening` and `Started`. Returns the file name.
    async fn start(&mut self) -> String {
        self.command(RecorderCommand::Start(settings()));
        self.running().await
    }

    async fn running(&mut self) -> String {
        let RecorderEvent::Opening { folder, file } = self.next().await else {
            panic!("expected Opening");
        };
        assert_eq!(Path::new(&folder), self.dir);
        assert_eq!(self.next().await, RecorderEvent::Started);
        file
    }

    async fn failed(&mut self) -> String {
        match self.next().await {
            RecorderEvent::Failed(payload) => reason(&payload),
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    fn file(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.dir.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    async fn process_gone(&mut self) {
        timeout(Duration::from_secs(3), self.telemetry.wait_for(|t| t.pid.is_none()))
            .await
            .expect("ffmpeg ended")
            .expect("telemetry");
    }
}

fn reason(payload: &ErrorPayload) -> String {
    assert_eq!(payload.code, ErrorCode::RecordingFailed, "{payload:?}");
    payload.details.as_ref().expect("details")["reason"]
        .as_str()
        .expect("reason")
        .to_owned()
}

fn ends_with_trailer(bytes: &[u8]) -> bool {
    bytes.ends_with(b"TRAILER")
}

#[tokio::test]
async fn a_recording_makes_the_folder_the_file_and_finishes_it() {
    let mut rec = Rec::new("live");
    assert!(!rec.dir.exists());
    assert_eq!(rec.start().await, FILE);
    assert!(rec.dir.is_dir(), "the folder is made by the recording");
    assert!(rec.telemetry.borrow().pid.is_some());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(rec.file(FILE).len() > 1000, "the file grows");

    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert!(ends_with_trailer(&rec.file(FILE)), "the file was finished");
    rec.process_gone().await;
    rec.silent_for(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn a_name_that_exists_is_never_overwritten() {
    let mut rec = Rec::new("live");
    std::fs::create_dir_all(&rec.dir).expect("folder");
    std::fs::write(rec.dir.join(FILE), b"the user's own video").expect("file");
    assert_eq!(rec.start().await, "Show-20260101-120000-2.mkv");
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert_eq!(rec.file(FILE), b"the user's own video");
}

#[tokio::test]
async fn two_starts_in_one_second_make_two_files() {
    let mut rec = Rec::new("live");
    assert_eq!(rec.start().await, FILE);
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    let first = rec.file(FILE);
    assert_eq!(rec.start().await, "Show-20260101-120000-2.mkv");
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert_eq!(rec.file(FILE), first, "the first file is untouched");
    assert!(ends_with_trailer(&rec.file("Show-20260101-120000-2.mkv")));
}

/// A file that appears between the name check and the start of `ffmpeg`: `-n` refuses it and
/// `ffmpeg` exits with status 0. That is neither a start nor a clean end, the file stays, and the
/// recording goes on under the next name.
#[tokio::test]
async fn a_file_that_appears_after_the_name_check_is_left_alone() {
    let made = Arc::new(AtomicBool::new(false));
    let hook = Arc::clone(&made);
    let mut rec = Rec::with("live", move |config| {
        config.on_named = Some(Arc::new(move |path: &Path| {
            if !hook.swap(true, Ordering::SeqCst) {
                std::fs::write(path, b"").expect("foreign file");
            }
        }));
    });
    rec.command(RecorderCommand::Start(settings()));
    let RecorderEvent::Opening { file, .. } = rec.next().await else {
        panic!("expected Opening");
    };
    assert_eq!(file, FILE);
    // The refusal is not a start: the next report is another name, not `Started`.
    let RecorderEvent::Opening { file, .. } = rec.next().await else {
        panic!("the refusal must lead to another name, not to Started");
    };
    assert_eq!(file, "Show-20260101-120000-2.mkv");
    assert_eq!(rec.next().await, RecorderEvent::Started);
    assert!(rec.file(FILE).is_empty(), "the foreign file is still there, untouched");
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
}

#[tokio::test]
async fn when_every_name_is_taken_the_start_fails_and_nothing_is_deleted() {
    let mut rec = Rec::with("live", |config| {
        config.on_named = Some(Arc::new(|path: &Path| {
            std::fs::write(path, b"").expect("foreign file");
        }));
    });
    rec.command(RecorderCommand::Start(settings()));
    loop {
        match rec.next().await {
            RecorderEvent::Opening { .. } => {}
            RecorderEvent::Failed(payload) => {
                assert_eq!(reason(&payload), "file_exists");
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(rec.files().len(), 5, "{:?}", rec.files());
    assert!(rec.files().iter().all(|name| rec.file(name).is_empty()));
}

#[tokio::test]
async fn a_recording_that_never_writes_is_a_start_timeout_and_leaves_no_empty_file() {
    let mut rec = Rec::new("slow");
    rec.command(RecorderCommand::Start(settings()));
    assert!(matches!(rec.next().await, RecorderEvent::Opening { .. }));
    assert_eq!(rec.failed().await, "start_timeout");
    assert_eq!(
        rec.files(),
        Vec::<String>::new(),
        "the empty file of this run is removed"
    );
    rec.process_gone().await;
}

#[tokio::test]
async fn ffmpeg_that_reports_data_without_a_file_never_starts() {
    let mut rec = Rec::new("nofile");
    rec.command(RecorderCommand::Start(settings()));
    assert!(matches!(rec.next().await, RecorderEvent::Opening { .. }));
    assert_eq!(rec.failed().await, "write_failed");
    rec.process_gone().await;
}

#[tokio::test]
async fn a_clean_exit_with_the_file_gone_is_not_a_finished_recording() {
    let mut rec = Rec::new("lostfile");
    rec.start().await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.failed().await, "not_finalized");
}

#[tokio::test]
async fn ffmpeg_that_does_not_finish_in_time_is_killed_and_the_file_is_not_finalized() {
    let mut rec = Rec::new("stuck");
    rec.start().await;
    let stopping = std::time::Instant::now();
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.failed().await, "not_finalized");
    assert!(
        stopping.elapsed() >= Duration::from_millis(450),
        "it waited for the grace period"
    );
    rec.process_gone().await;
}

/// The file stops growing while `ffmpeg` goes on printing progress and taking frames.
#[tokio::test]
async fn a_file_that_stops_growing_ends_the_recording_with_write_failed() {
    let mut rec = Rec::with("frozen", |config| config.stall_timeout = Duration::from_millis(600));
    rec.start().await;
    let stalled = std::time::Instant::now();
    assert_eq!(rec.failed().await, "write_failed");
    assert!(
        stalled.elapsed() >= Duration::from_millis(600),
        "it waited for the limit"
    );
    rec.process_gone().await;
    rec.silent_for(Duration::from_millis(300)).await;
}

/// `ffmpeg` prints nothing and ignores the request to finish: the grace period runs first.
#[tokio::test]
async fn a_silent_ffmpeg_is_ended_after_the_grace_period() {
    let mut rec = Rec::with("silent", |config| config.stall_timeout = Duration::from_millis(600));
    rec.start().await;
    let stalled = std::time::Instant::now();
    assert_eq!(rec.failed().await, "write_failed");
    assert!(
        stalled.elapsed() >= Duration::from_millis(600 + 450),
        "the stall limit and then the grace period"
    );
    rec.process_gone().await;
}

/// A file that grows all the time never counts as stalled, however long it runs.
#[tokio::test]
async fn a_growing_file_stays_quiet_for_three_times_the_limit() {
    let mut rec = Rec::with("live", |config| config.stall_timeout = Duration::from_millis(500));
    rec.start().await;
    rec.silent_for(Duration::from_millis(1500)).await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
}

/// Nothing of a stalled run is kept: the next recording is judged on its own.
#[tokio::test]
async fn a_new_start_after_a_stall_records_and_is_not_judged_by_the_old_run() {
    let mut rec = Rec::with("frozen", |config| config.stall_timeout = Duration::from_millis(500));
    rec.start().await;
    assert_eq!(rec.failed().await, "write_failed");
    rec.process_gone().await;

    let mut next = settings();
    next.project_name = "ok".to_owned();
    rec.command(RecorderCommand::Start(next));
    rec.running().await;
    rec.silent_for(Duration::from_millis(1200)).await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
}

/// The free space the stats show is the one the injected disk reports, and it is gone with the
/// recording.
#[tokio::test]
async fn the_free_space_follows_the_disk_and_is_none_after_the_end() {
    let mut rec = Rec::new("live");
    assert_eq!(*rec.free_seen.borrow(), None, "nothing before a recording");
    rec.start().await;
    assert_eq!(*rec.free_seen.borrow(), Some(100 * GIB), "the value read at the start");
    rec.free.store(50 * GIB, Ordering::SeqCst);
    timeout(
        Duration::from_secs(2),
        rec.free_seen.wait_for(|free| *free == Some(50 * GIB)),
    )
    .await
    .expect("the next check shows it")
    .expect("watch");
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert_eq!(*rec.free_seen.borrow(), None, "no recording, no free space");
}

#[tokio::test]
async fn a_missing_ffmpeg_fails_the_start() {
    let mut rec = Rec::with("live", |config| config.ffmpeg = PathBuf::from("/nonexistent/ffmpeg"));
    rec.command(RecorderCommand::Start(settings()));
    assert!(matches!(rec.next().await, RecorderEvent::Opening { .. }));
    assert_eq!(rec.failed().await, "ffmpeg_missing");
}

#[tokio::test]
async fn ffmpeg_that_dies_on_a_full_disk_is_disk_full_and_keeps_the_file() {
    let mut rec = Rec::new("nospace");
    rec.start().await;
    assert_eq!(rec.failed().await, "disk_full");
    assert!(!rec.file(FILE).is_empty(), "what was written stays");
}

#[tokio::test]
async fn an_ffmpeg_that_drops_out_is_reported_once() {
    let mut rec = Rec::new("drop");
    rec.start().await;
    assert_eq!(rec.failed().await, "exited");
    rec.silent_for(Duration::from_millis(400)).await;
}

#[tokio::test]
async fn too_little_space_refuses_the_start_and_starts_no_process() {
    let mut rec = Rec::new("live");
    rec.free.store(GIB, Ordering::SeqCst);
    rec.command(RecorderCommand::Start(settings()));
    assert_eq!(rec.failed().await, "disk_low");
    assert_eq!(rec.files(), Vec::<String>::new());
    assert_eq!(rec.telemetry.borrow().pid, None);
}

/// The start limit is "less than": exactly 2 GiB starts, one byte less does not.
#[tokio::test]
async fn exactly_the_start_limit_is_enough() {
    let limits = DiskLimits::default();
    let mut rec = Rec::new("live");
    rec.free.store(limits.start - 1, Ordering::SeqCst);
    rec.command(RecorderCommand::Start(settings()));
    assert_eq!(rec.failed().await, "disk_low");

    rec.free.store(limits.start, Ordering::SeqCst);
    rec.command(RecorderCommand::Start(settings()));
    assert!(matches!(rec.next().await, RecorderEvent::Opening { .. }));
    // Below the warning level at the start: the session is told before `Started`.
    assert_eq!(rec.next().await, RecorderEvent::LowDisk(true));
    assert_eq!(rec.next().await, RecorderEvent::Started);
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
}

/// The warning, its end, and the clean stop.
#[tokio::test]
async fn low_space_warns_and_very_low_space_finishes_the_file() {
    let mut rec = Rec::new("live");
    rec.free.store(4 * GIB, Ordering::SeqCst);
    rec.command(RecorderCommand::Start(settings()));
    assert!(matches!(rec.next().await, RecorderEvent::Opening { .. }));
    assert_eq!(rec.next().await, RecorderEvent::LowDisk(true));
    assert_eq!(rec.next().await, RecorderEvent::Started);

    rec.free.store(5 * GIB, Ordering::SeqCst);
    assert_eq!(rec.next().await, RecorderEvent::LowDisk(false));
    rec.free.store(5 * GIB - 1, Ordering::SeqCst);
    assert_eq!(rec.next().await, RecorderEvent::LowDisk(true));
    rec.free.store(GIB, Ordering::SeqCst);
    rec.silent_for(Duration::from_millis(300)).await;

    rec.free.store(GIB - 1, Ordering::SeqCst);
    assert_eq!(rec.failed().await, "disk_low");
    assert!(ends_with_trailer(&rec.file(FILE)), "the file is complete");
    rec.process_gone().await;
}

/// The folder vanishes (an unplugged drive): the free-space call fails.
#[tokio::test]
async fn a_folder_that_vanishes_ends_the_recording() {
    let gone = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&gone);
    let mut rec = Rec::with("live", move |config| {
        config.free_space = Arc::new(move |_| {
            if flag.load(Ordering::SeqCst) {
                Err(io::Error::new(io::ErrorKind::NotFound, "the drive is gone"))
            } else {
                Ok(100 * GIB)
            }
        });
    });
    rec.start().await;
    gone.store(true, Ordering::SeqCst);
    assert_eq!(rec.failed().await, "folder_unavailable");
    rec.process_gone().await;
    rec.silent_for(Duration::from_millis(300)).await;
}

/// A drive that does not answer holds one helper thread. Stop works, and so does a new start.
// Two threads, so that a recorder which blocks one of them fails this test instead of freezing it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hung_drive_blocks_neither_a_stop_nor_the_runtime() {
    let hang = Arc::new(AtomicBool::new(false));
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    // The gate opens when the test ends, even by a failed assertion: the runtime waits for the
    // blocked thread when it is dropped.
    let _open = OpenOnDrop(Arc::clone(&release));
    // A recorder that waits on the drive freezes the timers too, so a watchdog opens the gate
    // later and lets the assertions fail.
    let watchdog = OpenOnDrop(Arc::clone(&release));
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        drop(watchdog);
    });
    let (flag, gate) = (Arc::clone(&hang), Arc::clone(&release));
    let mut rec = Rec::with("live", move |config| {
        config.free_space = Arc::new(move |_| {
            if flag.load(Ordering::SeqCst) {
                let (lock, condvar) = &*gate;
                let mut open = lock.lock().unwrap_or_else(PoisonError::into_inner);
                while !*open {
                    open = condvar.wait(open).unwrap_or_else(PoisonError::into_inner);
                }
            }
            Ok(100 * GIB)
        });
    });
    rec.start().await;
    hang.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(200)).await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert!(ends_with_trailer(&rec.file(FILE)));

    // The next start is blocked by the same hung call at its first step, and still stops at once.
    rec.command(RecorderCommand::Start(settings()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
}

struct OpenOnDrop(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.0;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        condvar.notify_all();
    }
}

#[tokio::test]
async fn stop_during_starting_ends_it_and_leaves_no_file() {
    let mut rec = Rec::with("slow", |config| config.start_timeout = Duration::from_secs(5));
    rec.command(RecorderCommand::Start(settings()));
    assert!(matches!(rec.next().await, RecorderEvent::Opening { .. }));
    tokio::time::sleep(Duration::from_millis(200)).await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert_eq!(rec.files(), Vec::<String>::new());
    rec.process_gone().await;
    rec.silent_for(Duration::from_millis(300)).await;
}

/// Stop right after a start, before the folder is even made.
#[tokio::test]
async fn stop_before_the_file_is_chosen_ends_it_and_the_late_report_is_ignored() {
    let mut rec = Rec::new("live");
    rec.command(RecorderCommand::Start(settings()));
    rec.command(RecorderCommand::Stop);
    // A start that was cancelled reports nothing but the stop.
    loop {
        match rec.next().await {
            RecorderEvent::Stopped => break,
            RecorderEvent::Opening { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    rec.silent_for(Duration::from_millis(500)).await;
    rec.process_gone().await;
}

#[tokio::test]
async fn a_restart_finishes_the_first_file_and_starts_a_second() {
    let mut rec = Rec::new("live");
    assert_eq!(rec.start().await, FILE);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let wide = RecordingSettings {
        width: 640,
        height: 360,
        ..settings()
    };
    rec.command(RecorderCommand::Restart(wide));
    assert_eq!(rec.running().await, "Show-20260101-120000-2.mkv");
    assert!(ends_with_trailer(&rec.file(FILE)), "the first file is finished");
    assert!(!ends_with_trailer(&rec.file("Show-20260101-120000-2.mkv")));
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert!(ends_with_trailer(&rec.file("Show-20260101-120000-2.mkv")));
    rec.silent_for(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn stop_during_a_restart_ends_in_stopped_and_leaves_nothing_running() {
    let mut rec = Rec::new("live");
    rec.start().await;
    rec.command(RecorderCommand::Restart(RecordingSettings {
        width: 640,
        height: 360,
        ..settings()
    }));
    rec.command(RecorderCommand::Stop);
    loop {
        match rec.next().await {
            RecorderEvent::Stopped => break,
            RecorderEvent::Opening { .. } | RecorderEvent::Started => {}
            other => panic!("{other:?}"),
        }
    }
    rec.silent_for(Duration::from_millis(500)).await;
    rec.process_gone().await;
    assert!(ends_with_trailer(&rec.file(FILE)));
    for name in rec.files() {
        let bytes = rec.file(&name);
        assert!(bytes.is_empty() || ends_with_trailer(&bytes), "{name} is unfinished");
    }
}

#[tokio::test]
async fn a_restart_whose_first_file_cannot_be_finished_does_not_go_on() {
    let mut rec = Rec::new("stuck");
    rec.start().await;
    rec.command(RecorderCommand::Restart(RecordingSettings {
        width: 640,
        height: 360,
        ..settings()
    }));
    assert_eq!(rec.failed().await, "not_finalized");
    rec.silent_for(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn shutdown_during_starting_stops_ffmpeg_and_reports_nothing() {
    let (trigger, signal) = shutdown_pair();
    let mut rec = Rec::build(
        "slow",
        |config| config.start_timeout = Duration::from_secs(5),
        Some(signal),
        &FrameBus::new(),
        &PcmBus::new(),
    );
    rec.command(RecorderCommand::Start(settings()));
    assert!(matches!(rec.next().await, RecorderEvent::Opening { .. }));
    shut_down(trigger).await;
    rec.process_gone().await;
    assert_eq!(rec.files(), Vec::<String>::new());
    rec.silent_for(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn shutdown_finishes_the_file() {
    let (trigger, signal) = shutdown_pair();
    let mut rec = Rec::build("live", |_| {}, Some(signal), &FrameBus::new(), &PcmBus::new());
    rec.start().await;
    shut_down(trigger).await;
    assert!(ends_with_trailer(&rec.file(FILE)));
    rec.process_gone().await;
}

async fn shut_down(trigger: ShutdownTrigger) {
    timeout(Duration::from_secs(5), trigger.shutdown(Duration::from_secs(3)))
        .await
        .expect("shutdown in time");
}

// The recorder and the stream side by side.

/// A mixer that plays the test tone into both buses.
async fn mixer(stream: &PcmBus, record: &PcmBus) -> Mixer {
    let fake = FakeAudioSessions::real_time();
    fake.script(test_tone_key(), test_tone_script());
    let sessions = AudioManager::spawn(Box::new(fake)).expect("sessions");
    let mixer = Mixer::spawn(MixerConfig {
        view: watch::channel(ProgramView::default()).1,
        live: watch::channel(bridge_session::LiveMix::default()).1,
        sessions: Arc::new(sessions),
        pcm: stream.clone(),
        record: Some(record.clone()),
        events: None,
        test_tone: Some(test_tone_key()),
        monitor: None,
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: None,
    })
    .expect("mixer");
    tokio::time::sleep(Duration::from_millis(300)).await;
    mixer
}

struct Stream {
    output: FfmpegOutput,
    reports: mpsc::UnboundedReceiver<OutputEvent>,
    telemetry: watch::Receiver<Telemetry>,
}

fn stream_settings(scenario: &str) -> StreamSettings {
    StreamSettings {
        width: 320,
        height: 180,
        frame_rate: 30.0,
        url: format!("rtmp://fake/{scenario}"),
        stream_key: "secret-key".to_owned(),
        encoder: "auto".to_owned(),
        video_bitrate_kbps: 4500,
        keyframe_interval_sec: 2.0,
        audio_bitrate_kbps: 160,
        sample_rate: 48_000,
        channels: 2,
    }
}

impl Stream {
    fn new(frames: &FrameBus, pcm: &PcmBus) -> Self {
        let mut config = FfmpegConfig::new(Some(fake()), vec![info(spec(LIBX264).expect("x264"))])
            .with_program(frames.clone())
            .with_audio(pcm.clone());
        config.connect_timeout = Duration::from_millis(800);
        config.stop_grace = Duration::from_millis(500);
        let (reporter, reports) = Reporter::channel();
        let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
        Self {
            output: FfmpegOutput::new(config, reporter, telemetry_tx, None),
            reports,
            telemetry,
        }
    }

    async fn go_live(&mut self, scenario: &str) {
        self.output.command(OutputCommand::Start(stream_settings(scenario)));
        let live = timeout(Duration::from_secs(5), self.reports.recv())
            .await
            .expect("in time");
        assert_eq!(live, Some(OutputEvent::Live));
    }

    async fn stop(&mut self) {
        self.output.command(OutputCommand::Stop);
        let stopped = timeout(Duration::from_secs(5), self.reports.recv())
            .await
            .expect("in time");
        assert_eq!(stopped, Some(OutputEvent::Stopped));
    }

    /// The stream's own counters. A recorder must never move them.
    fn counters(&self) -> (u64, u64, u64) {
        let telemetry = self.telemetry.borrow();
        let audio = telemetry.audio.expect("audio telemetry");
        (
            telemetry.skipped_frames.expect("skipped"),
            audio.filled_frames,
            audio.dropped_frames,
        )
    }
}

/// Both orders, with the stream live all the time or not.
#[tokio::test]
async fn recording_and_streaming_start_and_stop_in_either_order() {
    let (stream_pcm, record_pcm) = (PcmBus::new(), PcmBus::new());
    let _mixer = mixer(&stream_pcm, &record_pcm).await;
    let frames = FrameBus::new();
    let mut rec = Rec::build("live", |_| {}, None, &frames, &record_pcm);
    let mut stream = Stream::new(&frames, &stream_pcm);

    // Record first, then stream, then stop the recording while the stream goes on.
    rec.start().await;
    stream.go_live("live").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert!(stream.reports.try_recv().is_err(), "the stream did not notice");
    assert_eq!(stream.counters(), (0, 0, 0));

    // Record while live, three cycles: the stream stays up and its counters stay at 0.
    for cycle in 0..3 {
        rec.command(RecorderCommand::Start(settings()));
        rec.running().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        rec.command(RecorderCommand::Stop);
        assert_eq!(rec.next().await, RecorderEvent::Stopped, "cycle {cycle}");
        assert_eq!(stream.counters(), (0, 0, 0), "cycle {cycle}");
    }
    assert!(stream.reports.try_recv().is_err());

    // Stop the stream first, then record alone.
    stream.stop().await;
    rec.start().await;
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
}

/// The recorder reads slowly: only its own writer skips. The stream's counters stay at 0.
#[tokio::test]
async fn a_slow_recorder_does_not_touch_the_stream() {
    let (stream_pcm, record_pcm) = (PcmBus::new(), PcmBus::new());
    let _mixer = mixer(&stream_pcm, &record_pcm).await;
    let frames = FrameBus::new();
    let mut rec = Rec::build("slowread", |_| {}, None, &frames, &record_pcm);
    let mut stream = Stream::new(&frames, &stream_pcm);
    stream.go_live("live").await;
    rec.start().await;
    timeout(
        Duration::from_secs(4),
        rec.telemetry
            .wait_for(|t| t.skipped_frames.is_some_and(|skipped| skipped > 5)),
    )
    .await
    .expect("the recorder skipped ticks")
    .expect("telemetry");
    assert_eq!(stream.counters(), (0, 0, 0));
    assert!(stream.reports.try_recv().is_err());
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    stream.stop().await;
}

/// The stream fails: the recording does not notice.
#[tokio::test]
async fn a_failing_stream_does_not_end_the_recording() {
    let (stream_pcm, record_pcm) = (PcmBus::new(), PcmBus::new());
    let _mixer = mixer(&stream_pcm, &record_pcm).await;
    let frames = FrameBus::new();
    let mut rec = Rec::build("live", |_| {}, None, &frames, &record_pcm);
    let mut stream = Stream::new(&frames, &stream_pcm);
    rec.start().await;
    stream.output.command(OutputCommand::Start(stream_settings("drop")));
    assert_eq!(
        timeout(Duration::from_secs(5), stream.reports.recv())
            .await
            .expect("in time"),
        Some(OutputEvent::Live)
    );
    let failed = timeout(Duration::from_secs(5), stream.reports.recv())
        .await
        .expect("in time");
    assert!(matches!(failed, Some(OutputEvent::Failed(_))), "{failed:?}");
    rec.silent_for(Duration::from_millis(700)).await;
    assert!(rec.telemetry.borrow().pid.is_some(), "the recorder runs on");
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    assert!(ends_with_trailer(&rec.file(FILE)));
}

/// The recorder fails: the stream stays live.
#[tokio::test]
async fn a_failing_recorder_does_not_end_the_stream() {
    let (stream_pcm, record_pcm) = (PcmBus::new(), PcmBus::new());
    let _mixer = mixer(&stream_pcm, &record_pcm).await;
    let frames = FrameBus::new();
    let mut rec = Rec::build("drop", |_| {}, None, &frames, &record_pcm);
    let mut stream = Stream::new(&frames, &stream_pcm);
    stream.go_live("live").await;
    rec.start().await;
    assert_eq!(rec.failed().await, "exited");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(stream.reports.try_recv().is_err(), "the stream did not notice");
    assert!(stream.telemetry.borrow().pid.is_some());
    assert_eq!(stream.counters(), (0, 0, 0));
    stream.stop().await;
}

/// Each side has its own copy of the mix. If the recorder were given the stream's bus, one side
/// would be silent, and one subscription refused.
#[tokio::test]
async fn the_recorder_and_the_stream_each_get_the_sound() {
    let (stream_pcm, record_pcm) = (PcmBus::new(), PcmBus::new());
    let _mixer = mixer(&stream_pcm, &record_pcm).await;
    let frames = FrameBus::new();
    let mut rec = Rec::build("live", |_| {}, None, &frames, &record_pcm);
    let mut stream = Stream::new(&frames, &stream_pcm);
    stream.go_live("live").await;
    rec.start().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let queued = |telemetry: &watch::Receiver<Telemetry>| telemetry.borrow().audio.map(|audio| audio.queued_frames);
    // Both read the mix, so both have a reserve waiting in their bus.
    assert!(
        queued(&stream.telemetry).is_some_and(|frames| frames > 0),
        "{:?}",
        stream.telemetry.borrow()
    );
    assert!(
        queued(&rec.telemetry).is_some_and(|frames| frames > 0),
        "{:?}",
        rec.telemetry.borrow()
    );
    assert_eq!(stream.counters(), (0, 0, 0));
    assert!(
        rec.telemetry
            .borrow()
            .audio
            .is_some_and(|audio| audio.filled_frames == 0)
    );
    rec.command(RecorderCommand::Stop);
    assert_eq!(rec.next().await, RecorderEvent::Stopped);
    stream.stop().await;
}
