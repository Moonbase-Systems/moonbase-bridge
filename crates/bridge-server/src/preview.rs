//! `GET /program.mjpeg`: the Program frame, scaled and encoded as a JPEG stream (D13).
//!
//! The renderer scales on the GPU to the widest open client. Encoding runs off the async
//! runtime. A client that asked for less is scaled again here, which is cheap next to 1080p.
//!
//! [`ProgramPreview`] is implemented by the executable around the frame bus. This crate does not
//! depend on the renderer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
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

/// The scene preview (`GET /preview.mjpeg`): the renderer draws it at most 10 times a second, so a
/// client gets no more, and it is half the width of the largest Program preview.
const SCENE_FPS_MAX: u32 = 10;
const SCENE_WIDTH_MAX: u32 = 640;

const BOUNDARY: &str = "frame";

/// One downscaled frame, RGBA, premultiplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewPixels {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Rows top to bottom, 4 bytes per pixel.
    pub rgba: Vec<u8>,
    /// Capture time on the bridge clock, in nanoseconds. `0` when the frame has none.
    pub captured_ns: u64,
    /// When the small picture was ready, on the same clock. `0` when it was not stamped.
    pub ready_ns: u64,
    /// GPU resize time in nanoseconds. `0` when the picture was scaled in memory.
    pub gpu_resize_ns: u64,
    /// Readback time of the small picture in nanoseconds.
    pub readback_ns: u64,
    /// `gpu` or `cpu`.
    pub path: &'static str,
}

impl PreviewPixels {
    /// A memory picture with no measured resize time.
    pub fn memory(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self::prepared(width, height, rgba, 0, 0, 0, 0, "cpu")
    }

    /// A picture with the times the session measured.
    #[expect(
        clippy::too_many_arguments,
        reason = "the times travel with the pixels they describe"
    )]
    pub fn prepared(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        captured_ns: u64,
        ready_ns: u64,
        gpu_resize_ns: u64,
        readback_ns: u64,
        path: &'static str,
    ) -> Self {
        Self {
            width,
            height,
            rgba,
            captured_ns,
            ready_ns,
            gpu_resize_ns,
            readback_ns,
            path,
        }
    }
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
    /// Side of a still, for `/sources/{id}.jpg` only.
    size: Option<u32>,
}

pub(crate) async fn program_mjpeg<A>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    Query(query): Query<PreviewQuery>,
) -> Response {
    let limits = StreamLimits {
        fps_default: FPS_DEFAULT,
        fps_max: FPS_MAX,
        width_max: WIDTH_MAX,
    };
    mjpeg(&state, &headers, &query, state.preview.as_ref(), limits)
}

pub(crate) async fn scene_mjpeg<A>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    Query(query): Query<PreviewQuery>,
) -> Response {
    let limits = StreamLimits {
        fps_default: SCENE_FPS_MAX,
        fps_max: SCENE_FPS_MAX,
        width_max: SCENE_WIDTH_MAX,
    };
    mjpeg(&state, &headers, &query, state.scene_preview.as_ref(), limits)
}

/// What a JPEG stream of renderer frames lets a client ask for.
#[derive(Clone, Copy)]
struct StreamLimits {
    fps_default: u32,
    fps_max: u32,
    width_max: u32,
}

/// The stream both endpoints send, from `source`; `404` without one.
fn mjpeg<A>(
    state: &AppState<A>,
    headers: &HeaderMap,
    query: &PreviewQuery,
    source: Option<&PreviewSource>,
    limits: StreamLimits,
) -> Response {
    if let OriginDecision::Reject(origin) = decide_origin(&state.origins, headers.get(axum::http::header::ORIGIN)) {
        tracing::warn!(origin, "rejected preview origin");
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(preview) = source.map(|source| Arc::clone(&source.0)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let fps = query.fps.unwrap_or(limits.fps_default).clamp(FPS_MIN, limits.fps_max);
    let width = query.width.unwrap_or(WIDTH_DEFAULT).clamp(WIDTH_MIN, limits.width_max);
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
    // Pictures go out on a fixed grid: the time to prepare one, and a timer that fires late, do not
    // add to the period. A picture that takes longer than a period skips to the next slot.
    let mut slots = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    slots.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    futures_util::stream::unfold(
        (watch, shutdown, slots),
        move |(watch, mut shutdown, mut slots)| async move {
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
                    _ = slots.tick() => {}
                }
                let Some(frame) = watch.latest() else {
                    continue;
                };
                let encoded = tokio::task::spawn_blocking(move || encode_jpeg(&frame, width)).await;
                let Ok(Ok(jpeg)) = encoded else {
                    continue;
                };
                return Some((Ok(multipart(&jpeg)), (watch, shutdown, slots)));
            }
        },
    )
}

fn multipart(jpeg: &[u8]) -> Bytes {
    multipart_headers(JPEG_TYPE, jpeg, &[])
}

/// Content type of a JPEG part.
const JPEG_TYPE: &str = "image/jpeg";
/// Content type of a raw part: tight RGBA rows, top to bottom, size in `X-Moonbase-Width/Height`.
pub(crate) const RGBA_TYPE: &str = "application/x-moonbase-rgba";

/// One part. `headers` are extra lines (`Name: value`) Studio uses for the size and the age of
/// the frame.
fn multipart_headers(content_type: &str, body: &[u8], headers: &[(&str, String)]) -> Bytes {
    let mut header = format!(
        "--{BOUNDARY}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        header.push_str(name);
        header.push_str(": ");
        header.push_str(value);
        header.push_str("\r\n");
    }
    header.push_str("\r\n");
    let mut bytes = Vec::with_capacity(header.len() + body.len() + 2);
    bytes.extend_from_slice(header.as_bytes());
    bytes.extend_from_slice(body);
    bytes.extend_from_slice(b"\r\n");
    Bytes::from(bytes)
}

/// JPEG of `frame`, scaled to `width` when the GPU copy is wider.
pub(crate) fn encode_jpeg(frame: &PreviewPixels, width: u32) -> Result<Vec<u8>, String> {
    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| "preview frame has the wrong number of bytes".to_owned())?;
    let fitted = if frame.width == width {
        image
    } else {
        let height = preview_height(frame.width, frame.height, width);
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
    };
    encode_rgba(fitted)
}

fn encode_rgba(image: image::RgbaImage) -> Result<Vec<u8>, String> {
    let rgb = image::DynamicImage::ImageRgba8(image).into_rgb8();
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

/// How a source preview travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceFormat {
    /// `/sources/{id}.mjpeg`: JPEG parts. Works over any network.
    Jpeg,
    /// `/sources/{id}.rgba`: the small picture as it came off the GPU, not encoded. Meant for
    /// Studio on the same computer: about 2 MB a frame at 960x540, no JPEG work on either side.
    Rgba,
}

impl SourceFormat {
    /// Splits `{id}.mjpeg` or `{id}.rgba`.
    pub(crate) fn split(file: &str) -> Option<(&str, Self)> {
        if let Some(id) = file.strip_suffix(".mjpeg") {
            return Some((id, Self::Jpeg));
        }
        file.strip_suffix(".rgba").map(|id| (id, Self::Rgba))
    }

    const fn tag(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Rgba => "rgba",
        }
    }
}

/// Defaults of `GET /sources/{sourceId}.mjpeg`.
const SOURCE_FPS_DEFAULT: u32 = 30;
/// A client cannot ask for more than this. 60 is the smooth editor mode, not an unbounded rate.
const SOURCE_FPS_MAX: u32 = 60;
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

    /// Tells the session what this client wants. The default ignores it.
    fn configure(&self, _width: u32, _fps: u32) {}

    /// Readbacks skipped because the previous one was still on the GPU.
    fn skipped_readbacks(&self) -> u64 {
        0
    }
}

/// Where `GET /sources/{sourceId}.mjpeg` finds sources.
pub trait SourcePreviews: Send + Sync {
    /// Starts a client for `source_id`, the id the loaded project gives the source.
    ///
    /// # Errors
    /// [`SourcePreviewError::NotFound`] and [`SourcePreviewError::Busy`].
    fn open(&self, source_id: &str) -> Result<Box<dyn SourceWatch>, SourcePreviewError>;

    /// Starts a client that lives for one picture about `width` pixels wide. It does not count in
    /// the limit of open previews. `None` for a source [`Self::open`] does not find.
    fn still(&self, source_id: &str, width: u32) -> Option<Box<dyn SourceWatch>>;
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

/// One part (headers and body) already built for a source at a width. Another client of the same
/// frame and format reuses it.
#[derive(Debug, Clone)]
struct CachedJpeg {
    seq: u64,
    width: u32,
    jpeg: Bytes,
}

/// Counters for `runtime.stats.previews`.
#[derive(Debug, Default)]
pub struct PreviewMeter {
    open: AtomicU32,
    encode_ns: AtomicU64,
    encoded: AtomicU64,
    dropped: AtomicU64,
    /// Raw RGBA parts sent (they are not encoded, so they do not count in `encoded`).
    sent_raw: AtomicU64,
    /// New source sequences the preview tasks noticed.
    noticed: AtomicU64,
    delivery_ns: AtomicU64,
    deliveries: AtomicU64,
    gpu_resize_ns: AtomicU64,
    gpu_resizes: AtomicU64,
    readback_ns: AtomicU64,
    readbacks: AtomicU64,
    skipped: AtomicU64,
    last_height: AtomicU32,
    last_path: Mutex<Option<String>>,
    clients: Mutex<Vec<OpenClient>>,
    next_client: AtomicU64,
    cache: Mutex<HashMap<String, CachedJpeg>>,
}

#[derive(Debug, Clone, Copy)]
struct OpenClient {
    id: u64,
    fps: u32,
    width: u32,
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

    /// The highest fps and width among open clients.
    pub fn request(&self) -> (u32, u32) {
        let clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        let fps = clients.iter().map(|client| client.fps).max().unwrap_or(0);
        let width = clients.iter().map(|client| client.width).max().unwrap_or(0);
        (fps, width)
    }

    /// Records resize and readback times from a picture that is about to be encoded.
    pub fn note_prepared(&self, frame: &PreviewPixels) {
        if frame.gpu_resize_ns > 0 {
            self.gpu_resize_ns.fetch_add(frame.gpu_resize_ns, Ordering::Relaxed);
            self.gpu_resizes.fetch_add(1, Ordering::Relaxed);
        }
        if frame.readback_ns > 0 {
            self.readback_ns.fetch_add(frame.readback_ns, Ordering::Relaxed);
            self.readbacks.fetch_add(1, Ordering::Relaxed);
        }
        self.last_height.store(frame.height, Ordering::Relaxed);
        *self.last_path.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame.path.to_owned());
    }

    /// Adds readbacks this client noticed the session skip.
    pub fn add_skipped(&self, count: u64) {
        self.skipped.fetch_add(count, Ordering::Relaxed);
    }

    /// Resize time, readback time, skipped readbacks, height, and path.
    pub fn prepare_totals(&self) -> (u64, u64, u64, u64, u64, u32, Option<String>) {
        (
            self.gpu_resize_ns.load(Ordering::Relaxed),
            self.gpu_resizes.load(Ordering::Relaxed),
            self.readback_ns.load(Ordering::Relaxed),
            self.readbacks.load(Ordering::Relaxed),
            self.skipped.load(Ordering::Relaxed),
            self.last_height.load(Ordering::Relaxed),
            self.last_path.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        )
    }

    /// Raw RGBA parts sent since the start.
    pub fn raw_totals(&self) -> u64 {
        self.sent_raw.load(Ordering::Relaxed)
    }

    /// Source sequences noticed, and deliveries with the time they took, both since the start.
    pub fn delivery_totals(&self) -> (u64, u64, u64) {
        (
            self.noticed.load(Ordering::Relaxed),
            self.delivery_ns.load(Ordering::Relaxed),
            self.deliveries.load(Ordering::Relaxed),
        )
    }

    fn opened(self: &Arc<Self>, fps: u32, width: u32) -> OpenGuard {
        self.open.fetch_add(1, Ordering::Relaxed);
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        self.clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(OpenClient { id, fps, width });
        OpenGuard {
            meter: Arc::clone(self),
            id,
        }
    }

    fn cached(&self, source_id: &str, seq: u64, width: u32) -> Option<Bytes> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let hit = cache.get(source_id)?;
        (hit.seq == seq && hit.width == width).then(|| hit.jpeg.clone())
    }

    fn store_jpeg(&self, source_id: &str, seq: u64, width: u32, jpeg: Bytes) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let replace = cache.get(source_id).is_none_or(|hit| seq >= hit.seq);
        if replace {
            cache.insert(source_id.to_owned(), CachedJpeg { seq, width, jpeg });
        }
    }
}

/// Counts one open stream while it lives.
struct OpenGuard {
    meter: Arc<PreviewMeter>,
    id: u64,
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.meter.open.fetch_sub(1, Ordering::Relaxed);
        self.meter
            .clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|client| client.id != self.id);
    }
}

/// Clamps a requested source-preview rate. Omitted requests use [`SOURCE_FPS_DEFAULT`].
pub(crate) fn clamp_source_preview_fps(fps: Option<u32>) -> u32 {
    fps.unwrap_or(SOURCE_FPS_DEFAULT).clamp(FPS_MIN, SOURCE_FPS_MAX)
}

/// A preview sends a JPEG only for a sequence it has not sent, and never faster than `period`.
/// The same sequence is not sent again to pretend the rate is higher than the source.
///
/// `due` is the next slot of a fixed schedule (see [`next_preview_slot`]). A frame up to a quarter
/// period early takes it: frames arrive on the capture clock, and a strict test dropped every
/// other one when both clocks ran at the same rate.
pub(crate) fn should_send_preview(
    newest: Option<u64>,
    last_sent: Option<u64>,
    due: Option<Instant>,
    now: Instant,
    period: Duration,
) -> bool {
    let Some(newest) = newest else {
        return false;
    };
    if last_sent == Some(newest) {
        return false;
    }
    due.is_none_or(|due| now + period / 4 >= due)
}

/// The slot after one taken at `now`. A long pause starts a new schedule instead of a burst.
pub(crate) fn next_preview_slot(due: Option<Instant>, now: Instant, period: Duration) -> Instant {
    let next = due.map_or(now + period, |due| due + period);
    if next + period / 4 <= now { now + period } else { next }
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
    let Some(previews) = state.source_previews.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(source_id) = file.strip_suffix(".jpg") {
        return source_still(previews.source.as_ref(), source_id, query.size).await;
    }
    let Some((source_id, format)) = SourceFormat::split(&file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let watch = match previews.source.open(source_id) {
        Ok(watch) => watch,
        Err(SourcePreviewError::NotFound) => return StatusCode::NOT_FOUND.into_response(),
        Err(SourcePreviewError::Busy) => {
            return (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "1")]).into_response();
        }
    };
    let fps = clamp_source_preview_fps(query.fps);
    let width = query.width.unwrap_or(WIDTH_DEFAULT).clamp(WIDTH_MIN, WIDTH_MAX);
    watch.configure(width, fps);
    let guard = previews.meter.opened(fps, width);
    let stream = source_chunks(
        // Raw and JPEG clients of one source keep their own cached part.
        format!("{source_id}#{}", format.tag()),
        Arc::from(watch),
        guard,
        previews.meter,
        fps,
        width,
        format,
        state.shutdown.clone(),
    );
    (
        [(CONTENT_TYPE, format!("multipart/x-mixed-replace; boundary={BOUNDARY}"))],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

/// Side of a still in pixels: a key of the Commander deck by default.
const STILL_DEFAULT: u32 = 128;
const STILL_MIN: u32 = 64;
const STILL_MAX: u32 = 512;
/// How long a still waits for a frame newer than the one the capture already has. A preview that
/// closed a while ago leaves its last picture behind, and a screen that does not change has no
/// newer one.
const STILL_FRESH: Duration = Duration::from_millis(200);
/// How long a still waits for the first frame of a source that had to be opened.
const STILL_FIRST: Duration = Duration::from_secs(2);

/// `GET /sources/{sourceId}.jpg`: one picture, the middle square of the frame.
async fn source_still(previews: &dyn SourcePreviews, source_id: &str, size: Option<u32>) -> Response {
    let size = size.unwrap_or(STILL_DEFAULT).clamp(STILL_MIN, STILL_MAX);
    // Twice the side: the height of a 16:9 frame then still covers the square.
    let width = (size * 2).max(WIDTH_MIN);
    let Some(watch) = previews.still(source_id, width) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let old = watch.newest();
    let asked = Instant::now();
    loop {
        let newest = watch.newest();
        let waited = asked.elapsed();
        if newest.is_some() && (newest != old || waited >= STILL_FRESH) {
            break;
        }
        if waited >= STILL_FIRST {
            return (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "1")]).into_response();
        }
        tokio::time::sleep(SOURCE_POLL).await;
    }
    let jpeg = tokio::task::spawn_blocking(move || {
        let (_, frame) = watch.latest(width)?;
        encode_square(frame, size)
            .inspect_err(|error| tracing::warn!(%error, "cannot encode a still"))
            .ok()
    })
    .await;
    match jpeg {
        Ok(Some(jpeg)) => ([(CONTENT_TYPE, JPEG_TYPE), (CACHE_CONTROL, "no-store")], jpeg).into_response(),
        _ => (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "1")]).into_response(),
    }
}

/// JPEG of the middle square of `frame`, `size` pixels on a side.
fn encode_square(frame: PreviewPixels, size: u32) -> Result<Vec<u8>, String> {
    let mut image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
        .ok_or_else(|| "preview frame has the wrong number of bytes".to_owned())?;
    let edge = frame.width.min(frame.height);
    let (left, top) = ((frame.width - edge) / 2, (frame.height - edge) / 2);
    let square = image::imageops::crop(&mut image, left, top, edge, edge).to_image();
    let fitted = image::imageops::resize(&square, size, size, image::imageops::FilterType::Triangle);
    encode_rgba(fitted)
}

/// Sends a JPEG (or raw RGBA) for every new frame, at most `fps` a second. Nothing is queued: a client that
/// does not read stops the stream from asking for frames, and a slow encode skips frames.
#[expect(clippy::too_many_lines, reason = "the stream loop is one state machine")]
#[expect(
    clippy::too_many_arguments,
    reason = "the stream owns everything it needs to run alone"
)]
fn source_chunks(
    cache_key: String,
    watch: Arc<dyn SourceWatch>,
    guard: OpenGuard,
    meter: Arc<PreviewMeter>,
    fps: u32,
    width: u32,
    format: SourceFormat,
    shutdown: watch::Receiver<bool>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    let period = Duration::from_secs(1) / fps.max(1);
    let source_id = cache_key;
    let content_type = match format {
        SourceFormat::Jpeg => JPEG_TYPE,
        SourceFormat::Rgba => RGBA_TYPE,
    };
    let state = (
        source_id,
        watch,
        guard,
        meter,
        None::<u64>,
        None::<Instant>,
        None::<(u64, Instant)>,
        shutdown,
        0_u64,
    );
    futures_util::stream::unfold(
        state,
        move |(source_id, watch, guard, meter, mut last, mut due_at, mut noticed, mut shutdown, mut seen_skipped)| async move {
            loop {
                if *shutdown.borrow() {
                    return None;
                }
                let now = Instant::now();
                if let Some(seq) = watch.newest()
                    && noticed.is_none_or(|(seen, _)| seq != seen)
                {
                    if noticed.is_some() {
                        meter.noticed.fetch_add(1, Ordering::Relaxed);
                    }
                    noticed = Some((seq, now));
                }
                // Never faster than `fps`. A sequence that was already sent is not sent again.
                let earliest = due_at.map_or_else(Instant::now, |due| due.checked_sub(period / 4).unwrap_or(due));
                let wait = earliest.saturating_duration_since(now).max(SOURCE_POLL);
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return None;
                        }
                    }
                    () = tokio::time::sleep(wait) => {}
                }
                let newest = watch.newest();
                if !should_send_preview(newest, last, due_at, Instant::now(), period) {
                    continue;
                }
                let Some(seq) = newest else {
                    continue;
                };
                // The period runs from when this frame was picked, so encode time does not
                // stretch it.
                let picked = Instant::now();
                if let Some(part) = meter.cached(&source_id, seq, width) {
                    last = Some(seq);
                    due_at = Some(next_preview_slot(due_at, picked, period));
                    note_delivery(&meter, noticed, seq);
                    return Some((
                        Ok(part),
                        (
                            source_id,
                            watch,
                            guard,
                            meter,
                            last,
                            due_at,
                            noticed,
                            shutdown,
                            seen_skipped,
                        ),
                    ));
                }
                let seen = last;
                let worker = Arc::clone(&watch);
                let work = tokio::task::spawn_blocking(move || {
                    let (seq, frame) = worker.latest(width)?;
                    if seen == Some(seq) {
                        return None;
                    }
                    let mut frame = frame;
                    let begin = Instant::now();
                    let body = match format {
                        SourceFormat::Jpeg => Bytes::from(encode_jpeg(&frame, frame.width).ok()?),
                        // No copy: the pixels move into the part.
                        SourceFormat::Rgba => Bytes::from(std::mem::take(&mut frame.rgba)),
                    };
                    Some((seq, frame, body, begin.elapsed()))
                })
                .await;
                let Ok(Some((seq, frame, body, took))) = work else {
                    continue;
                };
                if let Some(before) = last {
                    meter
                        .dropped
                        .fetch_add(seq.saturating_sub(before).saturating_sub(1), Ordering::Relaxed);
                }
                meter.note_prepared(&frame);
                let skipped_now = watch.skipped_readbacks();
                meter.add_skipped(skipped_now.saturating_sub(seen_skipped));
                seen_skipped = skipped_now;
                last = Some(seq);
                if format == SourceFormat::Jpeg {
                    meter
                        .encode_ns
                        .fetch_add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
                    meter.encoded.fetch_add(1, Ordering::Relaxed);
                } else {
                    meter.sent_raw.fetch_add(1, Ordering::Relaxed);
                }
                due_at = Some(next_preview_slot(due_at, picked, period));
                note_delivery(&meter, noticed, seq);
                let part = multipart_headers(
                    content_type,
                    &body,
                    &[
                        ("X-Moonbase-Width", frame.width.to_string()),
                        ("X-Moonbase-Height", frame.height.to_string()),
                        ("X-Moonbase-Seq", seq.to_string()),
                        ("X-Moonbase-Captured-Ns", frame.captured_ns.to_string()),
                        ("X-Moonbase-Ready-Ns", frame.ready_ns.to_string()),
                        ("X-Moonbase-Path", frame.path.to_owned()),
                    ],
                );
                meter.store_jpeg(&source_id, seq, width, part.clone());
                return Some((
                    Ok(part),
                    (
                        source_id,
                        watch,
                        guard,
                        meter,
                        last,
                        due_at,
                        noticed,
                        shutdown,
                        seen_skipped,
                    ),
                ));
            }
        },
    )
}

fn note_delivery(meter: &PreviewMeter, noticed: Option<(u64, Instant)>, seq: u64) {
    let Some((seen, at)) = noticed else {
        return;
    };
    if seen != seq {
        return;
    }
    meter.delivery_ns.fetch_add(
        u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    meter.deliveries.fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::body::Bytes;
    use futures_util::StreamExt;

    use super::{
        PreviewMeter, PreviewPixels, PreviewWatch, clamp_source_preview_fps, encode_jpeg, next_preview_slot,
        preview_chunks, should_send_preview,
    };

    fn count_sends(source_every: Duration, period: Duration, seconds: u64) -> u32 {
        let start = Instant::now();
        let mut now = start;
        let end = start + Duration::from_secs(seconds);
        let mut seq = 0_u64;
        let mut next_source = start;
        let mut last = None;
        let mut due_at = None;
        let mut sends = 0_u32;
        while now < end {
            if now >= next_source {
                seq += 1;
                next_source += source_every;
            }
            if should_send_preview(Some(seq), last, due_at, now, period) {
                last = Some(seq);
                due_at = Some(next_preview_slot(due_at, now, period));
                sends += 1;
            }
            now += Duration::from_millis(1);
        }
        sends
    }

    #[test]
    fn requested_preview_rate_defaults_to_30_and_stops_at_60() {
        assert_eq!(clamp_source_preview_fps(None), 30);
        assert_eq!(clamp_source_preview_fps(Some(15)), 15);
        assert_eq!(clamp_source_preview_fps(Some(60)), 60);
        assert_eq!(clamp_source_preview_fps(Some(1_000)), 60);
        assert_eq!(clamp_source_preview_fps(Some(0)), 1);
    }

    #[test]
    fn a_30_preview_of_a_60_source_sends_about_30_new_frames() {
        let sends = count_sends(Duration::from_millis(16), Duration::from_millis(33), 2);
        assert!((50..=70).contains(&sends), "sends {sends}");
    }

    #[test]
    fn a_60_preview_of_a_60_source_sends_about_60_new_frames() {
        let sends = count_sends(Duration::from_millis(16), Duration::from_millis(16), 2);
        assert!((100..=130).contains(&sends), "sends {sends}");
    }

    #[test]
    fn a_60_preview_does_not_invent_frames_the_30_source_never_delivered() {
        let sends = count_sends(Duration::from_millis(33), Duration::from_millis(16), 2);
        assert!((50..=70).contains(&sends), "sends {sends}");
    }

    #[test]
    fn a_15_preview_of_a_60_source_sends_about_15() {
        let sends = count_sends(Duration::from_millis(16), Duration::from_millis(66), 2);
        assert!((24..=36).contains(&sends), "sends {sends}");
    }

    #[test]
    fn one_encoded_frame_serves_every_client_of_that_source() {
        let meter = PreviewMeter::default();
        assert!(meter.cached("src", 1, 960).is_none());
        meter.store_jpeg("src", 1, 960, Bytes::from_static(b"jpeg"));
        assert_eq!(meter.cached("src", 1, 960).as_deref(), Some(b"jpeg".as_slice()));
        assert!(meter.cached("other", 1, 960).is_none());
        assert!(meter.cached("src", 1, 640).is_none());
        assert!(meter.cached("src", 2, 960).is_none());
    }

    /// A picture that takes `cost` to prepare, like a JPEG on a slow machine.
    struct SlowPicture {
        cost: Duration,
    }

    impl PreviewWatch for SlowPicture {
        fn latest(&self) -> Option<Arc<PreviewPixels>> {
            std::thread::sleep(self.cost);
            Some(Arc::new(PreviewPixels::memory(2, 2, vec![255; 16])))
        }
    }

    #[tokio::test]
    async fn preparing_a_program_picture_does_not_slow_the_preview() {
        let (_stop, shutdown) = tokio::sync::watch::channel(false);
        let watch = Box::new(SlowPicture {
            cost: Duration::from_millis(50),
        });
        let mut chunks = std::pin::pin!(preview_chunks(watch, 10, 160, shutdown));
        let started = Instant::now();
        for _ in 0..10 {
            chunks.next().await.expect("open").expect("chunk");
        }
        let took = started.elapsed();
        // Ten periods of 100 ms. Period plus cost would be 1.5 s.
        assert!(took >= Duration::from_millis(950), "faster than asked for: {took:?}");
        assert!(took < Duration::from_millis(1300), "the cost adds up: {took:?}");
    }

    #[test]
    fn the_same_sequence_is_not_sent_twice() {
        let now = Instant::now();
        assert!(!should_send_preview(
            Some(4),
            Some(4),
            Some(now),
            now,
            Duration::from_millis(1)
        ));
        assert!(!should_send_preview(None, None, None, now, Duration::from_millis(1)));
    }

    #[test]
    fn encoding_a_preview_frame_stays_off_any_program_clock() {
        let width = 960;
        let height = 540;
        let mut rgba = vec![0_u8; (width * height * 4) as usize];
        for (index, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            pixel[0] = u8::try_from(index & 0xff).unwrap_or(0);
            pixel[1] = 40;
            pixel[2] = 80;
            pixel[3] = 255;
        }
        let frame = PreviewPixels::memory(width, height, rgba);
        let started = Instant::now();
        let jpeg = encode_jpeg(&frame, width).expect("jpeg");
        let took = started.elapsed();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(took < Duration::from_millis(500), "encode took {took:?}");
        eprintln!(
            "preview jpeg {width}x{height} encoded in {took:?}, {} bytes",
            jpeg.len()
        );
    }
}
