//! How fast the renderer draws and reads back a frame on this machine, for the benchmark of the
//! configuration wizard (stage 10).
//!
//! It opens a [`Compositor`] of its own on the adapter the renderer uses and draws a fixed
//! synthetic scene with the frame read back to memory, as Program Output does. A real scene adds
//! captures that are uploaded every frame, so the number is an upper bound of what a stream gets.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bridge_contract::ProjectBlob;
use bridge_project::Project;
use serde_json::{Map, Value, json};

use crate::geometry::Size;
use crate::gpu::{Compositor, Gpu, RenderError};
use crate::layout::layout;

/// Frames that come back before the clock starts: pipelines and buffers settle.
const WARM_UP_FRAMES: u64 = 10;
/// How much longer than the window the loop may run while waiting for the warm-up. A GPU that
/// needs longer than this to return ten frames is far below any frame rate that matters.
const PATIENCE: Duration = Duration::from_secs(5);

/// Why a measurement gave no number.
#[derive(Debug, thiserror::Error)]
pub enum RenderBenchError {
    /// `cancel` was set. Nothing is left running.
    #[error("the measurement was cancelled")]
    Cancelled,
    /// The GPU could not be opened or failed while drawing.
    #[error(transparent)]
    Render(#[from] RenderError),
    /// The scene document did not parse, or the GPU returned too few frames in time.
    #[error("{0}")]
    Other(String),
}

/// A compositor that only measures. Dropping it frees the GPU device.
pub struct RenderBench {
    compositor: Compositor,
}

impl RenderBench {
    /// Opens the adapter `choice` names (`--gpu`), or the one Bridge prefers. A software adapter is
    /// accepted: it is what the renderer would use too.
    ///
    /// Opening an adapter cannot be interrupted, so a driver that hangs here holds the thread.
    pub fn open(choice: Option<&str>) -> Result<Self, RenderError> {
        let gpu = Gpu::open(choice)?;
        Ok(Self {
            compositor: Compositor::new(gpu, Size::new(1920.0, 1080.0)),
        })
    }

    /// The adapter name as the driver reports it, as `capabilities.renderer.adapter`.
    pub fn adapter(&self) -> &str {
        &self.compositor.info().adapter
    }

    /// Frames per second at `size` over `duration`, after ten frames of warm-up. The scene is
    /// drawn without waiting for each frame, so the number is the throughput of the pipeline, not
    /// the latency of one frame.
    ///
    /// `cancel` is read once per frame. The frames still in flight are collected before it returns,
    /// so the next size starts on an idle device.
    pub fn fps(&mut self, size: (u32, u32), duration: Duration, cancel: &AtomicBool) -> Result<f64, RenderBenchError> {
        let logical = Size::new(f64::from(size.0), f64::from(size.1));
        let project = parse(&document(size.0, size.1)).map_err(RenderBenchError::Other)?;
        let scene = project
            .scenes
            .first()
            .ok_or_else(|| RenderBenchError::Other("the scene is missing".to_owned()))?;
        self.compositor.resize(logical);
        let list = layout(&project, scene, logical, &self.compositor.media_sizes());

        let begun = Instant::now();
        let mut throughput = Throughput::default();
        let mut seq = 0_u64;
        let result = loop {
            if cancel.load(Ordering::Relaxed) {
                break Err(RenderBenchError::Cancelled);
            }
            let frames = match self.compositor.submit(&list, seq) {
                Ok(frames) => frames,
                Err(error) => break Err(error.into()),
            };
            seq += 1;
            for _ in frames {
                throughput.frame(Instant::now());
            }
            if let Some(fps) = throughput.fps(duration) {
                break Ok(fps);
            }
            if throughput.counted_from.is_none() && begun.elapsed() > duration + PATIENCE {
                break Err(RenderBenchError::Other(format!(
                    "the renderer returned {} frames in {:.0} s",
                    throughput.returned,
                    begun.elapsed().as_secs_f64()
                )));
            }
        };
        // Whatever the outcome, leave no frame in flight for the next size.
        let drained = self.compositor.flush();
        let fps = result?;
        drained?;
        if fps.is_finite() && fps > 0.0 {
            Ok(fps)
        } else {
            Err(RenderBenchError::Other("the renderer returned no frames".to_owned()))
        }
    }
}

impl std::fmt::Debug for RenderBench {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RenderBench")
            .field("adapter", &self.adapter())
            .finish()
    }
}

/// Counts the frames that come back. The first [`WARM_UP_FRAMES`] only start the clock.
#[derive(Debug, Default)]
struct Throughput {
    returned: u64,
    counted: u64,
    /// The time of the warm-up's last frame, where the window starts.
    counted_from: Option<Instant>,
    last: Option<Instant>,
}

impl Throughput {
    /// A frame came back at `now`.
    fn frame(&mut self, now: Instant) {
        self.returned += 1;
        if self.counted_from.is_some() {
            self.counted += 1;
            self.last = Some(now);
        } else if self.returned >= WARM_UP_FRAMES {
            self.counted_from = Some(now);
            self.last = Some(now);
        }
    }

    /// The speed over the window, once it is `duration` long.
    #[expect(clippy::cast_precision_loss, reason = "frame counts are far below 2^52")]
    fn fps(&self, duration: Duration) -> Option<f64> {
        let (first, last) = (self.counted_from?, self.last?);
        let elapsed = last.duration_since(first);
        (elapsed >= duration && !elapsed.is_zero()).then(|| self.counted as f64 / elapsed.as_secs_f64())
    }
}

/// Frames per second at `size` for `duration`, on a compositor opened for this one call. Use
/// [`RenderBench`] to measure several sizes on one device.
pub fn render_fps(
    choice: Option<&str>,
    size: (u32, u32),
    duration: Duration,
    cancel: &AtomicBool,
) -> Result<f64, RenderBenchError> {
    RenderBench::open(choice)?.fps(size, duration, cancel)
}

fn parse(blob: &ProjectBlob) -> Result<Project, String> {
    bridge_project::parse(blob)
        .map(|parsed| parsed.project)
        .map_err(|error| error.to_string())
}

fn id(number: u32) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

fn transform(x: f64, y: f64, width: f64, height: f64) -> Value {
    json!({
        "x": x, "y": y, "width": width, "height": height,
        "scaleX": 1, "scaleY": 1, "rotation": 0, "anchorX": 0.5, "anchorY": 0.5,
        "flipX": false, "flipY": false, "keepAspectRatio": false
    })
}

const SHAPE_SOURCE: u32 = 10;
const TEXT_SOURCE: u32 = 11;

fn element(number: u32, kind: &str, source: u32, rect: [f64; 4], effects: &Value, settings: &Value) -> Value {
    json!({
        "id": id(number), "name": format!("Element {number}"), "parentGroupId": null,
        "transform": transform(rect[0], rect[1], rect[2], rect[3]),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 0.9 },
        "effects": effects,
        "visibility": true, "locked": false,
        "type": kind, "sourceId": id(source), "settings": settings
    })
}

/// The scene of the benchmark at `width` by `height`: a background, eight shapes on a grid (the
/// first two with a gradient, one blurred), and a text box. Everything is placed in fractions of
/// the frame, so a bigger frame has proportionally bigger parts.
pub(crate) fn document(width: u32, height: u32) -> ProjectBlob {
    let (w, h) = (f64::from(width), f64::from(height));
    let colors = [
        "#e11d48", "#2563eb", "#16a34a", "#f59e0b", "#7c3aed", "#0891b2", "#db2777", "#65a30d",
    ];
    let mut elements = Vec::new();
    for (index, color) in (0_u32..).zip(colors) {
        let (column, row) = (f64::from(index % 4), f64::from(index / 4));
        let rect = [w * (0.04 + 0.235 * column), h * (0.06 + 0.36 * row), w * 0.2, h * 0.3];
        let mut settings = json!({
            "shapeType": if index % 2 == 0 { "rectangle" } else { "ellipse" },
            "fillColor": color, "fillOpacity": 1, "strokeColor": "#ffffff", "strokeWidth": 4,
            "cornerRadius": 12, "gradient": null
        });
        if index < 2 {
            settings["gradient"] = json!({
                "type": "linear", "angle": 45,
                "stops": [{ "offset": 0, "color": color }, { "offset": 1, "color": "#ffffff" }]
            });
        }
        let effects = if index == 3 {
            json!([{ "id": id(100), "name": "Blur", "enabled": true, "type": "blur", "parameters": { "radius": 8 } }])
        } else {
            json!([])
        };
        elements.push(element(20 + index, "shape", SHAPE_SOURCE, rect, &effects, &settings));
    }
    elements.push(element(
        40,
        "text",
        TEXT_SOURCE,
        [w * 0.04, h * 0.78, w * 0.92, h * 0.16],
        &json!([]),
        &json!({
            "text": "MoonBase benchmark 0123456789", "fontFamily": "Roboto", "fontSize": h / 12.0,
            "fontWeight": 700, "fontStyle": "normal", "color": "#ffffff", "textAlign": "center",
            "verticalAlign": "middle", "lineHeight": 1.2, "letterSpacing": 0, "wrap": true,
            "overflow": "clip", "maxLines": null, "backgroundColor": "#1e293b", "backgroundOpacity": 1,
            "padding": 8, "strokeColor": null, "strokeWidth": 0, "shadow": null,
            "underline": false, "strikethrough": false, "sizing": "fixed"
        }),
    ));
    let scene = json!({
        "id": id(2), "name": "Benchmark", "settings": { "defaultTransitionId": null },
        "background": { "kind": "color", "color": "#10131a" },
        "elements": elements, "groups": [], "animations": { "onEnter": null, "onExit": null }
    });
    let project = json!({
        "id": id(1), "name": "Benchmark", "type": "broadcast",
        "settings": {
            "video": {},
            "outputProfile": {
                "id": "benchmark", "name": "Benchmark", "width": width, "height": height,
                "frameRate": 60, "originPresetId": null
            },
            "capture": { "frameRate": 60 }, "preview": { "frameRate": null },
            "audio": { "sampleRate": 48_000, "channels": 2 }, "output": {}, "preferences": {}
        },
        "scenes": [scene],
        "sources": [
            { "id": id(SHAPE_SOURCE), "name": "Shape", "type": "shape", "shapeKind": "rect" },
            { "id": id(TEXT_SOURCE), "name": "Text", "type": "text", "content": "MoonBase" }
        ],
        "assets": [],
        "audioMixer": {
            "master": { "volume": 1, "muted": false, "effects": [] }, "channels": [], "presets": [],
            "overlay": {
                "faderDb": 0, "muted": false, "solo": false, "monitoring": "off", "effects": [],
                "maxInstances": 16, "sceneChangePolicy": "continue", "sounds": [], "triggers": []
            }
        },
        "transitions": [],
        "metadata": { "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z" }
    });
    let mut map = Map::new();
    map.insert("formatVersion".to_owned(), json!(4));
    map.insert("project".to_owned(), project);
    ProjectBlob(map)
}

#[cfg(test)]
mod tests {
    use bridge_project::ElementKind;

    use super::*;
    use crate::layout::MetadataSizes;

    #[test]
    fn the_first_frames_only_start_the_clock() {
        let start = Instant::now();
        let mut throughput = Throughput::default();
        // A slow start: ten frames over two seconds, then 50 a second.
        for index in 0..WARM_UP_FRAMES {
            throughput.frame(start + Duration::from_millis(200 * (index + 1)));
        }
        assert_eq!(throughput.fps(Duration::from_secs(1)), None);
        let base = start + Duration::from_millis(2000);
        for index in 1..=50 {
            throughput.frame(base + Duration::from_millis(20 * index));
        }
        let fps = throughput.fps(Duration::from_secs(1)).expect("a full window");
        assert!((fps - 50.0).abs() < 0.01, "{fps}");
        assert_eq!(throughput.fps(Duration::from_secs(2)), None);
    }

    #[test]
    fn the_scene_parses_at_every_size_and_keeps_its_parts() {
        for (width, height) in [(1280, 720), (1920, 1080), (2560, 1440)] {
            let project = parse(&document(width, height)).expect("the document parses");
            let scene = &project.scenes[0];
            let count = |wanted: fn(&ElementKind) -> bool| scene.elements.iter().filter(|e| wanted(&e.kind)).count();
            assert_eq!(count(|kind| matches!(kind, ElementKind::Shape(_))), 8);
            assert_eq!(count(|kind| matches!(kind, ElementKind::Text(_))), 1);
            assert_eq!(
                scene
                    .elements
                    .iter()
                    .filter(|element| !element.effects.is_empty())
                    .count(),
                1
            );
            let frame = Size::new(f64::from(width), f64::from(height));
            let list = layout(&project, scene, frame, &MetadataSizes);
            assert_eq!(list.items.len(), 9);
        }
    }
}
