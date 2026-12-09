//! `GET /program.mjpeg`: the Program frame, scaled and encoded as a JPEG stream (D13).
//!
//! The renderer scales on the GPU to the widest open client. Encoding runs off the async
//! runtime. A client that asked for less is scaled again here, which is cheap next to 1080p.
//!
//! [`ProgramPreview`] is implemented by the executable around the frame bus. This crate does not
//! depend on the renderer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tokio::sync::watch;

use crate::server::{AppState, OriginDecision, decide_origin};

/// JPEG quality. The monitor is small; this keeps the CPU cost flat.
const JPEG_QUALITY: u8 = 75;

/// Default and limits from D13.
const FPS_DEFAULT: u32 = 5;
const FPS_MIN: u32 = 1;
const FPS_MAX: u32 = 15;
const WIDTH_DEFAULT: u32 = 640;
const WIDTH_MIN: u32 = 160;
const WIDTH_MAX: u32 = 1280;

const BOUNDARY: &str = "frame";

/// One downscaled Program frame, RGBA, premultiplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewPixels {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Rows top to bottom, 4 bytes per pixel.
    pub rgba: Vec<u8>,
}

/// One monitor client. Dropping it tells the renderer it may sleep.
pub trait PreviewWatch: Send {
    /// The newest preview, or `None` until the renderer has drawn one.
    fn latest(&self) -> Option<Arc<PreviewPixels>>;
}

/// `Config` can stay `Debug` without naming the renderer type.
#[derive(Clone)]
pub struct PreviewSource(pub Arc<dyn ProgramPreview>);

impl std::fmt::Debug for PreviewSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("preview")
    }
}

/// Where `GET /program.mjpeg` reads frames.
pub trait ProgramPreview: Send + Sync {
    /// Wakes the renderer and asks for a preview at least `width` pixels wide.
    fn watch(&self, width: u32) -> Box<dyn PreviewWatch>;
}

#[derive(Debug, Deserialize)]
pub(crate) struct PreviewQuery {
    fps: Option<u32>,
    width: Option<u32>,
}

pub(crate) async fn program_mjpeg<A>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    Query(query): Query<PreviewQuery>,
) -> Response {
    if let OriginDecision::Reject(origin) = decide_origin(&state.origins, headers.get(axum::http::header::ORIGIN)) {
        tracing::warn!(origin, "rejected preview origin");
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(preview) = state.preview.clone().map(|source| source.0) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let fps = query.fps.unwrap_or(FPS_DEFAULT).clamp(FPS_MIN, FPS_MAX);
    let width = query.width.unwrap_or(WIDTH_DEFAULT).clamp(WIDTH_MIN, WIDTH_MAX);
    let watch = preview.watch(width);
    let body = axum::body::Body::from_stream(preview_chunks(watch, fps, width, state.shutdown.clone()));
    (
        [(CONTENT_TYPE, format!("multipart/x-mixed-replace; boundary={BOUNDARY}"))],
        body,
    )
        .into_response()
}

fn preview_chunks(
    watch: Box<dyn PreviewWatch>,
    fps: u32,
    width: u32,
    shutdown: watch::Receiver<bool>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    let period = Duration::from_secs(1) / fps;
    futures_util::stream::unfold((watch, shutdown), move |(watch, mut shutdown)| async move {
        loop {
            if *shutdown.borrow() {
                return None;
            }
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return None;
                    }
                }
                () = tokio::time::sleep(period) => {}
            }
            let Some(frame) = watch.latest() else {
                continue;
            };
            let encoded = tokio::task::spawn_blocking(move || encode_jpeg(&frame, width)).await;
            let Ok(Ok(jpeg)) = encoded else {
                continue;
            };
            return Some((Ok(multipart(&jpeg)), (watch, shutdown)));
        }
    })
}

fn multipart(jpeg: &[u8]) -> Bytes {
    let header = format!(
        "--{BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        jpeg.len()
    );
    let mut bytes = Vec::with_capacity(header.len() + jpeg.len() + 2);
    bytes.extend_from_slice(header.as_bytes());
    bytes.extend_from_slice(jpeg);
    bytes.extend_from_slice(b"\r\n");
    Bytes::from(bytes)
}

/// JPEG of `frame`, scaled to `width` when the GPU copy is wider.
fn encode_jpeg(frame: &PreviewPixels, width: u32) -> Result<Vec<u8>, String> {
    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| "preview frame has the wrong number of bytes".to_owned())?;
    let fitted = if frame.width == width {
        image
    } else {
        let height = preview_height(frame.width, frame.height, width);
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
    };
    let rgb = image::DynamicImage::ImageRgba8(fitted).into_rgb8();
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY);
    encoder
        .encode(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn preview_height(source_width: u32, source_height: u32, width: u32) -> u32 {
    let source_width = source_width.max(1);
    u32::try_from((u64::from(width) * u64::from(source_height)) / u64::from(source_width))
        .unwrap_or(1)
        .max(1)
}

// ---- Source previews (D8) ----

/// Defaults of `GET /sources/{sourceId}.mjpeg`.
const SOURCE_FPS_DEFAULT: u32 = 15;
const SOURCE_FPS_MAX: u32 = 30;
/// How often the stream looks for a new frame. A frame waits at most this long to be encoded.
const SOURCE_POLL: Duration = Duration::from_millis(5);

/// Why a source preview cannot open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourcePreviewError {
    /// The project has no such source, or it is not a kind that can be previewed. `404`.
    NotFound,
    /// Too many previews are open. `503` with `Retry-After`.
    Busy,
}

/// One source preview client. Dropping it releases the capture.
pub trait SourceWatch: Send + Sync {
    /// Number of the newest frame, `None` until there is one. Cheap: the stream asks often.
    fn newest(&self) -> Option<u64>;

    /// The newest frame, scaled to at most `width` pixels, with the number the capture gave it.
    /// `None` until the source has delivered one. Runs on a blocking thread.
    fn latest(&self, width: u32) -> Option<(u64, PreviewPixels)>;
}

/// Where `GET /sources/{sourceId}.mjpeg` finds sources.
pub trait SourcePreviews: Send + Sync {
    /// Starts a client for `source_id`, the id the loaded project gives the source.
    ///
    /// # Errors
    /// [`SourcePreviewError::NotFound`] and [`SourcePreviewError::Busy`].
    fn open(&self, source_id: &str) -> Result<Box<dyn SourceWatch>, SourcePreviewError>;
}

/// What the executable gives [`Config`](crate::Config) for source previews.
#[derive(Clone)]
pub struct SourcePreviewSource {
    /// Finds and opens sources.
    pub source: Arc<dyn SourcePreviews>,
    /// Counts what `runtime.stats.previews` reports.
    pub meter: Arc<PreviewMeter>,
}

impl std::fmt::Debug for SourcePreviewSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("source previews")
    }
}

/// Counters for `runtime.stats.previews`.
#[derive(Debug, Default)]
pub struct PreviewMeter {
    open: AtomicU32,
    encode_ns: AtomicU64,
    encoded: AtomicU64,
    dropped: AtomicU64,
}

impl PreviewMeter {
    /// Streams open now.
    pub fn open(&self) -> u32 {
        self.open.load(Ordering::Relaxed)
    }

    /// Total time spent scaling and encoding, in nanoseconds, and the frames it covers. The
    /// sampler takes differences to get a mean over the last second.
    pub fn encode_totals(&self) -> (u64, u64) {
        (
            self.encode_ns.load(Ordering::Relaxed),
            self.encoded.load(Ordering::Relaxed),
        )
    }

    /// Frames the capture delivered that no preview encoded, since the start.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn opened(self: &Arc<Self>) -> OpenGuard {
        self.open.fetch_add(1, Ordering::Relaxed);
        OpenGuard(Arc::clone(self))
    }
}

/// Counts one open stream while it lives.
struct OpenGuard(Arc<PreviewMeter>);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) async fn source_mjpeg<A>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    Path(file): Path<String>,
    Query(query): Query<PreviewQuery>,
) -> Response {
    if let OriginDecision::Reject(origin) = decide_origin(&state.origins, headers.get(axum::http::header::ORIGIN)) {
        tracing::warn!(origin, "rejected preview origin");
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(source_id) = file.strip_suffix(".mjpeg") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(previews) = state.source_previews.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let watch = match previews.source.open(source_id) {
        Ok(watch) => watch,
        Err(SourcePreviewError::NotFound) => return StatusCode::NOT_FOUND.into_response(),
        Err(SourcePreviewError::Busy) => {
            return (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "1")]).into_response();
        }
    };
    let fps = query.fps.unwrap_or(SOURCE_FPS_DEFAULT).clamp(FPS_MIN, SOURCE_FPS_MAX);
    let width = query.width.unwrap_or(WIDTH_DEFAULT).clamp(WIDTH_MIN, WIDTH_MAX);
    let guard = previews.meter.opened();
    let stream = source_chunks(
        Arc::from(watch),
        guard,
        previews.meter,
        fps,
        width,
        state.shutdown.clone(),
    );
    (
        [(CONTENT_TYPE, format!("multipart/x-mixed-replace; boundary={BOUNDARY}"))],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

/// Sends a JPEG for every new frame, at most `fps` a second. Nothing is queued: a client that
/// does not read stops the stream from asking for frames, and a slow encode skips frames.
fn source_chunks(
    watch: Arc<dyn SourceWatch>,
    guard: OpenGuard,
    meter: Arc<PreviewMeter>,
    fps: u32,
    width: u32,
    shutdown: watch::Receiver<bool>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    let period = Duration::from_secs(1) / fps;
    let state = (watch, guard, meter, None::<u64>, None::<Instant>, shutdown);
    futures_util::stream::unfold(
        state,
        move |(watch, guard, meter, mut last, mut sent_at, mut shutdown)| async move {
            loop {
                if *shutdown.borrow() {
                    return None;
                }
                // Never faster than `fps`, but as soon as a new frame is there after that, so the
                // preview lags the capture by one encode, not by a whole period.
                let earliest = sent_at.map_or_else(Instant::now, |at| at + period);
                let wait = earliest.saturating_duration_since(Instant::now()).max(SOURCE_POLL);
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return None;
                        }
                    }
                    () = tokio::time::sleep(wait) => {}
                }
                if watch.newest().is_none() || watch.newest() == last {
                    continue;
                }
                let seen = last;
                let worker = Arc::clone(&watch);
                let work = tokio::task::spawn_blocking(move || {
                    let begin = Instant::now();
                    let (seq, frame) = worker.latest(width)?;
                    if seen == Some(seq) {
                        return None;
                    }
                    let jpeg = encode_jpeg(&frame, frame.width).ok()?;
                    Some((seq, jpeg, begin.elapsed()))
                })
                .await;
                let Ok(Some((seq, jpeg, took))) = work else {
                    continue;
                };
                if let Some(before) = last {
                    meter
                        .dropped
                        .fetch_add(seq.saturating_sub(before).saturating_sub(1), Ordering::Relaxed);
                }
                last = Some(seq);
                meter
                    .encode_ns
                    .fetch_add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
                meter.encoded.fetch_add(1, Ordering::Relaxed);
                sent_at = Some(Instant::now());
                return Some((Ok(multipart(&jpeg)), (watch, guard, meter, last, sent_at, shutdown)));
            }
        },
    )
}
