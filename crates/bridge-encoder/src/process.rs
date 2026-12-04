//! One `ffmpeg` run: spawn, watch progress and stderr, stop.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bridge_contract::{ErrorCode, ErrorPayload};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch};

use crate::args::{EncoderJob, build_args, redacted_args};
use crate::child_guard;
use crate::classify::{FailureReason, classify};
use crate::progress::{EncoderProgress, ProgressParser};

/// Lines of stderr kept for the error details.
const STDERR_TAIL: usize = 30;
/// How long to wait for the last stderr lines after the process ended.
const STDERR_DRAIN: Duration = Duration::from_millis(500);

/// What the running encoder reports to the stats sampler.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Telemetry {
    /// `ffmpeg` process id while one runs.
    pub pid: Option<u32>,
    /// Encoder of the running process.
    pub encoder: Option<String>,
    /// Last `-progress` block of the running process.
    pub progress: Option<EncoderProgress>,
}

/// Limits for one run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    pub(crate) connect_timeout: Duration,
    pub(crate) stop_grace: Duration,
}

/// What a run tells the output.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RunEvent {
    /// The publication is up.
    Live,
    /// The run ended without being asked to.
    Failed(ErrorPayload),
}

/// A `ffmpeg` command with the platform settings Bridge always wants.
pub(crate) fn ffmpeg_command(ffmpeg: &Path) -> Command {
    let mut command = Command::new(ffmpeg);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    child_guard::prepare(&mut command);
    command
}

/// `output_failed` with the details Studio and the log read.
pub(crate) fn failure(
    reason: FailureReason,
    message: String,
    job: Option<&EncoderJob>,
    status: Option<ExitStatus>,
    stderr: Vec<String>,
) -> ErrorPayload {
    let mut details = Map::new();
    details.insert("reason".to_owned(), Value::from(reason.as_str()));
    if let Some(code) = status.and_then(|status| status.code()) {
        details.insert("exitCode".to_owned(), Value::from(code));
    }
    if let Some(job) = job {
        details.insert("encoder".to_owned(), Value::from(job.encoder.clone()));
        details.insert("url".to_owned(), Value::from(job.target.redacted()));
    }
    if !stderr.is_empty() {
        details.insert("stderr".to_owned(), Value::from(stderr));
    }
    ErrorPayload {
        code: ErrorCode::OutputFailed,
        message,
        details: Some(details),
    }
}

/// Runs `ffmpeg` until it ends or `stop` fires.
///
/// Reports `Live` once, and `Failed` when the process ends on its own or does not connect in
/// time. A requested stop reports nothing and returns whether the process could be ended.
pub(crate) async fn run(
    ffmpeg: &Path,
    job: EncoderJob,
    timing: Timing,
    events: mpsc::UnboundedSender<RunEvent>,
    stop: oneshot::Receiver<()>,
    telemetry: watch::Sender<Telemetry>,
) -> io::Result<()> {
    let mut command = ffmpeg_command(ffmpeg);
    command
        .args(build_args(&job))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    tracing::info!(ffmpeg = %ffmpeg.display(), args = ?redacted_args(&job), "starting ffmpeg");

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let reason = if error.kind() == io::ErrorKind::NotFound {
                FailureReason::FfmpegMissing
            } else {
                FailureReason::SpawnFailed
            };
            let _ = events.send(RunEvent::Failed(failure(
                reason,
                format!("cannot start {}: {error}", ffmpeg.display()),
                Some(&job),
                None,
                Vec::new(),
            )));
            return Ok(());
        }
    };
    child_guard::attach(&child);
    telemetry.send_replace(Telemetry {
        pid: child.id(),
        encoder: Some(job.encoder.clone()),
        progress: None,
    });

    let result = supervise(&mut child, &job, timing, &events, stop, &telemetry).await;
    telemetry.send_replace(Telemetry::default());
    result
}

async fn supervise(
    child: &mut Child,
    job: &EncoderJob,
    timing: Timing,
    events: &mpsc::UnboundedSender<RunEvent>,
    mut stop: oneshot::Receiver<()>,
    telemetry: &watch::Sender<Telemetry>,
) -> io::Result<()> {
    let tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL)));
    let stderr_task = child.stderr.take().map(|stderr| {
        let tail = Arc::clone(&tail);
        let target = job.target.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = target.redact_text(&line);
                tracing::debug!(target: "ffmpeg", "{line}");
                let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                if tail.len() == STDERR_TAIL {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        })
    });

    let (blocks_tx, mut blocks) = mpsc::unbounded_channel();
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut parser = ProgressParser::default();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(block) = parser.push(&line)
                    && blocks_tx.send(block).is_err()
                {
                    break;
                }
            }
        });
    }

    let mut stdin = child.stdin.take();
    let deadline = tokio::time::sleep(timing.connect_timeout);
    tokio::pin!(deadline);
    let mut live = false;

    loop {
        tokio::select! {
            _ = &mut stop => {
                return graceful_stop(child, stdin.take(), timing.stop_grace).await;
            }
            status = child.wait() => {
                let status = status.ok();
                if let Some(task) = stderr_task {
                    let _ = tokio::time::timeout(STDERR_DRAIN, task).await;
                }
                let stderr: Vec<String> = tail.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
                let reason = classify(&stderr);
                let when = if live { "after the publication was up" } else { "before the publication was up" };
                let code = status.and_then(|status| status.code()).map_or_else(|| "a signal".to_owned(), |code| format!("code {code}"));
                tracing::warn!(reason = reason.as_str(), stderr = ?stderr, "ffmpeg exited with {code} {when}");
                let _ = events.send(RunEvent::Failed(failure(
                    reason,
                    format!("ffmpeg exited with {code} {when}"),
                    Some(job),
                    status,
                    stderr,
                )));
                return Ok(());
            }
            Some(block) = blocks.recv() => {
                if !live && block.wrote_output() {
                    live = true;
                    tracing::info!(target = %job.target, encoder = %job.encoder, "publication is up");
                    let _ = events.send(RunEvent::Live);
                }
                telemetry.send_modify(|telemetry| telemetry.progress = Some(block));
            }
            () = &mut deadline, if !live => {
                tracing::warn!(timeout = ?timing.connect_timeout, "ffmpeg did not connect in time");
                let _ = child.kill().await;
                let stderr: Vec<String> = tail.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
                let _ = events.send(RunEvent::Failed(failure(
                    FailureReason::ConnectTimeout,
                    format!("no data reached the server within {:?}", timing.connect_timeout),
                    Some(job),
                    None,
                    stderr,
                )));
                return Ok(());
            }
        }
    }
}

/// Asks `ffmpeg` to finish with `q`, then kills it after `grace`.
async fn graceful_stop(child: &mut Child, stdin: Option<ChildStdin>, grace: Duration) -> io::Result<()> {
    if let Some(mut stdin) = stdin {
        let _ = stdin.write_all(b"q\n").await;
        let _ = stdin.flush().await;
    }
    if let Ok(status) = tokio::time::timeout(grace, child.wait()).await {
        tracing::info!(status = ?status.ok(), "ffmpeg stopped");
        return Ok(());
    }
    tracing::warn!(?grace, "ffmpeg ignored q, killing it");
    child.kill().await
}
