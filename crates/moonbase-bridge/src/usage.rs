//! Who needs the sources of the loaded project. Nobody means that the screen, the cameras and the
//! microphones close: Bridge runs for days in the background, and a capture nobody uses shows in the
//! system, keeps a camera's light on and takes the camera from other programs.
//!
//! - On air (a stream, also a paused one, or a recording): everything stays open.
//! - A Studio is connected: the microphones stay open for the meters and the monitor, and the
//!   cameras for the automatic director. Program's pictures stay only while a preview is open, which
//!   the renderer decides itself.
//! - Neither, for [`HOLD`]: everything is let go. The sessions close after their linger time.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bridge_contract::{RecordingState, SessionState};
use bridge_render::FrameBus;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::stats;

/// How long a lost connection counts as a connected Studio: a page that reloads comes back.
const HOLD: Duration = Duration::from_secs(2);

/// How often the connections are counted. A stream or a recording that starts is seen at once.
const POLL: Duration = Duration::from_millis(250);

/// What the usage is read from.
pub(crate) struct Inputs {
    pub(crate) session: watch::Receiver<SessionState>,
    pub(crate) recording: watch::Receiver<RecordingState>,
    /// Connected Studio tabs.
    pub(crate) clients: Arc<dyn Fn() -> usize + Send + Sync>,
    /// The bus of the renderer, which holds Program's sources.
    pub(crate) bus: Option<FrameBus>,
    /// Set while a stream or a recording runs, for the updates of the browser engine.
    pub(crate) on_air: Arc<AtomicBool>,
}

/// Decides whether anybody needs the sources.
#[derive(Debug, Default)]
struct Attendance {
    alone_since: Option<Instant>,
}

impl Attendance {
    fn step(&mut self, on_air: bool, clients: usize, now: Instant) -> bool {
        if on_air || clients > 0 {
            self.alone_since = None;
            return true;
        }
        let since = *self.alone_since.get_or_insert(now);
        now.saturating_duration_since(since) < HOLD
    }
}

/// Starts following the usage. The receiver says whether the project is attended; it tells `bus`
/// itself to keep the sources of Program while something is on air.
pub(crate) fn spawn(inputs: Inputs) -> watch::Receiver<bool> {
    let (sender, attended) = watch::channel(true);
    tokio::spawn(run(inputs, sender));
    attended
}

async fn run(inputs: Inputs, attended: watch::Sender<bool>) {
    let Inputs {
        mut session,
        mut recording,
        clients,
        bus,
        on_air: flag,
    } = inputs;
    let mut attendance = Attendance::default();
    let mut was_on_air = false;
    loop {
        let on_air = stats::wanted(*session.borrow_and_update(), Some(*recording.borrow_and_update()));
        if on_air != was_on_air {
            was_on_air = on_air;
            flag.store(on_air, Ordering::Relaxed);
            if let Some(bus) = &bus {
                bus.keep_sources(on_air);
            }
        }
        let now = attendance.step(on_air, clients(), Instant::now());
        attended.send_if_modified(|before| std::mem::replace(before, now) != now);
        tokio::select! {
            changed = session.changed() => if changed.is_err() { return },
            changed = recording.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(POLL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_studio_or_an_output_attends_and_a_short_gap_does_not_count() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut attendance = Attendance::default();
        assert!(attendance.step(false, 1, at(0)));
        // A page that reloads.
        assert!(attendance.step(false, 0, at(100)));
        assert!(attendance.step(false, 0, at(2_000)));
        assert!(attendance.step(false, 1, at(2_050)));
        assert!(attendance.step(false, 0, at(3_000)));
        assert!(!attendance.step(false, 0, at(5_000)));
        assert!(!attendance.step(false, 0, at(60_000)));
        // A recording that a global hotkey starts, with no Studio.
        assert!(attendance.step(true, 0, at(60_100)));
        assert!(attendance.step(true, 0, at(3_600_000)));
        assert!(attendance.step(false, 0, at(3_600_100)));
        assert!(!attendance.step(false, 0, at(3_602_100)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_usage_follows_the_stream_and_the_recording() {
        let (session, session_rx) = watch::channel(SessionState::Ready);
        let (recording, recording_rx) = watch::channel(RecordingState::Idle);
        let flag = Arc::new(AtomicBool::new(false));
        let mut attended = spawn(Inputs {
            session: session_rx,
            recording: recording_rx,
            clients: Arc::new(|| 0),
            bus: None,
            on_air: Arc::clone(&flag),
        });
        attended.wait_for(|attended| !attended).await.expect("alone");
        assert!(!flag.load(Ordering::Relaxed));
        // A paused stream keeps the session running.
        session.send_replace(SessionState::Running);
        attended.wait_for(|attended| *attended).await.expect("a stream");
        assert!(flag.load(Ordering::Relaxed));
        session.send_replace(SessionState::Ready);
        attended.wait_for(|attended| !attended).await.expect("alone again");
        assert!(!flag.load(Ordering::Relaxed));
        recording.send_replace(RecordingState::Starting);
        attended.wait_for(|attended| *attended).await.expect("a recording");
        assert!(flag.load(Ordering::Relaxed));
    }
}
