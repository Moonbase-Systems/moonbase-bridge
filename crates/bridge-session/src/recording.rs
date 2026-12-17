//! What the session tells the recorder, and what the recorder reports back.
//!
//! The types and the port live here, so the session machine stays free of `ffmpeg`. The recorder
//! itself is in `bridge-encoder`.

use bridge_contract::{ErrorCode, ErrorPayload};
use bridge_project::Project;
use serde_json::{Map, Value};

/// What one recording needs, taken from the loaded document when `recording.start` runs.
///
/// Unlike [`StreamSettings`](crate::StreamSettings) it needs no RTMP destination.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordingSettings {
    /// `project.name`, for the name of the file. Untrusted text.
    pub project_name: String,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Frames per second. May be fractional, for example 29.97.
    pub frame_rate: f64,
    /// `auto` or an encoder id.
    pub encoder: String,
}

impl RecordingSettings {
    /// Reads the recording settings of a project.
    ///
    /// The error is `recording_failed` with `details.reason = "profile_invalid"` and
    /// `details.field`.
    pub fn from_project(project: &Project) -> Result<Self, ErrorPayload> {
        let profile = &project.settings.output_profile;
        let width = side(profile.width, "settings.outputProfile.width")?;
        let height = side(profile.height, "settings.outputProfile.height")?;
        if !(profile.frame_rate.is_finite() && profile.frame_rate > 0.0) {
            return Err(invalid("settings.outputProfile.frameRate"));
        }
        let encoder = project.settings.output.video.encoder.trim();
        Ok(Self {
            project_name: project.name.clone(),
            width,
            height,
            frame_rate: profile.frame_rate,
            encoder: if encoder.is_empty() {
                bridge_project::AUTO_ENCODER
            } else {
                encoder
            }
            .to_owned(),
        })
    }

    /// Whether a recording made with `self` must go on in a new file with `other`: the picture
    /// has another size or rate. The encoder does not count; it is chosen at the start.
    pub fn same_picture(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.frame_rate.to_bits() == other.frame_rate.to_bits()
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "range checked above"
)]
fn side(value: f64, field: &str) -> Result<u32, ErrorPayload> {
    if value.is_finite() && value >= 1.0 && value <= f64::from(u32::MAX) {
        Ok(value.round() as u32)
    } else {
        Err(invalid(field))
    }
}

fn invalid(field: &str) -> ErrorPayload {
    let mut details = Map::new();
    details.insert("reason".to_owned(), Value::from("profile_invalid"));
    details.insert("field".to_owned(), Value::from(field));
    ErrorPayload {
        code: ErrorCode::RecordingFailed,
        message: format!("recording.start: {field} must be a positive number"),
        details: Some(details),
    }
}

/// An instruction for the recorder.
#[derive(Debug, Clone, PartialEq)]
pub enum RecorderCommand {
    /// Open a file and record. Report [`RecorderEvent::Opening`], then `Started` or `Failed`.
    Start(RecordingSettings),
    /// Close the file and go on in a new one with the new picture size or rate. Reports the same
    /// as `Start`, and no `Stopped`.
    Restart(RecordingSettings),
    /// Finish the file. Report [`RecorderEvent::Stopped`] when it is complete, or `Failed`.
    Stop,
}

/// What the recorder reports back.
#[derive(Debug, Clone, PartialEq)]
pub enum RecorderEvent {
    /// The file is chosen: its folder and its name.
    Opening {
        /// Folder Bridge writes to.
        folder: String,
        /// Name of the file, without the folder.
        file: String,
    },
    /// Data goes into the file.
    Started,
    /// The disk is low (`true`) or has enough space again (`false`).
    LowDisk(bool),
    /// `Stop` finished and the file is complete.
    Stopped,
    /// The recording could not start or ended by itself. The code is `recording_failed`.
    Failed(ErrorPayload),
}

/// Writes Program to a file. [`Recorder::command`] must not block: reports come back through the
/// [`RecorderReporter`] the recorder was built with.
pub trait Recorder: Send + Sync + 'static {
    /// Starts, restarts, or stops. Returns at once.
    fn command(&self, command: RecorderCommand);
}
