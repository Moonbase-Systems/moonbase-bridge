//! Opens one camera, prints its formats, the mode Bridge picks, the frame rate it really gets and
//! every change of status, and saves the last frame as a PNG so its colors can be checked by eye.
//! Unplug the camera, or open it in another program, to see `device_lost` and `device_busy`.
//!
//! `just camera-win` runs it on Windows, `just camera-linux` on Linux. Arguments: the number of the camera in the list
//! (default 0), seconds (default 15), then the width, the height and the frame rate to ask for
//! (default 1920, 1080 and 30).

#![allow(clippy::print_stdout, clippy::print_stderr, clippy::too_many_lines)]

use std::time::{Duration, Instant};

use bridge_contract::DeviceKind;
use bridge_platform::{
    CameraRequest, CpuReason, FramePixels, PixelFormat, SessionKey, SourceManager, nv12_to_bgra, system_backend,
    system_sessions,
};

fn number(position: usize, default: u32) -> u32 {
    std::env::args()
        .nth(position)
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("bridge_platform=debug"))
        .init();
    let cameras: Vec<_> = system_backend()
        .list()?
        .into_iter()
        .filter(|device| device.kind == DeviceKind::Camera)
        .collect();
    if cameras.is_empty() {
        println!("no camera");
        return Ok(());
    }
    for (index, camera) in cameras.iter().enumerate() {
        println!("{index}: {} ({})", camera.name, camera.id);
        for mode in camera.formats.iter().flatten() {
            println!("    {}x{} at {:?} fps", mode.width, mode.height, mode.frame_rate);
        }
    }
    let camera = cameras.get(number(1, 0) as usize).ok_or("no such camera")?;
    let seconds = u64::from(number(2, 15));
    let request = CameraRequest {
        width: number(3, 1920),
        height: number(4, 1080),
        frame_rate: number(5, 30),
    };
    println!("opening {} for {seconds} s, asking {request:?}", camera.name);

    let manager = SourceManager::spawn(system_sessions(None, CpuReason::NotDx12))?;
    let subscription = manager.acquire(SessionKey::Camera {
        id: camera.id.0.clone(),
        request,
    });
    let source = subscription.source().clone();

    let started = Instant::now();
    let mut last_status = format!("{:?}", *source.status.borrow());
    println!("[{:>5.1}s] status {last_status}", 0.0);
    let (mut seq, mut frames, mut window) = (0_u64, 0_u32, Instant::now());
    let mut last_frame = None;
    while started.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(5));
        let status = format!("{:?}", *source.status.borrow());
        if status != last_status {
            println!("[{:>5.1}s] status {status}", started.elapsed().as_secs_f64());
            last_status = status;
        }
        let newest = source.frames.borrow().clone();
        if let Some(frame) = newest
            && frame.seq != seq
        {
            if seq == 0 {
                let format = match &frame.pixels {
                    FramePixels::Cpu { format, .. } => format!("{format:?}"),
                    FramePixels::Gpu(_) => "gpu".to_owned(),
                };
                println!(
                    "[{:>5.1}s] first frame {}x{} {format}, {:?} {:?}",
                    started.elapsed().as_secs_f64(),
                    frame.width,
                    frame.height,
                    frame.color.matrix,
                    frame.color.range
                );
            }
            seq = frame.seq;
            frames += 1;
            last_frame = Some(frame);
        }
        if window.elapsed() >= Duration::from_secs(1) {
            println!(
                "[{:>5.1}s] {frames} frames in the last second",
                started.elapsed().as_secs_f64()
            );
            frames = 0;
            window = Instant::now();
        }
    }
    let Some(frame) = last_frame else {
        println!("no frame arrived");
        return Ok(());
    };
    let FramePixels::Cpu { format, data, planes } = &frame.pixels else {
        return Ok(());
    };
    let bgra = match format {
        PixelFormat::Nv12 => nv12_to_bgra(frame.width, frame.height, frame.color, data, planes).ok_or("short frame")?,
        PixelFormat::Bgra8 => {
            let stride = planes[0].stride;
            let mut tight = Vec::new();
            for row in 0..frame.height as usize {
                tight.extend_from_slice(&data[row * stride..row * stride + frame.width as usize * 4]);
            }
            tight
        }
        PixelFormat::Yuy2 => return Ok(()),
    };
    let rgba: Vec<u8> = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255])
        .collect();
    image::save_buffer("camera.png", &rgba, frame.width, frame.height, image::ColorType::Rgba8)?;
    println!("saved camera.png");
    Ok(())
}
