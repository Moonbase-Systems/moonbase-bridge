//! H.264 encoders Bridge knows, and which one a stream uses.

use bridge_contract::EncoderInfo;

use crate::vaapi;

/// The software encoder every `ffmpeg` build with x264 has. The fallback.
pub const LIBX264: &str = "libx264";

/// A known encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSpec {
    /// `ffmpeg` encoder name.
    pub id: &'static str,
    /// Name shown in Studio.
    pub name: &'static str,
    /// Runs on dedicated hardware.
    pub hardware: bool,
}

const KNOWN: [EncoderSpec; 5] = [
    EncoderSpec {
        id: "h264_nvenc",
        name: "NVIDIA NVENC",
        hardware: true,
    },
    EncoderSpec {
        id: "h264_qsv",
        name: "Intel Quick Sync",
        hardware: true,
    },
    EncoderSpec {
        id: "h264_amf",
        name: "AMD AMF",
        hardware: true,
    },
    EncoderSpec {
        id: "h264_vaapi",
        name: "VA-API",
        hardware: true,
    },
    EncoderSpec {
        id: LIBX264,
        name: "x264 (CPU)",
        hardware: false,
    },
];

/// The encoder named `id`, if Bridge knows it.
pub fn spec(id: &str) -> Option<EncoderSpec> {
    KNOWN.iter().copied().find(|spec| spec.id == id)
}

/// Encoders worth probing on `os` (`std::env::consts::OS`), most preferred first.
pub fn candidates_for(os: &str) -> &'static [&'static str] {
    match os {
        "windows" => &["h264_nvenc", "h264_qsv", "h264_amf", LIBX264],
        "linux" => &["h264_nvenc", "h264_vaapi", LIBX264],
        _ => &[LIBX264],
    }
}

/// Encoders worth probing on this system.
pub fn candidates() -> &'static [&'static str] {
    candidates_for(std::env::consts::OS)
}

/// `capabilities.encoders` entry for a known encoder.
pub fn info(spec: EncoderSpec) -> EncoderInfo {
    EncoderInfo {
        id: spec.id.to_owned(),
        name: spec.name.to_owned(),
        hardware: spec.hardware,
    }
}

/// The encoder a stream uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    /// Encoder id.
    pub id: String,
    /// `true` when the project asked for another encoder that this machine does not have.
    pub fallback: bool,
}

/// Picks the encoder for `requested` (`auto` or an id) from the working ones.
///
/// `auto` takes the first. An id that does not work here falls back to `libx264`, or to the
/// first working encoder. `None` when nothing works.
pub fn pick(requested: &str, available: &[EncoderInfo]) -> Option<Pick> {
    let first = available.first()?;
    if requested == "auto" {
        return Some(Pick {
            id: first.id.clone(),
            fallback: false,
        });
    }
    if available.iter().any(|encoder| encoder.id == requested) {
        return Some(Pick {
            id: requested.to_owned(),
            fallback: false,
        });
    }
    let id = available
        .iter()
        .find(|encoder| encoder.id == LIBX264)
        .unwrap_or(first)
        .id
        .clone();
    Some(Pick { id, fallback: true })
}

/// Options that go before the inputs, for encoders that need a device.
pub(crate) fn global_args(id: &str) -> Vec<String> {
    match id {
        "h264_vaapi" => global_args_on(id, &vaapi::node()),
        _ => Vec::new(),
    }
}

/// [`global_args`] with a given render node, for the probe.
pub(crate) fn global_args_on(id: &str, node: &str) -> Vec<String> {
    match id {
        "h264_vaapi" => strings(&["-vaapi_device", node]),
        _ => Vec::new(),
    }
}

/// The filter that hands frames to a hardware encoder, last in the video chain.
pub(crate) fn upload_filter(id: &str) -> Option<&'static str> {
    (id == "h264_vaapi").then_some("format=nv12,hwupload")
}

/// How RGB becomes YUV, and what the stream says about it. `ffmpeg` converts with BT.601 by
/// default and leaves the stream untagged, and players read untagged HD video as BT.709, so the
/// colors shift (green 33,255,136 arrives as 14,225,133). Convert with BT.709, limited range, and
/// tag it. The one `-vf` also carries the encoder's upload filter: a second `-vf` would replace it.
pub(crate) fn colour_args(id: &str) -> Vec<String> {
    let mut chain = String::from("scale=out_color_matrix=bt709:out_range=tv");
    if let Some(upload) = upload_filter(id) {
        chain.push(',');
        chain.push_str(upload);
    }
    let mut args = vec!["-vf".to_owned(), chain];
    args.extend(strings(&[
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
    ]));
    args
}

/// Video encoder options without bitrate and keyframes.
pub(crate) fn video_args(id: &str) -> Vec<String> {
    match id {
        "h264_nvenc" => strings(&[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p4",
            "-tune",
            "ll",
            "-rc",
            "cbr",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
        ]),
        "h264_qsv" => strings(&[
            "-c:v",
            "h264_qsv",
            "-preset",
            "veryfast",
            "-profile:v",
            "high",
            "-pix_fmt",
            "nv12",
        ]),
        "h264_amf" => strings(&[
            "-c:v",
            "h264_amf",
            "-usage",
            "lowlatency",
            "-quality",
            "speed",
            "-rc",
            "cbr",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
            // Without it AMF makes one IDR at the start and plain I frames after. A player that
            // joins later (VLC on the server) then never gets a frame it can start from.
            "-forced_idr",
            "1",
        ]),
        "h264_vaapi" => strings(&["-c:v", "h264_vaapi", "-rc_mode", "CBR"]),
        LIBX264 => strings(&[
            "-c:v",
            LIBX264,
            "-preset",
            "veryfast",
            "-tune",
            "zerolatency",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
            "-sc_threshold",
            "0",
        ]),
        other => strings(&["-c:v", other, "-pix_fmt", "yuv420p"]),
    }
}

/// Video encoder options for a recording: constant quality instead of a bitrate, no latency
/// tuning. Keyframes are the caller's.
pub(crate) fn recording_video_args(id: &str) -> Vec<String> {
    match id {
        "h264_nvenc" => strings(&[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p5",
            "-tune",
            "hq",
            "-rc",
            "vbr",
            "-cq",
            "20",
            "-b:v",
            "0",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
        ]),
        "h264_qsv" => strings(&[
            "-c:v",
            "h264_qsv",
            "-preset",
            "medium",
            "-global_quality",
            "20",
            "-profile:v",
            "high",
            "-pix_fmt",
            "nv12",
        ]),
        "h264_amf" => strings(&[
            "-c:v",
            "h264_amf",
            "-usage",
            "transcoding",
            "-quality",
            "balanced",
            "-rc",
            "cqp",
            "-qp_i",
            "20",
            "-qp_p",
            "20",
            // As for the stream: without it AMF makes plain I frames, not IDR.
            "-forced_idr",
            "1",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
        ]),
        "h264_vaapi" => strings(&["-c:v", "h264_vaapi", "-rc_mode", "CQP", "-qp", "20"]),
        LIBX264 => strings(&[
            "-c:v",
            LIBX264,
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
        ]),
        other => strings(&["-c:v", other, "-pix_fmt", "yuv420p"]),
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn available(ids: &[&str]) -> Vec<EncoderInfo> {
        ids.iter().map(|id| info(spec(id).expect("known"))).collect()
    }

    #[test]
    fn auto_takes_the_first_working_encoder() {
        let pick = pick("auto", &available(&["h264_qsv", LIBX264])).expect("pick");
        assert_eq!(pick.id, "h264_qsv");
        assert!(!pick.fallback);
    }

    #[test]
    fn a_missing_encoder_falls_back_to_x264() {
        let pick = pick("h264_nvenc", &available(&["h264_qsv", LIBX264])).expect("pick");
        assert_eq!(
            pick,
            Pick {
                id: LIBX264.to_owned(),
                fallback: true
            }
        );
    }

    #[test]
    fn a_working_encoder_is_kept() {
        let pick = pick("h264_qsv", &available(&["h264_nvenc", "h264_qsv", LIBX264])).expect("pick");
        assert_eq!(pick.id, "h264_qsv");
    }

    #[test]
    fn nothing_works() {
        assert_eq!(pick("auto", &[]), None);
    }

    #[test]
    fn candidates_end_with_x264() {
        for os in ["windows", "linux", "macos"] {
            assert_eq!(candidates_for(os).last(), Some(&LIBX264), "{os}");
            assert!(candidates_for(os).iter().all(|id| spec(id).is_some()));
        }
    }
}
