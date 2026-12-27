//! `GET /director/microphones/{microphoneId}.pcm`: the sound of a studio microphone, for the
//! director plugin (`docs/director-plugins.md`).
//!
//! The samples are read and resampled on a blocking thread of the request, so the mixer never
//! waits for it. A response ends; the plugin asks again with the index it got.

use std::fmt;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ORIGIN};
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::app::Application;
use crate::server::{AppState, OriginDecision, decide_origin};

/// What a request for a microphone finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoundAnswer {
    /// No such microphone, or nobody asked for audio: `404`.
    Unknown,
    /// Nothing at or after the asked index: `204`.
    NotYet {
        /// Index to ask from next.
        next: u64,
    },
    /// `200`.
    Samples {
        /// Samples a second.
        rate: u32,
        /// Index of the first sample.
        first: u64,
        /// Index to ask from next.
        next: u64,
        /// Mono signed 16-bit little-endian.
        pcm: Vec<u8>,
    },
}

/// Where the sound comes from. Called on a blocking thread: it may resample.
pub trait DirectorSound: Send + Sync {
    /// The sound of `microphone_id` from sample `from`, the newest 100 ms without one.
    fn sound(&self, microphone_id: &str, from: Option<u64>) -> SoundAnswer;
}

/// [`DirectorSound`] in [`crate::Config`].
#[derive(Clone)]
pub struct DirectorSoundSource(pub Arc<dyn DirectorSound>);

impl fmt::Debug for DirectorSoundSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DirectorSoundSource")
    }
}

pub(crate) async fn director_microphone<A: Application>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    Path(file): Path<String>,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    if let OriginDecision::Reject(origin) = decide_origin(&state.origins, headers.get(ORIGIN)) {
        tracing::warn!(origin, "rejected microphone sound origin");
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(sound) = state.director_sound.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(id) = file.strip_suffix(".pcm").map(str::to_owned) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // An index that is no number reads as none: the answer says where to go on.
    let from = query
        .iter()
        .find(|(key, _)| key == "from")
        .and_then(|(_, value)| value.parse::<u64>().ok());
    let answer = tokio::task::spawn_blocking(move || respond(sound.0.sound(&id, from))).await;
    answer.unwrap_or_else(|error| {
        tracing::warn!(%error, "a microphone sound request failed");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

const NEXT: HeaderName = HeaderName::from_static("x-moonbase-next-sample");

fn respond(answer: SoundAnswer) -> Response {
    match answer {
        SoundAnswer::Unknown => StatusCode::NOT_FOUND.into_response(),
        SoundAnswer::NotYet { next } => (
            StatusCode::NO_CONTENT,
            [(CACHE_CONTROL, "no-store")],
            [(NEXT, next.to_string())],
        )
            .into_response(),
        SoundAnswer::Samples { rate, first, next, pcm } => (
            [(CONTENT_TYPE, "application/octet-stream"), (CACHE_CONTROL, "no-store")],
            [
                (HeaderName::from_static("x-moonbase-sample-rate"), rate.to_string()),
                (HeaderName::from_static("x-moonbase-first-sample"), first.to_string()),
                (NEXT, next.to_string()),
            ],
            Body::from(pcm),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(response: &Response, name: &str) -> Option<String> {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }

    #[test]
    fn each_answer_has_its_status_and_headers() {
        assert_eq!(respond(SoundAnswer::Unknown).status(), StatusCode::NOT_FOUND);
        let waiting = respond(SoundAnswer::NotYet { next: 7 });
        assert_eq!(waiting.status(), StatusCode::NO_CONTENT);
        assert_eq!(header(&waiting, "x-moonbase-next-sample").as_deref(), Some("7"));
        let sound = respond(SoundAnswer::Samples {
            rate: 16_000,
            first: 10,
            next: 12,
            pcm: vec![1, 0, 2, 0],
        });
        assert_eq!(sound.status(), StatusCode::OK);
        assert_eq!(header(&sound, "x-moonbase-sample-rate").as_deref(), Some("16000"));
        assert_eq!(header(&sound, "x-moonbase-first-sample").as_deref(), Some("10"));
        assert_eq!(header(&sound, "x-moonbase-next-sample").as_deref(), Some("12"));
    }
}
