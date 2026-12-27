//! `recording.openFolder`: opens Bridge's own recording folder in the file manager.
//!
//! The command carries nothing, and nothing a client sends reaches the path. The folder is the one
//! the recorder writes to, given at start-up. Before anything is launched the folder is checked:
//! it must exist and be a folder, and it is never created here. The check and the launch run on a
//! helper thread that is waited for at most [`WAIT`], because commands run under one lock and a
//! hung drive must not hold it. A call that hangs keeps the state `Opening` until it returns, so
//! repeated requests cannot pile up threads. A repeat within [`REPEAT`] of a launch is answered
//! and opens nothing. The limit is Bridge's, shared by every client.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bridge_contract::{ErrorCode, ErrorPayload};
use serde_json::{Map, Value};
use tokio::time::Instant;

/// How long a request waits for the check and the launch.
const WAIT: Duration = Duration::from_secs(1);
/// A request this soon after a launch opens nothing.
const REPEAT: Duration = Duration::from_secs(2);

/// Starts the file manager on a folder that was already checked.
pub(crate) type Opener = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

#[derive(Debug, Clone, Copy)]
enum State {
    Free,
    /// A check or a launch is running, or hangs.
    Opening,
    /// A launch worked at this time.
    Opened(Instant),
}

/// The command and its state.
pub(crate) struct RecordingFolder {
    dir: PathBuf,
    opener: Opener,
    /// The code of a failure.
    code: ErrorCode,
    /// Which folder, for the messages.
    what: &'static str,
    state: Arc<Mutex<State>>,
    wait: Duration,
    repeat: Duration,
}

impl RecordingFolder {
    pub(crate) fn new(dir: PathBuf, opener: Opener) -> Self {
        Self {
            dir,
            opener,
            code: ErrorCode::RecordingFailed,
            what: "recording folder",
            state: Arc::new(Mutex::new(State::Free)),
            wait: WAIT,
            repeat: REPEAT,
        }
    }

    /// The same command for the directors folder (`director.plugins.openFolder`).
    pub(crate) fn directors(dir: PathBuf, opener: Opener) -> Self {
        Self {
            code: ErrorCode::Internal,
            what: "directors folder",
            ..Self::new(dir, opener)
        }
    }

    fn failed(&self, what_happened: &str) -> ErrorPayload {
        let mut details = Map::new();
        details.insert("reason".to_owned(), Value::from("folder_unavailable"));
        ErrorPayload {
            code: self.code,
            message: format!("the {} {what_happened}", self.what),
            details: Some(details),
        }
    }

    /// Opens the folder. `Ok` also when a launch just happened and nothing is opened again.
    pub(crate) async fn open(&self) -> Result<(), ErrorPayload> {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match *state {
                State::Opening => {
                    return Err(self.failed("did not answer; the last request is still waiting"));
                }
                State::Opened(at) if at.elapsed() < self.repeat => return Ok(()),
                State::Opened(_) | State::Free => *state = State::Opening,
            }
        }
        let (dir, opener, state) = (self.dir.clone(), Arc::clone(&self.opener), Arc::clone(&self.state));
        // The helper frees the state when it returns, however late: until then no other helper
        // starts.
        let work = tokio::task::spawn_blocking(move || {
            let result = check(&dir).and_then(|()| opener(&dir));
            *state.lock().unwrap_or_else(PoisonError::into_inner) = match result {
                Ok(()) => State::Opened(Instant::now()),
                Err(_) => State::Free,
            };
            result
        });
        match tokio::time::timeout(self.wait, work).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(cause))) => {
                tracing::warn!(%cause, folder = self.what, "cannot open the folder");
                Err(self.failed("does not exist yet or cannot be opened"))
            }
            Ok(Err(_)) => Err(self.failed("cannot be opened")),
            Err(_) => Err(self.failed("did not answer in time")),
        }
    }
}

/// The folder must exist and be a folder. It is never made here, and a file is never launched.
fn check(dir: &Path) -> io::Result<()> {
    if std::fs::metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::NotADirectory, "not a folder"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Fixture {
        folder: RecordingFolder,
        launches: Arc<Mutex<Vec<PathBuf>>>,
        _root: tempfile::TempDir,
        dir: PathBuf,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("Moonbase");
        std::fs::create_dir(&dir).expect("folder");
        let launches = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&launches);
        let opener: Opener = Arc::new(move |path| {
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(path.to_path_buf());
            Ok(())
        });
        Fixture {
            folder: RecordingFolder::new(dir.clone(), opener),
            launches,
            _root: root,
            dir,
        }
    }

    fn reason(payload: &ErrorPayload) -> String {
        assert_eq!(payload.code, ErrorCode::RecordingFailed);
        payload.details.as_ref().expect("details")["reason"]
            .as_str()
            .expect("reason")
            .to_owned()
    }

    impl Fixture {
        fn launched(&self) -> Vec<PathBuf> {
            self.launches.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }
    }

    #[tokio::test]
    async fn only_the_recording_folder_is_opened() {
        let fixture = fixture();
        fixture.folder.open().await.expect("opened");
        assert_eq!(fixture.launched(), std::slice::from_ref(&fixture.dir));
    }

    /// A client that names a folder in the payload gets Bridge's folder and nothing else: the
    /// frame is read, the payload dropped, and `open` takes no argument.
    #[tokio::test]
    async fn a_folder_named_in_the_payload_is_never_used() {
        let fixture = fixture();
        let frame = bridge_contract::parse_client_frame(
            br#"{"type":"recording.openFolder","id":"c-1","payload":{"folder":"C:/Windows","path":"/etc"}}"#,
        )
        .expect("the command is read");
        assert!(matches!(
            frame,
            bridge_contract::ClientFrame::RecordingOpenFolder { .. }
        ));
        fixture.folder.open().await.expect("opened");
        assert_eq!(fixture.launched(), std::slice::from_ref(&fixture.dir));
    }

    #[tokio::test(start_paused = true)]
    async fn a_repeat_within_two_seconds_opens_nothing_and_a_later_one_opens_again() {
        let fixture = fixture();
        fixture.folder.open().await.expect("first");
        fixture.folder.open().await.expect("repeat");
        assert_eq!(fixture.launched().len(), 1, "one launch for two calls");
        tokio::time::sleep(Duration::from_millis(1900)).await;
        fixture.folder.open().await.expect("still too soon");
        assert_eq!(fixture.launched().len(), 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        fixture.folder.open().await.expect("after the limit");
        assert_eq!(fixture.launched().len(), 2);
    }

    #[tokio::test]
    async fn a_missing_folder_and_a_file_are_errors_with_no_launch_and_nothing_made() {
        let fixture = fixture();
        std::fs::remove_dir(&fixture.dir).expect("remove");
        let error = fixture.folder.open().await.expect_err("missing");
        assert_eq!(reason(&error), "folder_unavailable");
        assert!(!fixture.dir.exists(), "the folder is not made");
        assert!(fixture.launched().is_empty());

        std::fs::write(&fixture.dir, b"x").expect("a file in its place");
        let error = fixture.folder.open().await.expect_err("a file");
        assert_eq!(reason(&error), "folder_unavailable");
        assert!(fixture.launched().is_empty(), "a file is never launched");
    }

    #[tokio::test]
    async fn a_failed_open_does_not_start_the_two_seconds() {
        let fixture = fixture();
        std::fs::remove_dir(&fixture.dir).expect("remove");
        fixture.folder.open().await.expect_err("missing");
        std::fs::create_dir(&fixture.dir).expect("back");
        fixture.folder.open().await.expect("opens at once");
        assert_eq!(fixture.launched().len(), 1);
    }

    #[tokio::test]
    async fn a_launch_that_fails_is_an_error_and_can_be_tried_again() {
        let root = tempfile::tempdir().expect("temp dir");
        let tries = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&tries);
        let opener: Opener = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("no explorer"))
        });
        let folder = RecordingFolder::new(root.path().to_path_buf(), opener);
        let error = folder.open().await.expect_err("fails");
        assert_eq!(reason(&error), "folder_unavailable");
        folder.open().await.expect_err("fails again");
        assert_eq!(tries.load(Ordering::SeqCst), 2);
    }

    /// The opener hangs: the answer comes in about a second, and the next call starts no thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hung_opener_is_answered_in_about_a_second_and_does_not_pile_up() {
        let root = tempfile::tempdir().expect("temp dir");
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let started = Arc::new(AtomicUsize::new(0));
        let (hold, counted) = (Arc::clone(&gate), Arc::clone(&started));
        let opener: Opener = Arc::new(move |_| {
            if counted.fetch_add(1, Ordering::SeqCst) > 0 {
                return Ok(());
            }
            let (lock, condvar) = &*hold;
            let mut open = lock.lock().unwrap_or_else(PoisonError::into_inner);
            while !*open {
                open = condvar.wait(open).unwrap_or_else(PoisonError::into_inner);
            }
            Err(io::Error::other("late"))
        });
        let mut folder = RecordingFolder::new(root.path().to_path_buf(), opener);
        folder.wait = Duration::from_millis(300);
        let began = std::time::Instant::now();
        let error = folder.open().await.expect_err("times out");
        assert_eq!(reason(&error), "folder_unavailable");
        assert!(began.elapsed() >= Duration::from_millis(250), "it waited for the limit");
        assert!(began.elapsed() < Duration::from_secs(3), "and not much longer");
        // The first call still hangs. The next ones start nothing.
        for _ in 0..3 {
            folder.open().await.expect_err("busy");
        }
        assert_eq!(started.load(Ordering::SeqCst), 1, "one thread, however many requests");
        // Release it: the state frees itself and a new request works.
        let (lock, condvar) = &*gate;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        condvar.notify_all();
        tokio::time::sleep(Duration::from_millis(200)).await;
        folder.open().await.expect("works again");
        assert_eq!(started.load(Ordering::SeqCst), 2);
    }
}
