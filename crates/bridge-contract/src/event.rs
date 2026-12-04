//! Event payloads Bridge sends to Studio.
//!
//! Events have no request id. Studio applies them as the state Bridge reports.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::device::Device;
use crate::ids::SourceId;

/// A sample that is `null` when Bridge did not measure it.
///
/// The field is always present. `0` would mean a real zero, so a missing sample cannot use it.
/// Reading rejects an omitted field, as the schema does. A plain `Option` would turn it into `null`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Measured<T>(pub Option<T>);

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
    /// Short machine-readable reason. This is not an `ErrorCode`.
    pub code: String,
    /// Log text.
    pub message: String,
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
            })
        );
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
