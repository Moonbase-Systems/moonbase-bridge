//! `GET /director/cameras/{cameraId}.rgba|.jpg`: the newest picture of a studio camera, for the
//! director plugin (`docs/director-plugins.md`).
//!
//! The picture is scaled on a blocking thread of the request, so Program never waits for it.

use std::fmt;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ORIGIN};
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::app::Application;
use crate::preview::{PreviewPixels, encode_jpeg};
use crate::server::{AppState, OriginDecision, decide_origin};

/// Narrowest and widest picture a request may ask for.
const WIDTHS: std::ops::RangeInclusive<u32> = 64..=640;

/// One picture of a camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraPicture {
    /// Grows with each new picture of the camera.
    pub seq: u64,
    /// How long ago it was captured, in milliseconds.
    pub age_ms: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tight RGBA rows, top to bottom.
    pub rgba: Vec<u8>,
}

/// What a request for a camera finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraAnswer {
    /// No such camera, or nobody asked for pictures: `404`.
    Unknown,
    /// No picture now: `204`.
    NotNow,
    /// `200`.
    Picture(CameraPicture),
}

/// Where the pictures come from. Called on a blocking thread: it may scale.
pub trait DirectorCameras: Send + Sync {
    /// The newest picture of `camera_id`, at most `width` wide. Without a width the one the
    /// plugin's manifest asked for.
    fn picture(&self, camera_id: &str, width: Option<u32>) -> CameraAnswer;
}

/// [`DirectorCameras`] in [`crate::Config`].
#[derive(Clone)]
pub struct DirectorCameraSource(pub Arc<dyn DirectorCameras>);

impl fmt::Debug for DirectorCameraSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DirectorCameraSource")
    }
}

pub(crate) async fn director_camera<A: Application>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    Path(file): Path<String>,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    if let OriginDecision::Reject(origin) = decide_origin(&state.origins, headers.get(ORIGIN)) {
        tracing::warn!(origin, "rejected camera picture origin");
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(cameras) = state.director_cameras.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (id, jpeg) = match file.rsplit_once('.') {
        Some((id, "rgba")) => (id.to_owned(), false),
        Some((id, "jpg")) => (id.to_owned(), true),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let width = query
        .iter()
        .find(|(key, _)| key == "width")
        .and_then(|(_, value)| value.parse::<u32>().ok())
        .map(|width| width.clamp(*WIDTHS.start(), *WIDTHS.end()));
    let answer = tokio::task::spawn_blocking(move || respond(cameras.0.picture(&id, width), jpeg)).await;
    answer.unwrap_or_else(|error| {
        tracing::warn!(%error, "a camera picture request failed");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

fn respond(answer: CameraAnswer, jpeg: bool) -> Response {
    let picture = match answer {
        CameraAnswer::Unknown => return StatusCode::NOT_FOUND.into_response(),
        CameraAnswer::NotNow => return StatusCode::NO_CONTENT.into_response(),
        CameraAnswer::Picture(picture) => picture,
    };
    let (width, height) = (picture.width, picture.height);
    let (kind, body) = if jpeg {
        match encode_jpeg(&PreviewPixels::memory(width, height, picture.rgba), width) {
            Ok(body) => ("image/jpeg", body),
            Err(error) => {
                tracing::warn!(%error, "cannot encode a camera picture");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    } else {
        ("application/octet-stream", picture.rgba)
    };
    (
        [(CONTENT_TYPE, kind), (CACHE_CONTROL, "no-store")],
        [
            (HeaderName::from_static("x-moonbase-width"), width.to_string()),
            (HeaderName::from_static("x-moonbase-height"), height.to_string()),
            (HeaderName::from_static("x-moonbase-seq"), picture.seq.to_string()),
            (HeaderName::from_static("x-moonbase-age-ms"), picture.age_ms.to_string()),
        ],
        Body::from(body),
    )
        .into_response()
}
