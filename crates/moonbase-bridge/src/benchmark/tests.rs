use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use bridge_contract::{Empty, RequestId};

use super::*;

/// What every tab was told, and how many tabs there are.
#[derive(Default)]
struct FakeEvents {
    frames: Mutex<Vec<BenchmarkStatePayload>>,
    gone: AtomicUsize,
}

impl FakeEvents {
    fn new(clients: usize) -> Arc<Self> {
        let events = Self::default();
        events.gone.store(clients, Ordering::SeqCst);
        Arc::new(events)
    }

    fn states(&self) -> Vec<BenchmarkStatePayload> {
        lock(&self.frames).clone()
    }

    fn last(&self) -> BenchmarkStatePayload {
        self.states().pop().expect("a state")
    }

    fn set_clients(&self, clients: usize) {
        self.gone.store(clients, Ordering::SeqCst);
    }
}

impl Events for FakeEvents {
    fn publish(&self, frame: &ServerFrame) {
        if let ServerFrame::BenchmarkState { payload } = frame {
            lock(&self.frames).push(payload.clone());
        }
    }

    fn clients(&self) -> usize {
        self.gone.load(Ordering::SeqCst)
    }
}

/// How the fake answers a step.
type Answers<K> = Mutex<HashMap<K, Result<f64, StepError>>>;

#[derive(Default)]
struct FakeInner {
    log: Mutex<Vec<String>>,
    /// Steps that run now: what a live `ffmpeg` or a GPU job would be.
    live: AtomicUsize,
    /// Rings of pictures alive, and the most there were together.
    rings: AtomicUsize,
    most_rings: AtomicUsize,
    ring: Mutex<Option<(u32, u32)>>,
    renders: Answers<u32>,
    encodes: Answers<(String, u32)>,
    /// How long each step takes, in the time of the test.
    step: Mutex<Duration>,
    /// A step that never ends and never listens to `cancel`.
    stuck: AtomicUsize,
}

#[derive(Clone, Default)]
struct Fake(Arc<FakeInner>);

struct Live(Arc<FakeInner>);

impl Live {
    fn new(inner: &Arc<FakeInner>) -> Self {
        inner.live.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(inner))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Fake {
    fn log(&self) -> Vec<String> {
        lock(&self.0.log).clone()
    }

    fn live(&self) -> usize {
        self.0.live.load(Ordering::SeqCst)
    }

    fn rings(&self) -> usize {
        self.0.rings.load(Ordering::SeqCst)
    }

    fn most_rings(&self) -> usize {
        self.0.most_rings.load(Ordering::SeqCst)
    }

    fn step_takes(&self, time: Duration) {
        *lock(&self.0.step) = time;
    }

    fn render_gives(&self, height: u32, answer: Result<f64, StepError>) {
        lock(&self.0.renders).insert(height, answer);
    }

    fn encoder_gives(&self, id: &str, height: u32, answer: Result<f64, StepError>) {
        lock(&self.0.encodes).insert((id.to_owned(), height), answer);
    }

    /// One step: counted as live while it lasts, ended by `cancel`.
    async fn step<T>(
        inner: Arc<FakeInner>,
        mut cancel: watch::Receiver<bool>,
        work: impl FnOnce() -> Result<T, StepError>,
    ) -> Result<T, StepError> {
        let _live = Live::new(&inner);
        if inner.stuck.load(Ordering::SeqCst) > 0 {
            std::future::pending::<()>().await;
        }
        let time = *lock(&inner.step);
        tokio::select! {
            () = tokio::time::sleep(time) => work(),
            () = cancelled(&mut cancel) => Err(StepError::Cancelled),
        }
    }
}

impl Speeds for Fake {
    fn render(&self, size: (u32, u32), cancel: watch::Receiver<bool>) -> Step<Result<Rendered, StepError>> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            lock(&inner.log).push(format!("render {}x{}", size.0, size.1));
            let answer = lock(&inner.renders).get(&size.1).cloned().unwrap_or(Ok(300.0));
            Self::step(inner, cancel, || {
                answer.map(|fps| Rendered {
                    fps,
                    adapter: "Fake GPU".to_owned(),
                })
            })
            .await
        })
    }

    fn prepare(&self, size: (u32, u32), cancel: watch::Receiver<bool>) -> Step<Result<(), StepError>> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            lock(&inner.log).push(format!("prepare {}x{}", size.0, size.1));
            Self::step(Arc::clone(&inner), cancel, || {
                let alive = inner.rings.fetch_add(1, Ordering::SeqCst) + 1;
                inner.most_rings.fetch_max(alive, Ordering::SeqCst);
                *lock(&inner.ring) = Some(size);
                Ok(())
            })
            .await
        })
    }

    fn encode(&self, encoder: &str, bitrate_kbps: u32, cancel: watch::Receiver<bool>) -> Step<Result<f64, StepError>> {
        let inner = Arc::clone(&self.0);
        let encoder = encoder.to_owned();
        Box::pin(async move {
            let size = (*lock(&inner.ring)).expect("pictures were prepared");
            lock(&inner.log).push(format!("encode {encoder} {}x{} {bitrate_kbps}", size.0, size.1));
            let answer = lock(&inner.encodes)
                .get(&(encoder, size.1))
                .cloned()
                .unwrap_or(Ok(150.0));
            Self::step(inner, cancel, || answer).await
        })
    }

    fn release(&self) -> Step<()> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            lock(&inner.log).push("release".to_owned());
            if lock(&inner.ring).take().is_some() {
                inner.rings.fetch_sub(1, Ordering::SeqCst);
            }
        })
    }
}

fn encoder(id: &str, hardware: bool) -> EncoderInfo {
    EncoderInfo {
        id: id.to_owned(),
        name: id.to_owned(),
        hardware,
    }
}

struct Rig {
    events: Arc<FakeEvents>,
    fake: Fake,
    benchmark: Benchmark,
}

fn rig(encoders: &[(&str, bool)]) -> Rig {
    let events = FakeEvents::new(1);
    let fake = Fake::default();
    fake.step_takes(Duration::from_secs(1));
    let clock: Clock = Arc::new(|| "2026-12-16T15:00:00Z".to_owned());
    let benchmark = Benchmark::new(
        events.clone(),
        Arc::new(fake.clone()),
        encoders.iter().map(|(id, hardware)| encoder(id, *hardware)).collect(),
        clock,
    );
    Rig {
        events,
        fake,
        benchmark,
    }
}

fn two() -> Rig {
    rig(&[("h264_amf", true), ("libx264", false)])
}

impl Rig {
    /// Waits, in the time of the test, until the run is over. Returns what it ended with.
    async fn end(&self) -> BenchmarkStatePayload {
        for _ in 0..100_000 {
            let last = self.events.last();
            if last.state != BenchmarkState::Running {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the run did not end: {:?}", self.events.last());
    }

    async fn run(&self) -> BenchmarkStatePayload {
        self.benchmark.start(None).expect("starts");
        self.end().await
    }
}

fn result(state: &BenchmarkStatePayload) -> &BenchmarkResult {
    assert_eq!(state.state, BenchmarkState::Completed, "{state:?}");
    state.result.as_ref().expect("a result")
}

fn id() -> RequestId {
    RequestId("c-1".to_owned())
}

fn command(kind: &str) -> ClientFrame {
    let (id, payload) = (id(), Empty {});
    match kind {
        "start" => ClientFrame::BenchmarkStart { id, payload },
        "cancel" => ClientFrame::BenchmarkCancel { id, payload },
        "stream.start" => ClientFrame::StreamStart { id, payload },
        "stream.resume" => ClientFrame::StreamResume { id, payload },
        "recording.start" => ClientFrame::RecordingStart { id, payload },
        "stream.stop" => ClientFrame::StreamStop { id, payload },
        other => panic!("{other}"),
    }
}

fn reason(error: &ErrorPayload) -> Option<&str> {
    error.details.as_ref()?.get("reason")?.as_str()
}

#[tokio::test(start_paused = true)]
async fn the_runs_go_in_order_and_a_fast_encoder_goes_up_while_a_slow_one_goes_down() {
    let rig = two();
    rig.fake.encoder_gives("h264_amf", 1080, Ok(188.2));
    rig.fake.encoder_gives("h264_amf", 1440, Ok(96.4));
    rig.fake.encoder_gives("libx264", 1080, Ok(71.6));
    rig.fake.encoder_gives("libx264", 720, Ok(160.9));
    let end = rig.run().await;
    assert_eq!(
        rig.fake.log(),
        [
            "render 1920x1080",
            "render 2560x1440",
            "release",
            "prepare 1920x1080",
            "encode h264_amf 1920x1080 6000",
            "encode libx264 1920x1080 6000",
            "release",
            "prepare 2560x1440",
            "encode h264_amf 2560x1440 12000",
            "release",
            "prepare 1280x720",
            "encode libx264 1280x720 4500",
            "release",
            "release",
        ]
    );
    let result = result(&end);
    assert_eq!(result.adapter, "Fake GPU");
    assert_eq!(result.measured_at, "2026-12-16T15:00:00Z");
    let sizes = |samples: &[SpeedSample]| samples.iter().map(|s| (s.width, s.height)).collect::<Vec<_>>();
    assert_eq!(sizes(&result.render), [(1920, 1080), (2560, 1440)]);
    assert_eq!(result.encoders[0].id, "h264_amf");
    assert_eq!(sizes(&result.encoders[0].samples), [(1920, 1080), (2560, 1440)]);
    assert_eq!(result.encoders[1].id, "libx264");
    assert_eq!(sizes(&result.encoders[1].samples), [(1920, 1080), (1280, 720)]);
    assert!((result.encoders[1].samples[1].fps - 160.9).abs() < f64::EPSILON);
    assert_eq!(result.encoders[0].error, None);
}

#[tokio::test(start_paused = true)]
async fn ninety_frames_a_second_goes_up_and_just_under_goes_down() {
    for (fps, second) in [
        (89.9, "encode libx264 1280x720 4500"),
        (90.0, "encode libx264 2560x1440 12000"),
    ] {
        let rig = rig(&[("libx264", false)]);
        rig.fake.encoder_gives("libx264", 1080, Ok(fps));
        let end = rig.run().await;
        assert!(
            rig.fake.log().contains(&second.to_owned()),
            "{fps}: {:?}",
            rig.fake.log()
        );
        assert_eq!(result(&end).encoders[0].samples.len(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn every_step_is_announced_once_with_the_total_known_from_the_start() {
    use BenchmarkKind::{Encode, Render};
    let rig = two();
    rig.fake.encoder_gives("h264_amf", 1080, Ok(200.0));
    rig.fake.encoder_gives("libx264", 1080, Ok(50.0));
    rig.run().await;
    let steps: Vec<_> = rig
        .events
        .states()
        .into_iter()
        .filter(|state| state.state == BenchmarkState::Running)
        .map(|state| state.progress.expect("progress"))
        .collect();
    let summary: Vec<_> = steps
        .iter()
        .map(|step| {
            (
                step.index,
                step.total,
                step.kind,
                step.encoder.as_deref(),
                step.width,
                step.height,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (1, 6, Render, None, 1920, 1080),
            (2, 6, Render, None, 2560, 1440),
            (3, 6, Encode, Some("h264_amf"), 1920, 1080),
            (4, 6, Encode, Some("libx264"), 1920, 1080),
            (5, 6, Encode, Some("h264_amf"), 2560, 1440),
            (6, 6, Encode, Some("libx264"), 1280, 720),
        ]
    );
    let end = rig.events.last();
    assert_eq!((end.progress, end.reason), (None, None));
}

#[tokio::test(start_paused = true)]
async fn a_failing_encoder_gets_an_error_and_the_run_goes_on() {
    let rig = rig(&[("h264_nvenc", true), ("libx264", false)]);
    rig.fake.encoder_gives(
        "h264_nvenc",
        1080,
        Err(StepError::Failed(
            "[h264_nvenc @ 0x1] Cannot load nvcuda.dll".to_owned(),
        )),
    );
    let end = rig.run().await;
    let result = result(&end);
    assert_eq!(result.encoders[0].samples, []);
    assert_eq!(
        result.encoders[0].error.as_deref(),
        Some("[h264_nvenc @ 0x1] Cannot load nvcuda.dll")
    );
    assert_eq!(result.encoders[1].error, None);
    assert_eq!(result.encoders[1].samples.len(), 2);
    // The failed encoder has no second run, and the last step is still the total.
    let last = rig
        .events
        .states()
        .into_iter()
        .filter_map(|state| state.progress)
        .next_back()
        .expect("progress");
    assert_eq!((last.index, last.total), (6, 6));
    assert!(
        !rig.fake
            .log()
            .iter()
            .any(|line| line.starts_with("encode h264_nvenc 2560"))
    );
}

#[tokio::test(start_paused = true)]
async fn an_encoder_that_fails_at_the_second_size_keeps_its_first_sample_and_says_why() {
    let rig = rig(&[("libx264", false)]);
    rig.fake.encoder_gives("libx264", 1080, Ok(120.0));
    rig.fake.encoder_gives("libx264", 1440, Err(StepError::TimedOut));
    let end = rig.run().await;
    let result = result(&end);
    assert_eq!(result.encoders[0].samples.len(), 1);
    assert_eq!(result.encoders[0].error.as_deref(), Some("timed out"));
}

#[tokio::test(start_paused = true)]
async fn when_no_encoder_gives_a_number_the_run_fails() {
    let rig = two();
    for id in ["h264_amf", "libx264"] {
        rig.fake
            .encoder_gives(id, 1080, Err(StepError::Failed("no".to_owned())));
    }
    let end = rig.run().await;
    assert_eq!(
        (end.state, end.reason.as_deref(), end.result),
        (BenchmarkState::Failed, Some("encoders_failed"), None)
    );
}

#[tokio::test(start_paused = true)]
async fn when_the_renderer_gives_no_number_the_encoders_are_not_run() {
    let rig = two();
    rig.fake
        .render_gives(1080, Err(StepError::Failed("no device".to_owned())));
    rig.fake
        .render_gives(1440, Err(StepError::Failed("no device".to_owned())));
    let end = rig.run().await;
    assert_eq!(
        (end.state, end.reason.as_deref()),
        (BenchmarkState::Failed, Some("render_failed"))
    );
    assert!(
        !rig.fake
            .log()
            .iter()
            .any(|line| line.starts_with("encode") || line.starts_with("prepare"))
    );
}

#[tokio::test(start_paused = true)]
async fn one_renderer_size_is_enough() {
    let rig = two();
    rig.fake
        .render_gives(1440, Err(StepError::Failed("out of memory".to_owned())));
    let end = rig.run().await;
    assert_eq!(result(&end).render.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_start_is_refused_for_each_reason_and_nothing_is_sent() {
    let rig = two();
    for why in ["stream_active", "recording_active"] {
        let error = rig.benchmark.start(Some(why)).expect_err("refused");
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert_eq!(reason(&error), Some(why));
    }
    assert_eq!(rig.events.states(), []);
    rig.benchmark.start(None).expect("starts");
    let error = rig.benchmark.start(None).expect_err("a second one");
    assert_eq!(
        (error.code, reason(&error)),
        (ErrorCode::InvalidState, Some("benchmark_active"))
    );
    // The running one is still the only one.
    assert_eq!(rig.events.states().len(), 1);
    rig.end().await;
    rig.benchmark.start(None).expect("starts again, after the end");
    rig.end().await;
}

#[tokio::test(start_paused = true)]
async fn a_new_run_forgets_the_old_result() {
    let rig = two();
    result(&rig.run().await);
    rig.benchmark.start(None).expect("starts");
    let state = rig.events.last();
    assert_eq!((state.state, state.result), (BenchmarkState::Running, None));
    rig.end().await;
}

/// A running benchmark that is in the middle of a step.
async fn in_the_middle(rig: &Rig) {
    rig.fake.step_takes(Duration::from_secs(30));
    rig.benchmark.start(None).expect("starts");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.fake.live(), 1, "a step is running");
}

#[tokio::test(start_paused = true)]
async fn a_stream_or_a_recording_is_passed_on_only_after_the_child_is_gone() {
    for (kind, why) in [
        ("stream.start", "stream_started"),
        ("stream.resume", "stream_started"),
        ("recording.start", "recording_started"),
    ] {
        let rig = two();
        in_the_middle(&rig).await;
        let seen = Mutex::new(None);
        let asked = tokio::time::Instant::now();
        let answer = rig
            .benchmark
            .handle(
                command(kind),
                || None,
                |_| async {
                    *lock(&seen) = Some((rig.fake.live(), rig.events.last()));
                    Ok(())
                },
            )
            .await;
        assert_eq!(answer, Ok(()), "{kind}");
        let (live, last) = lock(&seen).take().expect("passed on");
        assert_eq!(
            live, 0,
            "{kind}: a child was still alive when the command was passed on"
        );
        assert_eq!(
            (last.state, last.reason.as_deref()),
            (BenchmarkState::Cancelled, Some(why)),
            "{kind}"
        );
        assert!(asked.elapsed() <= STOP_WAIT, "{kind}: {:?}", asked.elapsed());
        assert_eq!(rig.fake.rings(), 0, "{kind}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_invalid_start_still_gets_its_own_error() {
    for kind in ["stream.start", "recording.start"] {
        let rig = two();
        in_the_middle(&rig).await;
        let own = ErrorPayload {
            code: ErrorCode::StreamNotConfigured,
            message: "no destination".to_owned(),
            details: None,
        };
        let answer = rig
            .benchmark
            .handle(command(kind), || None, |_| std::future::ready(Err(own.clone())))
            .await;
        assert_eq!(answer, Err(own), "{kind}");
        assert_eq!(rig.events.last().state, BenchmarkState::Cancelled, "{kind}");
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_benchmark_a_command_is_passed_on_at_once_and_nothing_is_sent() {
    let rig = two();
    let before = tokio::time::Instant::now();
    for kind in ["stream.start", "stream.resume", "recording.start", "stream.stop"] {
        let answer = rig
            .benchmark
            .handle(command(kind), || None, |_| std::future::ready(Ok(())))
            .await;
        assert_eq!(answer, Ok(()));
    }
    assert_eq!(before.elapsed(), Duration::ZERO);
    assert_eq!(rig.events.states(), []);
}

#[tokio::test(start_paused = true)]
async fn other_commands_leave_a_running_benchmark_alone() {
    let rig = two();
    in_the_middle(&rig).await;
    let answer = rig
        .benchmark
        .handle(command("stream.stop"), || None, |_| std::future::ready(Ok(())))
        .await;
    assert_eq!(answer, Ok(()));
    assert_eq!(rig.events.last().state, BenchmarkState::Running);
    assert_eq!(rig.fake.live(), 1);
    rig.benchmark.stop("user").await;
}

#[tokio::test(start_paused = true)]
async fn benchmark_start_through_the_handler_reads_the_blocked_reason_only_for_itself() {
    let rig = two();
    let answer = rig
        .benchmark
        .handle(
            command("start"),
            || Some("recording_active"),
            |_| std::future::ready(Ok(())),
        )
        .await;
    assert_eq!(reason(&answer.expect_err("refused")), Some("recording_active"));
    let answer = rig
        .benchmark
        .handle(
            command("stream.stop"),
            || panic!("not asked"),
            |_| std::future::ready(Ok(())),
        )
        .await;
    assert_eq!(answer, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn cancel_ends_the_run_with_nothing_left_behind_and_a_second_cancel_is_an_ack() {
    let rig = two();
    in_the_middle(&rig).await;
    let answer = rig
        .benchmark
        .handle(command("cancel"), || None, |_| std::future::ready(Ok(())))
        .await;
    assert_eq!(answer, Ok(()));
    let last = rig.events.last();
    assert_eq!(
        (last.state, last.reason.as_deref(), last.result),
        (BenchmarkState::Cancelled, Some("user"), None)
    );
    assert_eq!((rig.fake.live(), rig.fake.rings()), (0, 0));
    assert_eq!(rig.fake.log().last().map(String::as_str), Some("release"));
    let count = rig.events.states().len();
    let answer = rig
        .benchmark
        .handle(command("cancel"), || None, |_| std::future::ready(Ok(())))
        .await;
    assert_eq!(answer, Ok(()));
    assert_eq!(rig.events.states().len(), count, "no event for a cancel without a run");
}

#[tokio::test(start_paused = true)]
async fn the_last_tab_leaving_ends_the_run_and_a_quick_return_does_not() {
    let rig = two();
    in_the_middle(&rig).await;
    rig.events.set_clients(0);
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.events.set_clients(1);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        rig.events.last().state,
        BenchmarkState::Running,
        "a tab came back in time"
    );
    rig.events.set_clients(0);
    tokio::time::sleep(NO_CLIENTS_GRACE + Duration::from_secs(1)).await;
    let last = rig.events.last();
    assert_eq!(
        (last.state, last.reason.as_deref()),
        (BenchmarkState::Cancelled, Some("no_clients"))
    );
    assert_eq!((rig.fake.live(), rig.fake.rings()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_run_over_sixty_seconds_fails_and_leaves_nothing() {
    let rig = two();
    rig.fake.step_takes(Duration::from_secs(15));
    let end = rig.run().await;
    assert_eq!(
        (end.state, end.reason.as_deref(), end.result),
        (BenchmarkState::Failed, Some("timed_out"), None)
    );
    assert_eq!((rig.fake.live(), rig.fake.rings()), (0, 0));
    // And it is not the time of the steps that decides: fast steps finish.
    let quick = two();
    quick.fake.step_takes(Duration::from_secs(2));
    result(&quick.run().await);
}

#[tokio::test(start_paused = true)]
async fn a_tab_that_connects_later_gets_the_newest_state() {
    let rig = two();
    rig.benchmark.repeat();
    assert_eq!(rig.events.last(), state_only(BenchmarkState::Idle));
    in_the_middle(&rig).await;
    rig.benchmark.repeat();
    let last = rig.events.last();
    assert_eq!(last.state, BenchmarkState::Running);
    assert!(last.progress.is_some());
    rig.benchmark.stop("user").await;
    rig.benchmark.repeat();
    assert_eq!(rig.events.last().state, BenchmarkState::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn the_result_is_repeated_after_the_run() {
    let rig = two();
    let end = rig.run().await;
    let count = rig.events.states().len();
    rig.benchmark.repeat();
    assert_eq!(rig.events.states().len(), count + 1);
    assert_eq!(rig.events.last(), end);
}

#[tokio::test(start_paused = true)]
async fn only_one_ring_of_pictures_lives_at_a_time_and_none_is_left() {
    let rig = two();
    rig.fake.encoder_gives("h264_amf", 1080, Ok(200.0));
    rig.run().await;
    assert_eq!(rig.fake.most_rings(), 1);
    assert_eq!(rig.fake.rings(), 0);
    let cancelled = two();
    in_the_middle(&cancelled).await;
    cancelled.benchmark.stop("user").await;
    assert_eq!(cancelled.fake.rings(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_step_that_does_not_listen_is_dropped_after_the_wait_and_the_end_is_still_published() {
    let rig = two();
    rig.fake.0.stuck.store(1, Ordering::SeqCst);
    rig.benchmark.start(None).expect("starts");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let asked = tokio::time::Instant::now();
    rig.benchmark.stop("stream_started").await;
    assert!(
        asked.elapsed() <= STOP_WAIT + Duration::from_millis(50),
        "{:?}",
        asked.elapsed()
    );
    let last = rig.events.last();
    assert_eq!(
        (last.state, last.reason.as_deref()),
        (BenchmarkState::Cancelled, Some("stream_started"))
    );
    assert_eq!(rig.fake.live(), 0, "dropping the run ended the step");
    // The next run works.
    rig.fake.0.stuck.store(0, Ordering::SeqCst);
    result(&rig.run().await);
}

#[test]
fn the_benchmark_is_advertised_only_with_ffmpeg_an_encoder_and_a_real_program_output() {
    assert!(announced(false, true, true, 1));
    assert!(!announced(true, true, true, 1), "simulated output");
    assert!(!announced(false, false, true, 1), "no renderer, or a test pattern");
    assert!(!announced(false, true, false, 1), "no ffmpeg");
    assert!(!announced(false, true, true, 0), "no encoder");
}

#[test]
fn a_run_has_two_steps_for_the_renderer_and_two_for_each_encoder_at_these_bitrates() {
    assert_eq!([total_steps(1), total_steps(2), total_steps(4)], [4, 6, 10]);
    assert_eq!(
        [
            bitrate_kbps((1280, 720)),
            bitrate_kbps((1920, 1080)),
            bitrate_kbps((2560, 1440))
        ],
        [4500, 6000, 12_000]
    );
}

#[test]
fn a_stream_or_a_recording_that_needs_the_encoder_blocks_a_start() {
    use RecordingState::{Error, Idle, Recording, Starting, Stopping};
    for session in [
        SessionState::Connected,
        SessionState::Initializing,
        SessionState::Ready,
        SessionState::Running,
        SessionState::Stopping,
        SessionState::Error,
    ] {
        for recording in [Idle, Starting, Recording, Stopping, Error] {
            let want = if matches!(session, SessionState::Running | SessionState::Stopping) {
                Some("stream_active")
            } else if matches!(recording, Starting | Recording | Stopping) {
                Some("recording_active")
            } else {
                None
            };
            assert_eq!(busy(session, recording), want, "{session:?} {recording:?}");
        }
    }
}
