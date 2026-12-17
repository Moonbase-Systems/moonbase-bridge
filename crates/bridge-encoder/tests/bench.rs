//! The encoder benchmark against `fake-ffmpeg`: no real encoder, a known speed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_encoder::{BenchError, BenchFrames, BenchTiming, encoder_fps};
use tokio::sync::watch;

fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))
}

fn quick() -> BenchTiming {
    BenchTiming {
        warm_up: Duration::from_millis(300),
        window: Duration::from_millis(1200),
        timeout: Duration::from_secs(8),
    }
}

fn frames() -> Arc<BenchFrames> {
    Arc::new(BenchFrames::generate(64, 36))
}

async fn fps(encoder: &str, timing: BenchTiming) -> Result<f64, BenchError> {
    let (_cancel, receiver) = watch::channel(false);
    encoder_fps(&fake(), encoder, frames(), 6000, timing, receiver).await
}

#[tokio::test]
async fn the_fake_at_a_fixed_rate_is_measured_within_ten_percent() {
    for rate in [40.0, 100.0] {
        let measured = fps(&format!("fake-rate-{rate}"), quick()).await.expect("fps");
        assert!((measured - rate).abs() <= rate * 0.1, "{rate}: {measured}");
    }
}

#[tokio::test]
async fn an_encoder_that_stops_reporting_ends_at_the_timeout() {
    let timing = BenchTiming {
        timeout: Duration::from_millis(1500),
        ..quick()
    };
    let started = Instant::now();
    assert_eq!(fps("fake-hang", timing).await, Err(BenchError::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
}

#[tokio::test]
async fn an_encoder_that_ends_early_says_why() {
    match fps("h264_nvenc", quick()).await {
        Err(BenchError::Failed(text)) => assert!(text.contains("Cannot load nvcuda.dll"), "{text}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_missing_ffmpeg_is_a_failure() {
    let (_cancel, receiver) = watch::channel(false);
    let result = encoder_fps(
        Path::new("/no/such/ffmpeg"),
        "libx264",
        frames(),
        6000,
        quick(),
        receiver,
    )
    .await;
    assert!(matches!(result, Err(BenchError::Failed(_))), "{result:?}");
}

#[tokio::test]
async fn a_run_that_is_cancelled_before_it_starts_spawns_nothing() {
    let (_cancel, receiver) = watch::channel(true);
    let result = encoder_fps(
        Path::new("/no/such/ffmpeg"),
        "libx264",
        frames(),
        6000,
        quick(),
        receiver,
    )
    .await;
    assert_eq!(result, Err(BenchError::Cancelled));
}

#[tokio::test]
async fn cancel_ends_the_child_within_a_second() {
    let (cancel, receiver) = watch::channel(false);
    let timing = BenchTiming {
        warm_up: Duration::from_secs(30),
        ..quick()
    };
    let run = tokio::spawn(async move { encoder_fps(&fake(), "fake-rate-50", frames(), 6000, timing, receiver).await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    let asked = Instant::now();
    cancel.send_replace(true);
    let result = tokio::time::timeout(Duration::from_secs(1), run)
        .await
        .expect("within 1 s");
    assert_eq!(result.expect("joined"), Err(BenchError::Cancelled));
    assert!(asked.elapsed() < Duration::from_secs(1));
}

/// The bitrate that marks the runs of the last test, so tests that run beside it do not count.
#[cfg(target_os = "linux")]
const MARK: u32 = 6007;

/// Processes of this test whose command line carries `MARK`, found in `/proc`. A zombie counts.
#[cfg(target_os = "linux")]
fn marked_children() -> Vec<u32> {
    let me = std::process::id().to_string();
    std::fs::read_dir("/proc")
        .expect("/proc")
        .filter_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.to_owned();
            let command = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            let marked = String::from_utf8_lossy(&command).contains(&format!("{MARK}k"));
            (parent == me && marked).then_some(pid)
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn no_process_is_left_behind_by_a_cancel_a_timeout_or_a_finished_run() {
    let run_with = |encoder: &'static str, timing: BenchTiming| {
        let (cancel, receiver) = watch::channel(false);
        let run = tokio::spawn(async move { encoder_fps(&fake(), encoder, frames(), MARK, timing, receiver).await });
        (cancel, run)
    };
    let (cancel, run) = run_with("fake-rate-50", quick());
    tokio::time::sleep(Duration::from_millis(600)).await;
    // The child is there while the run goes on.
    assert_eq!(marked_children().len(), 1);
    cancel.send_replace(true);
    assert_eq!(run.await.expect("joined"), Err(BenchError::Cancelled));
    assert_eq!(marked_children(), Vec::<u32>::new(), "after a cancel");

    let timing = BenchTiming {
        timeout: Duration::from_millis(900),
        ..quick()
    };
    let (_keep, run) = run_with("fake-hang", timing);
    assert_eq!(run.await.expect("joined"), Err(BenchError::TimedOut));
    assert_eq!(marked_children(), Vec::<u32>::new(), "after a timeout");

    let (_keep, run) = run_with("fake-rate-100", quick());
    assert!(run.await.expect("joined").is_ok());
    assert_eq!(marked_children(), Vec::<u32>::new(), "after a finished run");

    let (_keep, run) = run_with("h264_nvenc", quick());
    assert!(matches!(run.await.expect("joined"), Err(BenchError::Failed(_))));
    assert_eq!(marked_children(), Vec::<u32>::new(), "after a failure");
}

/// With the system `ffmpeg`: `libx264` at 720p gives a finite speed above 0, in the time limit.
/// `MOONBASE_BENCH_ENCODER` picks another encoder.
#[tokio::test]
#[ignore = "needs ffmpeg and runs a real encoder for a few seconds; run with `--run-ignored only`"]
async fn a_real_encoder_gives_a_speed() {
    let ffmpeg = bridge_encoder::locate(None).expect("ffmpeg on PATH");
    let encoder = std::env::var("MOONBASE_BENCH_ENCODER").unwrap_or_else(|_| bridge_encoder::LIBX264.to_owned());
    let frames = tokio::task::spawn_blocking(|| Arc::new(BenchFrames::generate(1280, 720)))
        .await
        .expect("frames");
    let (_cancel, receiver) = watch::channel(false);
    let started = Instant::now();
    let fps = encoder_fps(&ffmpeg, &encoder, frames, 4500, BenchTiming::default(), receiver)
        .await
        .expect("a speed");
    println!("{encoder} at 1280x720: {fps:.1} fps in {:?}", started.elapsed());
    assert!(fps.is_finite() && fps > 0.0, "{fps}");
}
