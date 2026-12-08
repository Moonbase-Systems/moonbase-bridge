//! `GET /program.mjpeg`: the Program frame, scaled and encoded as a JPEG stream (D13).
//!
//! The renderer scales on the GPU to the widest open client. Encoding runs off the async
//! runtime. A client that asked for less is scaled again here, which is cheap next to 1080p.
//!
//! [`ProgramPreview`] is implemented by the executable around the frame bus. This crate does not
//! depend on the renderer.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::header::CONTENT_TYPE;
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
