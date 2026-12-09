//! Captures the main display for a few seconds through the `SourceManager` and reports what
//! arrived: how many frames, their size, how old the newest is. Saves the last frame as a PNG.
//!
//! `just capture-win` runs it on Windows.

#![allow(clippy::print_stdout, clippy::print_stderr, clippy::cast_precision_loss)]

use std::time::{Duration, Instant};

use bridge_contract::DeviceKind;
use bridge_platform::{
    CpuReason, FramePixels, LiveStatus, MediaClock, SessionKey, SourceManager, system_backend, system_sessions,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);
    let output = std::env::args().nth(2).unwrap_or_else(|| "capture.png".to_owned());

    let devices = system_backend().list()?;
    let display = devices
        .iter()
        .find(|device| device.kind == DeviceKind::Display && device.is_default)
        .or_else(|| devices.iter().find(|device| device.kind == DeviceKind::Display))
        .ok_or("no display")?;
    println!("capturing {} ({})", display.name, display.id);

    let manager = SourceManager::spawn(system_sessions(None, CpuReason::NotDx12))?;
    let subscription = manager.acquire(SessionKey::Display {
        id: display.id.0.clone(),
        cursor: true,
    });
    let source = subscription.source().clone();

    let started = Instant::now();
    let mut frames = source.frames.clone();
    let mut count = 0_u64;
    let mut first = None;
    let mut ages = Vec::new();
    while started.elapsed() < Duration::from_secs(seconds) {
        let wait = tokio_free_wait(&mut frames);
        if wait {
            count += 1;
            first.get_or_insert_with(Instant::now);
            if let Some(frame) = frames.borrow().as_ref() {
                ages.push(MediaClock::now_ns().saturating_sub(frame.captured_ns) / 1_000_000);
            }
        }
        if let LiveStatus::Failed(error) = &*source.status.borrow() {
            println!("failed: {} ({})", error.message, error.code);
        }
    }
    println!(
        "path: {:?}, status: {:?}",
        *source.path.borrow(),
        *source.status.borrow()
    );
    let Some(frame) = source.frames.borrow().clone() else {
        println!("no frame arrived in {seconds} s");
        return Ok(());
    };
    let elapsed = first.map_or(0.0, |first| first.elapsed().as_secs_f64());
    println!(
        "{count} frames, {:.1} per second, {}x{}, newest seq {}",
        count as f64 / elapsed.max(0.001),
        frame.width,
        frame.height,
        frame.seq
    );
    if let Some(max) = ages.iter().max() {
        println!("age of a frame when seen: at most {max} ms");
    }
    let FramePixels::Cpu { data, planes, .. } = &frame.pixels else {
        println!("the frame stayed on the GPU");
        return Ok(());
    };
    let stride = planes[0].stride;
    let (width, height) = (frame.width as usize, frame.height as usize);
    // Nearest-neighbor to 960 wide, enough to look at.
    let out_width = width.min(960);
    let out_height = height * out_width / width;
    let mut rgb = Vec::with_capacity(out_width * out_height * 3);
    for y in 0..out_height {
        for x in 0..out_width {
            let at = (y * height / out_height) * stride + (x * width / out_width) * 4;
            rgb.extend_from_slice(&[data[at + 2], data[at + 1], data[at]]);
        }
    }
    let center = (height / 2) * stride + (width / 2) * 4;
    println!(
        "center pixel (RGBA): {:?}",
        [data[center + 2], data[center + 1], data[center], data[center + 3]]
    );
    image::save_buffer(
        &output,
        &rgb,
        u32::try_from(out_width)?,
        u32::try_from(out_height)?,
        image::ColorType::Rgb8,
    )?;
    println!("saved {output}");
    Ok(())
}

/// Waits up to 100 ms for the next frame. Polls, so the example needs no runtime.
fn tokio_free_wait(
    frames: &mut tokio::sync::watch::Receiver<Option<std::sync::Arc<bridge_platform::VideoFrame>>>,
) -> bool {
    let until = Instant::now() + Duration::from_millis(100);
    while Instant::now() < until {
        if frames.has_changed().unwrap_or(false) {
            frames.mark_unchanged();
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}
