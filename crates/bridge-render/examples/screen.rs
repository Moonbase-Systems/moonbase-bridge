//! Draws the main display through the renderer, once on the GPU path and once through memory, and
//! compares the two pictures. Prints which path each session took, how long a tick took, and the
//! mean difference between the pictures. Saves both as PNG.
//!
//! `just screen-win` runs it on Windows.

#![allow(clippy::print_stdout, clippy::print_stderr, clippy::cast_precision_loss)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_contract::{DeviceKind, ProjectBlob};
use bridge_platform::{CpuReason, SourceManager, system_backend, system_sessions};
use bridge_render::{Compositor, Gpu, Size, layout};
use serde_json::{Value, json};

const FRAME: (u32, u32) = (1280, 720);

fn document(display: &str) -> Value {
    let mut document: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/elements-all.json"
    ))
    .expect("fixture");
    let project = &mut document["project"];
    project["settings"]["outputProfile"]["width"] = json!(FRAME.0);
    project["settings"]["outputProfile"]["height"] = json!(FRAME.1);
    project["settings"]["outputProfile"]["frameRate"] = json!(30);
    for source in project["sources"].as_array_mut().expect("sources") {
        if source["type"] == "screen" {
            source["displayId"] = json!(display);
        }
    }
    let screen = json!({
        "id": "00000000-0000-4000-8000-000000000008",
        "name": "Screen",
        "parentGroupId": null,
        "transform": {
            "x": 0, "y": 0, "width": FRAME.0, "height": FRAME.1,
            "scaleX": 1, "scaleY": 1, "rotation": 0, "anchorX": 0.5, "anchorY": 0.5,
            "flipX": false, "flipY": false, "keepAspectRatio": false
        },
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "screen",
        "sourceId": "00000000-0000-4000-8000-000000000007",
        "settings": { "fitMode": "fill", "cornerRadius": 0, "maskSourceId": null, "showCursor": true }
    });
    project["scenes"] = json!([{
        "id": "00000000-0000-4000-8000-000000000002",
        "name": "Scene",
        "settings": { "defaultTransitionId": null },
        "groups": [],
        "background": { "kind": "none" },
        "elements": [screen]
    }]);
    document
}

struct Run {
    name: &'static str,
    compositor: Compositor,
    manager: Arc<SourceManager>,
}

fn run(name: &'static str, force_cpu: bool) -> Result<Run, Box<dyn std::error::Error>> {
    let mut compositor = Compositor::new(Gpu::new()?, Size::new(f64::from(FRAME.0), f64::from(FRAME.1)));
    let (share, reason) = match compositor.gpu_share() {
        Some(share) if !force_cpu => (Some(share), CpuReason::GpuPathDisabled),
        Some(_) => (None, CpuReason::GpuPathDisabled),
        None => (None, CpuReason::NotDx12),
    };
    let manager = Arc::new(SourceManager::spawn(system_sessions(share, reason))?);
    compositor.set_sources(Arc::clone(&manager));
    Ok(Run {
        name,
        compositor,
        manager,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    let prefix = std::env::args().nth(2).unwrap_or_else(|| "screen".to_owned());
    let devices = system_backend().list()?;
    let display = devices
        .iter()
        .find(|device| device.kind == DeviceKind::Display && device.is_default)
        .ok_or("no display")?;
    let Value::Object(map) = document(&display.id.0) else {
        return Err("document".into());
    };
    let parsed = bridge_project::parse(&ProjectBlob(map)).map_err(|error| error.to_string())?;
    let project = parsed.project;
    println!("display: {}", display.name);

    let mut runs = [run("gpu", false)?, run("cpu", true)?];
    let mut last = [None, None];
    let mut tick_ms: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(seconds) {
        for (index, run) in runs.iter_mut().enumerate() {
            let begin = Instant::now();
            run.compositor.update_live(&project, project.scenes.first());
            let draw_list = layout(
                &project,
                &project.scenes[0],
                Size::new(f64::from(FRAME.0), f64::from(FRAME.1)),
                &run.compositor.media_sizes(),
            );
            let frame = run.compositor.render(&draw_list)?;
            tick_ms[index].push(begin.elapsed().as_secs_f64() * 1000.0);
            last[index] = Some(frame);
        }
        std::thread::sleep(Duration::from_millis(33));
    }

    for (index, run) in runs.iter().enumerate() {
        let paths: Vec<String> = run
            .manager
            .sessions()
            .iter()
            .map(|(_, source)| format!("{:?} / {:?}", *source.path.borrow(), *source.status.borrow()))
            .collect();
        let mut times = tick_ms[index].clone();
        times.sort_by(f64::total_cmp);
        println!(
            "{}: {} ticks, median {:.1} ms, p99 {:.1} ms, sessions {paths:?}",
            run.name,
            times.len(),
            times[times.len() / 2],
            times[(times.len() - 1) * 99 / 100]
        );
    }
    let (Some(gpu), Some(cpu)) = (&last[0], &last[1]) else {
        println!("no frames");
        return Ok(());
    };
    let (mut total, mut count, mut max) = (0_u64, 0_u64, 0_u8);
    for y in (0..gpu.height).step_by(3) {
        for x in (0..gpu.width).step_by(3) {
            let (a, b) = (gpu.pixel(x, y), cpu.pixel(x, y));
            for channel in 0..3 {
                let difference = a[channel].abs_diff(b[channel]);
                total += u64::from(difference);
                max = max.max(difference);
                count += 1;
            }
        }
    }
    println!(
        "gpu against cpu picture: mean difference {:.3}, largest {max}",
        total as f64 / count as f64
    );
    for (name, frame) in [("gpu", gpu), ("cpu", cpu)] {
        let mut rgb = Vec::with_capacity((frame.width * frame.height * 3) as usize);
        for y in 0..frame.height {
            for x in 0..frame.width {
                rgb.extend_from_slice(&frame.pixel(x, y)[..3]);
            }
        }
        image::save_buffer(
            format!("{prefix}-{name}.png"),
            &rgb,
            frame.width,
            frame.height,
            image::ColorType::Rgb8,
        )?;
    }
    println!("saved {prefix}-gpu.png and {prefix}-cpu.png");
    Ok(())
}
