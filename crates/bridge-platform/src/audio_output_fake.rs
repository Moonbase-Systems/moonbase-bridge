//! A fake audio output: it pulls audio from its feed on a script, for tests and diagnostics.
//!
//! Its clock is the `now_ns` a test passes to [`FakeOutputs::pump`], so a test plays hours of
//! audio in milliseconds. Every open output records what it was given.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::audio_output::{AudioOutput, AudioOutputFactory, FeedBuilder, OutputFeed, OutputTarget};
use crate::live::{LiveError, LiveStatus};

/// The endpoint id of [`OutputTarget::Default`] in the fake, until a test moves it.
pub const FAKE_DEFAULT_ENDPOINT: &str = "fake-default";

/// How a fake output behaves.
#[derive(Debug, Clone)]
pub struct FakeOutputScript {
    /// Device rate in Hz.
    pub rate: u32,
    /// How much faster the device clock runs than the media clock, in parts per million.
    pub drift_ppm: f64,
    /// Length of one request in milliseconds.
    pub period_ms: u32,
    /// Makes every open fail with this error.
    pub open_error: Option<LiveError>,
    /// Keeps every frame for [`FakeOutputs::recorded`]. Off for runs of hours.
    pub record: bool,
}

impl Default for FakeOutputScript {
    /// 48 000 Hz, no drift, 10 ms, recording.
    fn default() -> Self {
        Self {
            rate: 48_000,
            drift_ppm: 0.0,
            period_ms: 10,
            open_error: None,
            record: true,
        }
    }
}

struct Running {
    id: usize,
    target: OutputTarget,
    feed: Box<dyn OutputFeed>,
    script: FakeOutputScript,
    status: Arc<Mutex<LiveStatus>>,
    start_ns: Option<u64>,
    periods: u64,
    buffer: Vec<f32>,
    recorded: Arc<Mutex<Vec<f32>>>,
}

#[derive(Default)]
struct Shared {
    scripts: Mutex<Vec<(OutputTarget, FakeOutputScript)>>,
    running: Mutex<Vec<Running>>,
    opened: Mutex<Vec<OutputTarget>>,
    /// What the output opened last was given.
    last: Mutex<Option<Arc<Mutex<Vec<f32>>>>>,
    next_id: AtomicUsize,
    closes: AtomicUsize,
    attempts: AtomicUsize,
    /// What `Default` is now. `None` is [`FAKE_DEFAULT_ENDPOINT`].
    default_endpoint: Mutex<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens fake outputs. Clones share one set of scripts and counters.
#[derive(Clone, Default)]
pub struct FakeOutputs {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for FakeOutputs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FakeOutputs").finish_non_exhaustive()
    }
}

impl FakeOutputs {
    /// Outputs that play only when a test calls [`FakeOutputs::pump`].
    pub fn manual() -> Self {
        Self::default()
    }

    /// The script `target` plays from now on. Targets without one use [`FakeOutputScript::default`].
    pub fn script(&self, target: OutputTarget, script: FakeOutputScript) {
        let mut scripts = lock(&self.shared.scripts);
        scripts.retain(|(known, _)| *known != target);
        scripts.push((target, script));
    }

    /// Pulls every request that is due at `now_ns` from every open output. Request `k` is due at
    /// `start + k * frames / (rate * (1 + ppm * 1e-6))`, where `start` is the first `now_ns` the
    /// output saw.
    pub fn pump(&self, now_ns: u64) {
        for output in lock(&self.shared.running).iter_mut() {
            output.pump(now_ns);
        }
    }

    /// The open outputs of `target` report `error`, as a device that went away does.
    pub fn fail(&self, target: &OutputTarget, error: &LiveError) {
        for output in lock(&self.shared.running).iter() {
            if output.target == *target {
                *lock(&output.status) = LiveStatus::Failed(error.clone());
            }
        }
    }

    /// The stereo frames the output opened last was given, unless its script says `record: false`.
    pub fn recorded(&self) -> Vec<f32> {
        lock(&self.shared.last)
            .as_ref()
            .map(|recorded| lock(recorded).clone())
            .unwrap_or_default()
    }

    /// The targets opened so far, in order. A failed open does not count.
    pub fn opens(&self) -> Vec<OutputTarget> {
        lock(&self.shared.opened).clone()
    }

    /// Opens tried so far, failed ones included.
    pub fn attempts(&self) -> usize {
        self.shared.attempts.load(Ordering::SeqCst)
    }

    /// Moves the system default: outputs opened on [`OutputTarget::Default`] from now on get `id`.
    pub fn set_default_endpoint(&self, id: &str) {
        *lock(&self.shared.default_endpoint) = Some(id.to_owned());
    }

    /// Outputs closed so far.
    pub fn closes(&self) -> usize {
        self.shared.closes.load(Ordering::SeqCst)
    }
}

impl Running {
    fn pump(&mut self, now_ns: u64) {
        let start = *self.start_ns.get_or_insert(now_ns);
        let rate = f64::from(self.script.rate);
        let device_rate = rate * (1.0 + self.script.drift_ppm * 1e-6);
        let frames = u64::from(self.script.rate / 1000 * self.script.period_ms);
        loop {
            #[expect(clippy::cast_precision_loss, reason = "frame counts stay far below 2^52")]
            let due = (self.periods * frames) as f64 / device_rate;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a positive duration"
            )]
            let due_ns = start + (due * 1e9).round() as u64;
            if due_ns > now_ns {
                return;
            }
            self.periods += 1;
            if *lock(&self.status) != LiveStatus::Live {
                continue;
            }
            self.buffer.clear();
            self.buffer.resize(usize::try_from(frames).unwrap_or(0) * 2, 0.0);
            self.feed.fill(&mut self.buffer, due_ns);
            if self.script.record {
                lock(&self.recorded).extend_from_slice(&self.buffer);
            }
        }
    }
}

struct FakeOutput {
    shared: Arc<Shared>,
    id: usize,
    endpoint: String,
    status: Arc<Mutex<LiveStatus>>,
}

impl AudioOutput for FakeOutput {
    fn status(&self) -> LiveStatus {
        lock(&self.status).clone()
    }

    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    fn padding_ms(&self) -> f64 {
        0.0
    }
}

impl Drop for FakeOutput {
    fn drop(&mut self) {
        lock(&self.shared.running).retain(|output| output.id != self.id);
        self.shared.closes.fetch_add(1, Ordering::SeqCst);
    }
}

impl AudioOutputFactory for FakeOutputs {
    fn open(&self, target: &OutputTarget, feed: FeedBuilder) -> Result<Box<dyn AudioOutput>, LiveError> {
        self.shared.attempts.fetch_add(1, Ordering::SeqCst);
        let script = lock(&self.shared.scripts)
            .iter()
            .find(|(known, _)| known == target)
            .map(|(_, script)| script.clone())
            .unwrap_or_default();
        if let Some(error) = script.open_error.clone() {
            return Err(error);
        }
        let feed = feed(script.rate)?;
        let endpoint = match target {
            OutputTarget::Default => lock(&self.shared.default_endpoint)
                .clone()
                .unwrap_or_else(|| FAKE_DEFAULT_ENDPOINT.to_owned()),
            OutputTarget::Endpoint(id) => id.clone(),
        };
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        let status = Arc::new(Mutex::new(LiveStatus::Live));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        lock(&self.shared.running).push(Running {
            id,
            target: target.clone(),
            feed,
            script,
            status: Arc::clone(&status),
            start_ns: None,
            periods: 0,
            buffer: Vec::new(),
            recorded: Arc::clone(&recorded),
        });
        *lock(&self.shared.last) = Some(recorded);
        lock(&self.shared.opened).push(target.clone());
        Ok(Box::new(FakeOutput {
            shared: Arc::clone(&self.shared),
            id,
            endpoint,
            status,
        }))
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::source_error_code;

    use super::*;

    /// A feed that counts the frames it is asked for and plays a constant.
    struct Counting(Arc<AtomicUsize>);

    impl OutputFeed for Counting {
        fn fill(&mut self, out: &mut [f32], _: u64) {
            self.0.fetch_add(out.len() / 2, Ordering::SeqCst);
            out.fill(0.25);
        }
    }

    fn open(fake: &FakeOutputs, target: &OutputTarget) -> (Box<dyn AudioOutput>, Arc<AtomicUsize>) {
        let frames = Arc::new(AtomicUsize::new(0));
        let feed = Arc::clone(&frames);
        let output = fake
            .open(target, Box::new(move |_| Ok(Box::new(Counting(feed)))))
            .expect("opens");
        (output, frames)
    }

    #[test]
    fn plus_200_ppm_pulls_200_ppm_more_frames() {
        let fake = FakeOutputs::manual();
        fake.script(
            OutputTarget::Default,
            FakeOutputScript {
                drift_ppm: 200.0,
                ..FakeOutputScript::default()
            },
        );
        let (_output, frames) = open(&fake, &OutputTarget::Default);
        for step in 0..=1_000_u64 {
            fake.pump(step * 10_000_000);
        }
        let pulled = frames.load(Ordering::SeqCst);
        assert!(pulled.abs_diff(480_096) <= 480, "{pulled} frames in 10 s");
    }

    #[test]
    fn the_default_and_a_named_endpoint_have_their_ids() {
        let fake = FakeOutputs::manual();
        let (default, _) = open(&fake, &OutputTarget::Default);
        let (named, _) = open(&fake, &OutputTarget::Endpoint("speakers-1".to_owned()));
        assert_eq!(default.endpoint(), FAKE_DEFAULT_ENDPOINT);
        assert_eq!(named.endpoint(), "speakers-1");
        assert_eq!(
            fake.opens(),
            [OutputTarget::Default, OutputTarget::Endpoint("speakers-1".to_owned())]
        );
    }

    #[test]
    fn dropping_an_output_closes_it_and_stops_the_pulls() {
        let fake = FakeOutputs::manual();
        let (output, frames) = open(&fake, &OutputTarget::Default);
        fake.pump(0);
        fake.pump(100_000_000);
        let before = frames.load(Ordering::SeqCst);
        assert!(before > 0);
        drop(output);
        assert_eq!(fake.closes(), 1);
        fake.pump(1_000_000_000);
        assert_eq!(frames.load(Ordering::SeqCst), before);
    }

    #[test]
    fn a_failed_output_reports_it_and_is_not_pulled() {
        let fake = FakeOutputs::manual();
        let (output, frames) = open(&fake, &OutputTarget::Default);
        let error = LiveError {
            code: source_error_code::DEVICE_LOST,
            message: "gone".to_owned(),
        };
        fake.fail(&OutputTarget::Default, &error);
        assert_eq!(output.status(), LiveStatus::Failed(error));
        fake.pump(0);
        fake.pump(100_000_000);
        assert_eq!(frames.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_open_error_and_a_feed_error_fail_the_open() {
        let fake = FakeOutputs::manual();
        let error = LiveError {
            code: source_error_code::DEVICE_BUSY,
            message: "busy".to_owned(),
        };
        let target = OutputTarget::Endpoint("busy".to_owned());
        fake.script(
            target.clone(),
            FakeOutputScript {
                open_error: Some(error.clone()),
                ..FakeOutputScript::default()
            },
        );
        let Err(got) = fake.open(&target, Box::new(|_| unreachable!("no device"))) else {
            panic!("opened");
        };
        assert_eq!(got, error);
        let feed_error = error.clone();
        let Err(got) = fake.open(&OutputTarget::Default, Box::new(move |_| Err(feed_error))) else {
            panic!("opened");
        };
        assert_eq!(got, error);
        assert!(fake.opens().is_empty());
    }

    #[test]
    fn what_the_feed_gave_is_recorded() {
        let fake = FakeOutputs::manual();
        let (_output, _) = open(&fake, &OutputTarget::Default);
        fake.pump(0);
        fake.pump(20_000_000);
        let recorded = fake.recorded();
        assert_eq!(recorded.len(), 3 * 480 * 2);
        assert!(recorded.iter().all(|&sample| (sample - 0.25).abs() < f32::EPSILON));
    }
}
