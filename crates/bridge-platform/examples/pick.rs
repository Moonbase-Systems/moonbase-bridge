//! Linux, on a real desktop: picks a screen or a window in the system's dialog, captures it,
//! prints the size, the frame rate and every change of status, and saves the last frame as
//! `screen.png`. Then it opens the same source again, which must not show a dialog.
//!
//! `just screen-linux` runs it. Arguments: `display` or `window` (default `display`), then
//! seconds (default 10). `PICK_ID=portal:…` skips the dialog and opens a source picked before, as
//! after a restart of Bridge. The tokens are kept in `target/pick-state`, not in Bridge's folder.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bridge_platform::{
    CpuReason, FramePixels, LiveSource, LiveStatus, PickTarget, SessionKey, SourceManager, configure_state_dir,
    screen_picker, system_sessions,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("bridge_platform=debug"))
        .init();
    let target = match std::env::args().nth(1).as_deref() {
        None | Some("display") => PickTarget::Display,
        Some("window") => PickTarget::Window,
        Some(other) => return Err(format!("`display` or `window`, not `{other}`").into()),
    };
    let seconds = match std::env::args().nth(2) {
        Some(seconds) => seconds.parse()?,
        None => 10,
    };
    configure_state_dir(PathBuf::from("target/pick-state"));
    let id = if let Ok(id) = std::env::var("PICK_ID") {
        id
    } else {
        let dialog = screen_picker().ok_or("this desktop has no screen cast portal")?;
        println!("answer the system's dialog");
        let picked = dialog.pick(target).map_err(|error| format!("{error:?}"))?;
        println!("picked {} ({:?} x {:?})", picked.id, picked.width, picked.height);
        picked.id
    };
    let key = || SessionKey::Display {
        id: id.clone(),
        cursor: true,
    };

    // The first round uses the session of the pick, the second the token.
    for round in 1..=2 {
        println!("round {round}: capturing for {seconds} s");
        let manager = SourceManager::spawn(system_sessions(None, CpuReason::NotDx12))?;
        let subscription = manager.acquire(key());
        watch(subscription.source(), Duration::from_secs(seconds))?;
        drop(subscription);
        drop(manager);
        // Let the portal close the session before the next one.
        std::thread::sleep(Duration::from_secs(1));
    }
    println!("again after a restart: PICK_ID={id} just screen-linux");
    Ok(())
}

fn watch(source: &LiveSource, time: Duration) -> Result<(), Box<dyn std::error::Error>> {
    let end = Instant::now() + time;
    let mut status = LiveStatus::Starting;
    let mut frames = 0_u32;
    let mut seq = 0;
    let mut size = (0, 0);
    let mut last = None;
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
        let now = source.status.borrow().clone();
        if now != status {
            println!("status: {now:?}");
            status = now;
        }
        let Some(frame) = source.frames.borrow().clone() else {
            continue;
        };
        if frame.seq != seq {
            seq = frame.seq;
            frames += 1;
            if size != (frame.width, frame.height) {
                size = (frame.width, frame.height);
                println!("size: {}x{}", size.0, size.1);
            }
            last = Some(frame);
        }
    }
    println!(
        "{frames} frames, {:.1} a second (a still screen sends none)",
        f64::from(frames) / time.as_secs_f64()
    );
    let Some(frame) = last else {
        println!("no picture");
        return Ok(());
    };
    let FramePixels::Cpu { data, .. } = &frame.pixels else {
        return Err("the frame is not in memory".into());
    };
    let mut rgba = data.clone();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    image::RgbaImage::from_raw(frame.width, frame.height, rgba)
        .ok_or("the frame is short")?
        .save("screen.png")?;
    println!("saved screen.png");
    Ok(())
}
