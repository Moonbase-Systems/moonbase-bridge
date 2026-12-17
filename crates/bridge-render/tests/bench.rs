//! The renderer benchmark on whatever adapter the machine has (lavapipe in CI).

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bridge_render::bench::{RenderBench, RenderBenchError, render_fps};

#[test]
fn a_size_gives_a_finite_speed_and_two_sizes_share_one_device() {
    if common::gpu().is_none() {
        return;
    }
    let cancel = AtomicBool::new(false);
    let mut bench = RenderBench::open(None).expect("an adapter");
    assert!(!bench.adapter().is_empty());
    let small = bench
        .fps((320, 180), Duration::from_millis(300), &cancel)
        .expect("small");
    let large = bench
        .fps((640, 360), Duration::from_millis(300), &cancel)
        .expect("large");
    assert!(small.is_finite() && small > 0.0, "{small}");
    assert!(large.is_finite() && large > 0.0, "{large}");
    // Four times the pixels is not faster, give or take noise.
    assert!(large < small * 2.0, "{small} then {large}");
}

#[test]
fn a_cancel_before_the_start_returns_at_once() {
    if common::gpu().is_none() {
        return;
    }
    let cancel = AtomicBool::new(true);
    let started = Instant::now();
    let result = render_fps(None, (320, 180), Duration::from_secs(10), &cancel);
    assert!(matches!(result, Err(RenderBenchError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_cancel_during_the_run_ends_it_within_a_second() {
    if common::gpu().is_none() {
        return;
    }
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut bench = RenderBench::open(None).expect("an adapter");
    let flag = std::sync::Arc::clone(&cancel);
    let asker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        flag.store(true, Ordering::Relaxed);
        Instant::now()
    });
    let result = bench.fps((640, 360), Duration::from_secs(30), &cancel);
    let ended = Instant::now();
    let asked_at = asker.join().expect("asker");
    assert!(matches!(result, Err(RenderBenchError::Cancelled)), "{result:?}");
    assert!(
        ended.duration_since(asked_at) < Duration::from_secs(1),
        "{:?}",
        ended.duration_since(asked_at)
    );
}

#[test]
fn an_unknown_adapter_is_an_error() {
    let result = render_fps(
        Some("no such adapter anywhere"),
        (320, 180),
        Duration::from_millis(100),
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(RenderBenchError::Render(_))), "{result:?}");
}
