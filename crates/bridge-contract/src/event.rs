//! Event payloads Bridge sends to Studio.
//!
//! Events have no request id. Studio applies them as the state Bridge reports.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::device::{Device, WindowInfo};
use crate::ids::SourceId;

/// A sample that is `null` when Bridge did not measure it.
///
/// The field is always present. `0` would mean a real zero, so a missing sample cannot use it.
/// Reading rejects an omitted field, as the schema does. A plain `Option` would turn it into `null`.
///
/// A field added in a minor version is read with `#[serde(default)]`, so an older Bridge that
/// omits it reads as `null`. Bridge itself always sends it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Measured<T>(pub Option<T>);

impl<T> Default for Measured<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Measured<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `Value` goes through `deserialize_any`, which serde fails for an omitted field.
        // `Option` goes through `deserialize_option`, which serde fills with `None`.
        match Value::deserialize(deserializer)? {
            Value::Null => Ok(Self(None)),
            value => T::deserialize(value)
                .map(|sample| Self(Some(sample)))
                .map_err(D::Error::custom),
        }
    }
}

impl<T: JsonSchema> JsonSchema for Measured<T> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        format!("Measured_{}", T::schema_name()).into()
    }

    fn schema_id() -> Cow<'static, str> {
        format!("Measured<{}>", T::schema_id()).into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = generator.subschema_for::<T>();
        // A struct is a `$ref` without `type`: allow `null` next to it.
        if schema.as_object().is_some_and(|object| object.contains_key("$ref")) {
            return Schema::from(
                serde_json::json!({ "anyOf": [schema, { "type": "null" }] })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        let Some(object) = schema.as_object_mut() else {
            return schema;
        };
        let null = Value::from("null");
        match object.get("type").cloned() {
            Some(Value::String(ty)) if ty != "null" => {
                object.insert("type".to_owned(), Value::Array(vec![Value::String(ty), null]));
            }
            Some(Value::Array(mut types)) => {
                if !types.contains(&null) {
                    types.push(null);
                }
                object.insert("type".to_owned(), Value::Array(types));
            }
            _ => {}
        }
        schema
    }
}

/// Body of `devices.changed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevicesChanged {
    /// Devices currently visible to Bridge. This replaces the previous list.
    pub devices: Vec<Device>,
}

/// Body of `runtime.stats`.
///
/// A missing measurement is `null`, not `0` and not an omitted field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStats {
    /// RFC 3339 time of the sample.
    pub at: String,
    /// Frames per second. `null` when FFmpeg did not report it.
    pub fps: Measured<f64>,
    /// Video bitrate in kilobits per second. `null` when FFmpeg did not report it.
    pub bitrate_kbps: Measured<f64>,
    /// FFmpeg `speed`. `null` when it was not reported.
    pub speed: Measured<f64>,
    /// Frames FFmpeg dropped. `null` when it was not reported.
    pub dropped_frames: Measured<u64>,
    /// CPU used by Bridge and `ffmpeg` together, as a percent of the whole machine (0–100).
    /// `null` when it was not sampled.
    pub cpu_percent: Measured<f64>,
    /// Resident memory of Bridge and `ffmpeg` together, in bytes. `null` when it was not sampled.
    pub memory_bytes: Measured<u64>,
    /// Frames per second the Program Output drew. `null` while nothing renders. Added in 1.4.
    #[serde(default)]
    pub render_fps: Measured<f64>,
    /// Render ticks skipped because the GPU was late, since the renderer started. Added in 1.4.
    #[serde(default)]
    pub render_late_frames: Measured<u64>,
    /// Frames the encoder writer skipped because `ffmpeg` did not take them in time, since
    /// `stream.start`. `null` without a publication. Added in 1.4.
    #[serde(default)]
    pub encoder_skipped_frames: Measured<u64>,
    /// Live sources Bridge captures now: screens, windows, cameras. Empty when none. Added in 1.5.
    #[serde(default)]
    pub sources: Vec<SourceStats>,
    /// Source previews served over HTTP. `null` while none is open. Added in 1.5.
    #[serde(default)]
    pub previews: Measured<PreviewStats>,
    /// Program mix. `null` while Bridge does not mix. Added in 1.6.
    #[serde(default)]
    pub audio: Measured<AudioStats>,
    /// The recording to a file. `null` while no recording is starting, running, or ending.
    /// Absent before 1.13. Added in 1.13.
    #[serde(default)]
    pub recording: Measured<Box<RecordingStats>>,
}

/// What the recorder's own `ffmpeg` reports, in `runtime.stats`. The counters start again with
/// each file. Added in 1.13.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStats {
    /// Size of the file so far, in bytes.
    pub bytes: Measured<u64>,
    /// Frames per second the recorder's `ffmpeg` writes.
    pub fps: Measured<f64>,
    /// Speed of the recorder's `ffmpeg`: 1 is real time.
    pub speed: Measured<f64>,
    /// Ticks the frame writer skipped because `ffmpeg` did not take frames in time.
    pub skipped_frames: Measured<u64>,
    /// Silence the writer added to the file because the mix was late.
    pub filled_ms: Measured<u64>,
    /// Sound dropped from the file because the mix ran ahead.
    pub dropped_ms: Measured<u64>,
    /// Free bytes on the disk of the recording folder, as read once a second.
    pub free_bytes: Measured<u64>,
}

/// One meter reading in dB, floored at −60. Added in 1.6.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LevelReading {
    /// Highest absolute sample since the previous `audio.levels`, in dB.
    pub peak_db: f64,
    /// RMS of the last 2048 samples, in dB.
    pub rms_db: f64,
}

/// One channel in `audio.levels`. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChannelLevel {
    /// Mixer channel the reading is about.
    pub channel_id: String,
    /// Highest absolute sample since the previous `audio.levels`, in dB.
    pub peak_db: f64,
    /// RMS of the last 2048 samples, in dB.
    pub rms_db: f64,
    /// The input of the channel delivered real packets in the last 200 ms. Added in 1.12.
    ///
    /// A paused, stopped, ended, hidden, missing, or failed film is not live. A film that plays a
    /// quiet passage is live, and so is one whose file has a track with samples that are zero.
    /// Absent from a Bridge before 1.12, which reads as `false`.
    #[serde(default)]
    pub live: bool,
    /// Where in its film the sound is that the operator hears now, in milliseconds. Added in 1.12.
    ///
    /// For the channel of one film that is live. The position already accounts for the delay from
    /// the decoder to the monitor's output, so a muted copy of the film shown at this position is
    /// in lip sync with the monitor. Absent when the channel has no film, when the film is not
    /// live, and when Bridge does not know the position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<f64>,
}

/// Gain reduction of one compressor, in dB (≤ 0, as `DynamicsCompressorNode.reduction`). Added in 1.6.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffectReduction {
    /// Effect the reduction belongs to.
    pub effect_id: String,
    /// Reduction in dB.
    pub db: f64,
}

/// Body of `audio.levels`. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioLevels {
    /// Channels in mixer order.
    pub channels: Vec<ChannelLevel>,
    /// The program after the master chain.
    pub master: LevelReading,
    /// The overlay bus.
    pub overlay: LevelReading,
    /// Compressor reductions.
    pub reductions: Vec<EffectReduction>,
}

/// Why an overlay voice ended. Added in 1.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VoiceEndReason {
    /// The end of the sound was reached.
    Ended,
    /// `overlay.voice.stop`, a second start with the same id, or the document unloaded.
    Stopped,
    /// The voice could not play. `code` says why.
    Failed,
}

/// Body of `overlay.voice.ended`. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OverlayVoiceEnded {
    /// Voice that ended.
    pub instance_id: String,
    /// Why it ended.
    pub reason: VoiceEndReason,
    /// For `failed`: a `source_error_code` value (`asset_missing`, `decode_failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Program mix in `runtime.stats`. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioStats {
    /// Silence the writer filled because the mix was late, since `stream.start`.
    pub filled_ms: u64,
    /// Samples dropped because the mix ran ahead, since `stream.start`.
    pub dropped_ms: u64,
    /// Delay of the program mix behind real time.
    pub program_delay_ms: f64,
    /// Audio sources the mixer reads.
    pub sources: Vec<AudioSourceStats>,
}

/// One audio source in [`AudioStats`]. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioSourceStats {
    /// Source the numbers are about.
    pub source_id: SourceId,
    /// Clock drift of the device against `MediaClock`, in parts per million.
    pub drift_ppm: f64,
    /// Samples buffered for the source, in milliseconds.
    pub buffer_ms: f64,
}

/// How frames of a live source reach the renderer. Added in 1.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapturePath {
    /// The frame stays on the GPU: a texture shared with the renderer.
    Gpu,
    /// The frame is copied through memory. `reason` in [`SourceStats`] says why.
    Cpu,
}

/// Known reasons for [`CapturePath::Cpu`]. Added in 1.5. Studio shows any other as plain text.
pub mod capture_path_reason {
    /// The display is connected to another card than the one that renders.
    pub const OTHER_ADAPTER: &str = "other_adapter";
    /// The renderer does not run on Direct3D 12.
    pub const NOT_DX12: &str = "not_dx12";
    /// Sharing the texture with the renderer failed on this driver.
    pub const SHARE_FAILED: &str = "share_failed";
    /// This build does not use the GPU path.
    pub const GPU_PATH_DISABLED: &str = "gpu_path_disabled";
    /// The device delivers frames through memory anyway, for example a USB camera.
    pub const DEVICE_MEMORY: &str = "device_memory";
}

/// One live source in `runtime.stats`. Added in 1.5.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceStats {
    /// Source the numbers are about.
    pub source_id: SourceId,
    /// How its frames reach the renderer.
    pub path: CapturePath,
    /// Why the path is `cpu`, see [`capture_path_reason`]. Absent for `gpu`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Frames per second the source delivered in the last second. `null` before the first frame.
    pub fps: Measured<f64>,
    /// Age of the newest frame when the sample was taken, in milliseconds. `null` before the
    /// first frame. A growing age means the device stopped delivering.
    pub age_ms: Measured<f64>,
}

/// Source previews in `runtime.stats`. Added in 1.5.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreviewStats {
    /// Preview streams open now.
    pub open: u32,
    /// Mean time to encode one preview JPEG in the last second. `null` when none was encoded.
    pub encode_ms: Measured<f64>,
    /// Preview frames dropped because encoding was behind, since Bridge started. Program Output
    /// never waits for a preview.
    pub dropped_frames: u64,
    /// Highest fps an open client asked for. `null` while none is open. Added after 1.5.
    #[serde(default)]
    pub requested_fps: Measured<u32>,
    /// JPEGs sent in the last second. Not a repeated frame: only a new source sequence counts.
    #[serde(default)]
    pub actual_fps: Measured<f64>,
    /// New source sequences the preview noticed per open client, in the last second.
    #[serde(default)]
    pub source_fps: Measured<f64>,
    /// Mean time from noticing a sequence until its JPEG was ready, in the last second.
    #[serde(default)]
    pub frame_delivery_ms: Measured<f64>,
    /// Widest preview asked for, in pixels.
    #[serde(default)]
    pub preview_width: Measured<u32>,
    /// `streaming`, `starved` (no new frame), or `behind` (encodes are dropping frames).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_status: Option<String>,
    /// Mean GPU resize time in the last second. `null` when preview scaled in memory.
    #[serde(default)]
    pub gpu_resize_ms: Measured<f64>,
    /// Mean time to read the small preview picture back. `null` when nothing was read back.
    #[serde(default)]
    pub readback_ms: Measured<f64>,
    /// Readbacks skipped because the previous one was still on the GPU, since Bridge started.
    #[serde(default)]
    pub skipped_readbacks: u64,
    /// Height of the newest preview picture. `null` until one was encoded.
    #[serde(default)]
    pub preview_height: Measured<u32>,
    /// `gpu` when the picture was scaled on the GPU, `cpu` when it came from memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_path: Option<String>,
}

/// Body of `windows.listed`. Added in 1.5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WindowsListed {
    /// Visible, titled windows that are not minimized and not Bridge's own. Empty where the
    /// system picks the window itself (the Linux portal).
    pub windows: Vec<WindowInfo>,
}

/// Known `source.error` codes. Added in 1.4. Studio treats any other code as a generic failure.
pub mod source_error_code {
    /// The bytes of an asset are not in the Bridge cache. Studio sends them with `PUT /assets`.
    pub const ASSET_MISSING: &str = "asset_missing";
    /// The file is there, but Bridge could not decode it.
    pub const DECODE_FAILED: &str = "decode_failed";
    /// This Bridge does not draw the source or element type yet.
    pub const UNSUPPORTED: &str = "unsupported";
    /// A device the source uses disappeared.
    pub const DEVICE_LOST: &str = "device_lost";
    /// Another program holds the camera. Added in 1.5.
    pub const DEVICE_BUSY: &str = "device_busy";
    /// The operating system does not let Bridge use the device, for example the Windows camera
    /// privacy setting. Added in 1.5.
    pub const PERMISSION_DENIED: &str = "permission_denied";
    /// Several windows match the saved one and none is certain. Bridge shows nothing and Studio
    /// asks the operator to pick again. Added in 1.5.
    pub const WINDOW_AMBIGUOUS: &str = "window_ambiguous";
    /// A browser page could not open or load: a refused address, no `DOMContentLoaded` in time,
    /// or an error page. The message never holds the address. Added in 1.14.
    pub const PAGE_FAILED: &str = "page_failed";
    /// The browser process or the process of the page was lost. Added in 1.14.
    pub const BROWSER_CRASHED: &str = "browser_crashed";
}

/// Body of `source.error`.
///
/// The rest of the program keeps drawing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceError {
    /// Source that failed.
    pub source_id: SourceId,
    /// Scene element that uses the source, when the failure is tied to one element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
    /// Asset the failure is about, for `asset_missing` and `decode_failed`. Added in 1.4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    /// Short machine-readable reason, see [`source_error_code`]. This is not an `ErrorCode`.
    pub code: String,
    /// Log text.
    pub message: String,
}

/// Body of `POST /assets/missing`, both ways. Added in 1.4.
///
/// Studio sends the SHA-256 of every file the document uses. Bridge answers with the ones
/// it does not have, which Studio then sends with `PUT /assets/{sha256}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AssetList {
    /// Lowercase hex SHA-256 digests, 64 characters each.
    pub sha256: Vec<String>,
}

/// Body of `source.recovered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceRecovered {
    /// Source that is producing frames again.
    pub source_id: SourceId,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::device::DeviceKind;

    #[test]
    fn missing_runtime_measurement_is_null() {
        let stats = RuntimeStats {
            at: "2026-11-25T12:00:00Z".to_owned(),
            fps: Measured(None),
            bitrate_kbps: Measured(Some(4_500.0)),
            speed: Measured(None),
            dropped_frames: Measured(None),
            cpu_percent: Measured(None),
            memory_bytes: Measured(None),
            render_fps: Measured(None),
            render_late_frames: Measured(Some(0)),
            encoder_skipped_frames: Measured(None),
            sources: Vec::new(),
            previews: Measured(None),
            audio: Measured(None),
            recording: Measured(None),
        };
        let value = serde_json::to_value(&stats).expect("serialize stats");
        assert_eq!(
            value,
            json!({
                "at": "2026-11-25T12:00:00Z",
                "fps": null,
                "bitrateKbps": 4500.0,
                "speed": null,
                "droppedFrames": null,
                "cpuPercent": null,
                "memoryBytes": null,
                "renderFps": null,
                "renderLateFrames": 0,
                "encoderSkippedFrames": null,
                "sources": [],
                "previews": null,
                "audio": null,
                "recording": null,
            })
        );
    }

    #[test]
    fn stats_from_a_1_3_bridge_read_render_numbers_as_null() {
        let stats: RuntimeStats = serde_json::from_value(json!({
            "at": "2026-11-25T12:00:00Z",
            "fps": 30.0,
            "bitrateKbps": null,
            "speed": null,
            "droppedFrames": null,
            "cpuPercent": null,
            "memoryBytes": null,
        }))
        .expect("1.3 stats");
        assert_eq!(stats.render_fps, Measured(None));
        assert_eq!(stats.encoder_skipped_frames, Measured(None));
        assert!(stats.sources.is_empty());
        assert_eq!(stats.previews, Measured(None));
        assert_eq!(stats.audio, Measured(None));
    }

    #[test]
    fn stats_without_recording_read_it_as_null() {
        let stats: RuntimeStats = serde_json::from_value(json!({
            "at": "2026-12-17T12:00:00Z",
            "fps": null,
            "bitrateKbps": null,
            "speed": null,
            "droppedFrames": null,
            "cpuPercent": null,
            "memoryBytes": null,
        }))
        .expect("1.12 stats");
        assert_eq!(stats.recording, Measured(None));
    }

    #[test]
    fn omitted_runtime_measurement_is_rejected() {
        let complete = json!({
            "at": "2026-11-25T12:00:00Z",
            "fps": null,
            "bitrateKbps": 4500.0,
            "speed": null,
            "droppedFrames": 3,
            "cpuPercent": null,
            "memoryBytes": null,
        });
        let stats: RuntimeStats = serde_json::from_value(complete.clone()).expect("complete stats");
        assert_eq!(stats.dropped_frames, Measured(Some(3)));
        assert_eq!(stats.fps, Measured(None));

        let mut missing = complete;
        missing.as_object_mut().expect("object").remove("fps");
        let error = serde_json::from_value::<RuntimeStats>(missing).expect_err("omitted fps");
        assert!(error.to_string().contains("fps"), "{error}");
    }

    #[test]
    fn device_kind_is_snake_case() {
        assert_eq!(
            serde_json::to_value(DeviceKind::AudioInput).expect("kind"),
            "audio_input"
        );
    }
}
