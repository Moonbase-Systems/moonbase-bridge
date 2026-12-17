//! Captures one display for a few minutes and prints every change of status and every pause in the
//! frames. Disconnect or disable the monitor and connect it again to see `device_lost` and the
//! recovery.
//!
//! `just unplug-win` runs it on Windows. The argument is the number of the display in the list
//! (default: the last one, which is usually not the main one).

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::time::{Duration, Instant};

use bridge_contract::DeviceKind;
use bridge_platform::{CpuReason, SessionKey, SourceManager, system_backend, system_sessions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("bridge_platform=debug"))
        .init();
    let mut backend = system_backend();
    let displays: Vec<_> = backend
        .list()?
        .into_iter()
        .filter(|device| device.kind == DeviceKind::Display)
        .collect();
    for (index, display) in displays.iter().enumerate() {
        println!("{index}: {} ({})", display.name, display.id);
    }
    let index = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(displays.len().saturating_sub(1));
    let display = displays.get(index).ok_or("no such display")?;
    println!("watching {} for 3 minutes", display.name);

    let manager = SourceManager::spawn(system_sessions(None, CpuReason::NotDx12))?;
    let subscription = manager.acquire(SessionKey::Display {
        id: display.id.0.clone(),
        cursor: true,
    });
    let source = subscription.source().clone();

    let started = Instant::now();
    let mut last_status = format!("{:?}", *source.status.borrow());
    println!("[{:>5.1}s] status {last_status}", 0.0);
    let (mut seq, mut last_frame) = (0, Instant::now());
    let names = |devices: Vec<bridge_contract::Device>| -> Vec<String> {
        devices
            .into_iter()
            .filter(|device| device.kind == DeviceKind::Display)
            .map(|device| device.name)
            .collect()
    };
    let mut last_list = names(backend.list()?);
    let mut last_list_check = Instant::now();
    let mut paused = false;
    while started.elapsed() < Duration::from_secs(180) {
        std::thread::sleep(Duration::from_millis(100));
        let status = format!("{:?}", *source.status.borrow());
        if status != last_status {
            println!("[{:>5.1}s] status {status}", started.elapsed().as_secs_f64());
            last_status = status;
        }
        if last_list_check.elapsed() >= Duration::from_secs(1) {
            last_list_check = Instant::now();
            if let Ok(devices) = backend.list() {
                let list = names(devices);
                if list != last_list {
                    println!("[{:>5.1}s] displays now {list:?}", started.elapsed().as_secs_f64());
                    last_list = list;
                }
            }
        }
        let newest = source.frames.borrow().as_ref().map(|frame| frame.seq);
        if let Some(newest) = newest
            && newest != seq
        {
            if paused {
                println!("[{:>5.1}s] frames again", started.elapsed().as_secs_f64());
                paused = false;
            }
            seq = newest;
            last_frame = Instant::now();
        } else if !paused && last_frame.elapsed() > Duration::from_secs(2) {
            println!(
                "[{:>5.1}s] no frames for 2 s (a still screen does this too)",
                started.elapsed().as_secs_f64()
            );
            paused = true;
        }
    }
    Ok(())
}
