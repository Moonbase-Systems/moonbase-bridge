//! Lists the windows Studio can pick, captures one through the `SourceManager`, and reports what
//! happens: status changes, frame sizes (drag the window to resize it), closing. Saves the last
//! frame as `window.png`.
//!
//! `just window-win [number] [seconds]` runs it on Windows. The number is the window's place in
//! the list it prints first.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::time::{Duration, Instant};

use bridge_platform::{CpuReason, FramePixels, SessionKey, SourceManager, list_windows, system_sessions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pick: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let seconds: u64 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(30);

    let windows = list_windows();
    for (index, window) in windows.iter().enumerate() {
        println!(
            "{index:>3}  {}  {}×{}  {:?}  {}",
            window.app, window.width, window.height, window.title, window.id
        );
    }
    let window = windows.get(pick).ok_or("no window with that number")?;
    println!("capturing {:?} ({}) for {seconds} s", window.title, window.id);

    let manager = SourceManager::spawn(system_sessions(None, CpuReason::NotDx12))?;
    let subscription = manager.acquire(SessionKey::Window {
        id: window.id.clone(),
        title: Some(window.title.clone()),
        cursor: true,
    });
    let source = subscription.source().clone();

    let started = Instant::now();
    let mut status = None;
    let mut size = None;
    let mut frames = 0_u64;
    let mut seen = 0_u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(20));
        let now = source.status.borrow().clone();
        if status.as_ref() != Some(&now) {
            println!("{:>6.1} s  status {now:?}", started.elapsed().as_secs_f64());
            status = Some(now);
        }
        if let Some(frame) = source.frames.borrow().as_ref() {
            if frame.seq != seen {
                seen = frame.seq;
                frames += 1;
            }
            if size != Some((frame.width, frame.height)) {
                println!(
                    "{:>6.1} s  frame {}×{}",
                    started.elapsed().as_secs_f64(),
                    frame.width,
                    frame.height
                );
                size = Some((frame.width, frame.height));
            }
        }
    }
    println!("{frames} frames, path {:?}", *source.path.borrow());

    let Some(frame) = source.frames.borrow().clone() else {
        println!("no frame to save");
        return Ok(());
    };
    let FramePixels::Cpu { data, planes, .. } = &frame.pixels else {
        println!("the frame stayed on the GPU");
        return Ok(());
    };
    let stride = planes[0].stride;
    let (width, height) = (frame.width as usize, frame.height as usize);
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        for x in 0..width {
            let at = y * stride + x * 4;
            rgb.extend_from_slice(&[data[at + 2], data[at + 1], data[at]]);
        }
    }
    image::save_buffer("window.png", &rgb, frame.width, frame.height, image::ColorType::Rgb8)?;
    println!("saved window.png");
    Ok(())
}
