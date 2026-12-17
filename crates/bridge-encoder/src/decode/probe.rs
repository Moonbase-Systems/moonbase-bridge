//! What `ffmpeg` prints about a file and about its own output.

use std::time::Duration;

use bridge_platform::{ColorInfo, ColorMatrix, ColorRange};

/// What `ffmpeg -i FILE` says about the video stream of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedInput {
    /// Codec name, for example `vp9`.
    pub codec: String,
    /// Pixel format, for example `yuv420p`.
    pub pix_fmt: String,
    /// The container marks an alpha channel beside the picture (`WebM`).
    pub alpha_mode: bool,
    /// Degrees the picture is turned when played. `ffmpeg` turns it while decoding.
    pub rotation: i32,
    /// Length of the file, when it says.
    pub duration: Option<Duration>,
    /// The file has a sound track `ffmpeg` can decode, wherever it stands in the stream list.
    pub has_audio: bool,
}

impl ProbedInput {
    /// Whether the picture has an alpha channel.
    pub fn alpha(&self) -> bool {
        self.alpha_mode
            || ["yuva", "rgba", "bgra", "argb", "abgr", "gbrap", "ya8", "ya16"]
                .iter()
                .any(|prefix| self.pix_fmt.starts_with(prefix))
    }

    /// The decoder to force, when the built-in one would drop the alpha channel.
    pub fn decoder(&self) -> Option<&'static str> {
        match self.codec.as_str() {
            "vp9" if self.alpha_mode => Some("libvpx-vp9"),
            "vp8" if self.alpha_mode => Some("libvpx"),
            _ => None,
        }
    }
}

/// Whether a line of the report describes a sound stream that has a decoder.
fn is_audio_stream(line: &str) -> bool {
    line.starts_with("Stream #")
        && line
            .split_once(": Audio: ")
            .is_some_and(|(_, rest)| !rest.starts_with("none") && !rest.starts_with("unknown"))
}

/// Reads the report of `ffmpeg -i FILE`. `None` when the file has no video stream.
pub fn parse_input(report: &str) -> Option<ProbedInput> {
    let mut duration = None;
    // The sound track can stand before or after the picture, and the picture's own lines end at
    // the next stream.
    let has_audio = report.lines().map(str::trim).any(is_audio_stream);
    let mut lines = report.lines().map(str::trim);
    let video = loop {
        let line = lines.next()?;
        if let Some(rest) = line.strip_prefix("Duration: ") {
            duration = rest.split(',').next().and_then(clock_time);
        }
        if line.starts_with("Stream #")
            && !line.contains("(attached pic)")
            && let Some((_, video)) = line.split_once("Video: ")
        {
            break video;
        }
    };
    let fields = fields(video);
    let mut input = ProbedInput {
        codec: fields.first()?.split([' ', '(']).next()?.to_owned(),
        pix_fmt: fields.get(1)?.split(['(', ' ']).next()?.to_owned(),
        alpha_mode: false,
        rotation: 0,
        duration,
        has_audio,
    };
    for line in lines.take_while(|line| !line.starts_with("Stream #")) {
        if let Some((name, value)) = line.split_once(':')
            && name.trim() == "alpha_mode"
        {
            input.alpha_mode = value.trim() == "1";
        }
        if let Some(rest) = line.strip_prefix("displaymatrix: rotation of ")
            && let Some(degrees) = rest.split(' ').next().and_then(|value| value.parse::<f64>().ok())
        {
            #[expect(clippy::cast_possible_truncation, reason = "an angle")]
            {
                input.rotation = degrees.round() as i32;
            }
        }
    }
    Some(input)
}

/// `HH:MM:SS.ss` as `ffmpeg` writes a duration.
fn clock_time(text: &str) -> Option<Duration> {
    let mut parts = text.trim().split(':');
    let hours: u32 = parts.next()?.parse().ok()?;
    let minutes: u32 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    let total = f64::from(hours) * 3600.0 + f64::from(minutes) * 60.0 + seconds;
    Duration::try_from_secs_f64(total).ok()
}

/// The comma separated fields of a stream line. Commas inside brackets do not separate.
fn fields(text: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let (mut depth, mut start) = (0_u32, 0);
    for (index, byte) in text.bytes().enumerate() {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                fields.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    fields.push(text[start..].trim());
    fields
}

/// The raw frames a decode writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputStream {
    /// Width in pixels, after any rotation.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// How NV12 frames turn into RGB.
    pub color: ColorInfo,
}

/// Reads a stderr line of a decode. `Some` for the line that describes the output stream, which
/// follows `Output #0`: the caller gives only the lines after that one.
pub fn parse_output_stream(line: &str) -> Option<OutputStream> {
    let (_, video) = line.split_once("Video: rawvideo")?;
    let fields = fields(video);
    let pixels = fields.get(1)?;
    let (width, height) = fields.get(2)?.split(' ').next()?.split_once('x')?;
    let (width, height): (u32, u32) = (width.parse().ok()?, height.parse().ok()?);
    let tags = pixels
        .split_once('(')
        .and_then(|(_, tags)| tags.strip_suffix(')'))
        .unwrap_or_default();
    let mut range = ColorRange::Limited;
    // Untagged files follow the usual rule of players: standard definition is BT.601.
    let mut matrix = if height >= 720 {
        ColorMatrix::Bt709
    } else {
        ColorMatrix::Bt601
    };
    for tag in tags.split(',').map(str::trim) {
        // `space/primaries/transfer` when they differ.
        match tag.split('/').next().unwrap_or_default() {
            "pc" => range = ColorRange::Full,
            "bt709" | "bt2020nc" => matrix = ColorMatrix::Bt709,
            // `gbr`: an RGB file, which the scaler converts with BT.601.
            "bt470bg" | "smpte170m" | "gbr" => matrix = ColorMatrix::Bt601,
            _ => {}
        }
    }
    Some(OutputStream {
        width,
        height,
        color: ColorInfo { matrix, range },
    })
}

/// The channels of the sound stream a decode writes into its AVI output, from the line
/// `Stream #0:1: Audio: pcm_f32le ([3][0][0][0] / 0x0003), 48000 Hz, mono, flt, 1536 kb/s`. `None`
/// for any other line, and for a rate other than 48 kHz.
pub fn parse_output_sound(line: &str) -> Option<u16> {
    let (_, rest) = line.split_once("Audio: pcm_f32le")?;
    let fields = fields(rest);
    if *fields.get(1)? != "48000 Hz" {
        return None;
    }
    match *fields.get(2)? {
        "mono" => Some(1),
        "stereo" => Some(2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!("../../tests/fixtures/ffmpeg/", $name, ".txt"))
        };
    }

    #[test]
    fn inputs() {
        let h264 = parse_input(fixture!("probe_h264-audio")).expect("video");
        assert_eq!((h264.codec.as_str(), h264.pix_fmt.as_str()), ("h264", "yuv420p"));
        assert_eq!(h264.duration, Some(Duration::from_secs(1)));
        assert!(!h264.alpha());
        assert_eq!(h264.decoder(), None);

        let vp9 = parse_input(fixture!("probe_vp9-alpha")).expect("video");
        assert_eq!(
            (vp9.codec.as_str(), vp9.alpha(), vp9.decoder()),
            ("vp9", true, Some("libvpx-vp9"))
        );

        assert_eq!(parse_input(fixture!("probe_rotated")).expect("video").rotation, 90);
        assert_eq!(parse_input("Stream #0:0: Audio: aac, 44100 Hz"), None);
    }

    #[test]
    fn the_sound_track_is_found_before_and_after_the_picture() {
        // The picture comes first, the sound track after it: the parser used to stop at the
        // picture.
        assert!(parse_input(fixture!("probe_h264-audio")).expect("video").has_audio);
        // The sound track comes first.
        assert!(parse_input(fixture!("probe_audio-first")).expect("video").has_audio);
        // Files with no sound track.
        assert!(!parse_input(fixture!("probe_vp9-alpha")).expect("video").has_audio);
        assert!(!parse_input(fixture!("probe_rotated")).expect("video").has_audio);
    }

    #[test]
    fn a_sound_track_without_a_decoder_is_no_sound() {
        let report = "Input #0, avi, from 'x.avi':\n  Duration: 00:00:01.00, start: 0.0, bitrate: 1 kb/s\n  \
                      Stream #0:0: Video: h264, yuv420p, 64x36, 25 fps\n  \
                      Stream #0:1: Audio: none, 44100 Hz, stereo\n";
        let input = parse_input(report).expect("video");
        assert!(!input.has_audio);
        assert!(
            parse_input(&report.replace("Audio: none", "Audio: aac (LC)"))
                .expect("video")
                .has_audio
        );
    }

    /// The output stream line of a whole decode report.
    fn output(report: &str) -> OutputStream {
        report
            .lines()
            .skip_while(|line| !line.starts_with("Output #0"))
            .find_map(parse_output_stream)
            .expect("an output stream")
    }

    #[test]
    fn outputs() {
        let limited = |matrix| ColorInfo {
            matrix,
            range: ColorRange::Limited,
        };
        let h264 = output(fixture!("decode_h264-bt709"));
        assert_eq!(
            (h264.width, h264.height, h264.color),
            (64, 36, limited(ColorMatrix::Bt709))
        );
        // Turned while decoding.
        let rotated = output(fixture!("decode_rotated"));
        assert_eq!((rotated.width, rotated.height), (36, 64));
        assert_eq!(output(fixture!("decode_vp9-alpha")).color.range, ColorRange::Full);
    }

    #[test]
    fn the_avi_output_of_a_sound_decode() {
        let report = fixture!("decode_sound-avi");
        let video = output(report);
        assert_eq!((video.width, video.height), (64, 36));
        let channels = report
            .lines()
            .skip_while(|line| !line.starts_with("Output #0"))
            .find_map(parse_output_sound);
        assert_eq!(channels, Some(1));
        let stereo = "  Stream #0:1: Audio: pcm_f32le ([3][0][0][0] / 0x0003), 48000 Hz, stereo, flt, 3072 kb/s";
        assert_eq!(parse_output_sound(stereo), Some(2));
        assert_eq!(parse_output_sound(&stereo.replace("48000", "44100")), None);
        assert_eq!(parse_output_sound(&stereo.replace("stereo", "5.1")), None);
    }

    #[test]
    fn colour_tags() {
        let cases = [
            ("nv12, 640x480", ColorMatrix::Bt601, ColorRange::Limited),
            ("nv12, 1280x720", ColorMatrix::Bt709, ColorRange::Limited),
            ("nv12(progressive), 1920x1080", ColorMatrix::Bt709, ColorRange::Limited),
            (
                "nv12(pc, smpte170m, progressive), 1920x1080",
                ColorMatrix::Bt601,
                ColorRange::Full,
            ),
            (
                "nv12(tv, bt709/unknown/unknown, progressive), 64x36",
                ColorMatrix::Bt709,
                ColorRange::Limited,
            ),
            (
                "nv12(tv, unknown/bt709/bt709), 64x36",
                ColorMatrix::Bt601,
                ColorRange::Limited,
            ),
        ];
        for (tail, matrix, range) in cases {
            let line = format!("  Stream #0:0: Video: rawvideo (NV12 / 0x3231564E), {tail} [SAR 1:1], 30 fps");
            let stream = parse_output_stream(&line).expect(tail);
            assert_eq!(stream.color, ColorInfo { matrix, range }, "{tail}");
        }
    }
}
