//! The command line of one decode.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use bridge_platform::VideoKey;

/// The arguments that decode `path` as `key` plays it, from `seek` after the start of `key`.
///
/// Frames come out on stdout at the rate of the key: BGRA when the file has `alpha`, else NV12.
/// `decoder` forces a decoder, which only `libvpx` needs: the built-in VP8 and VP9 decoders drop
/// the alpha channel of `WebM` files.
///
/// There is no `-re`: Bridge reads the pipe at the frame rate, and a full pipe holds `ffmpeg`.
pub fn decode_args(path: &Path, key: &VideoKey, seek: Duration, alpha: bool, decoder: Option<&str>) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-hide_banner", "-nostdin", "-nostats", "-loglevel", "info"]
        .map(OsString::from)
        .to_vec();
    let mut push = |values: &[&str]| args.extend(values.iter().map(OsString::from));
    if let Some(decoder) = decoder {
        push(&["-c:v", decoder]);
    }
    // `ffmpeg` loops the file itself only when it plays all of it from the top: after a seek or
    // a trim the loop would not return to the right place, so the session starts it again.
    if streams_loop(key, seek) {
        push(&["-stream_loop", "-1"]);
    }
    let from = Duration::from_millis(key.start_ms) + seek;
    if !from.is_zero() {
        push(&["-ss", &seconds(from)]);
    }
    if let Some(end) = key.end_ms {
        push(&["-to", &seconds(Duration::from_millis(end))]);
    }
    args.push("-i".into());
    args.push(path.into());
    let filter = format!("setpts=PTS/{},fps={}", f64::from(key.rate_milli) / 1000.0, key.fps);
    let pixels = if alpha { "bgra" } else { "nv12" };
    // `V` skips cover pictures.
    args.extend(
        [
            "-map", "0:V:0", "-an", "-sn", "-dn", "-vf", &filter, "-pix_fmt", pixels, "-f", "rawvideo", "pipe:1",
        ]
        .map(OsString::from),
    );
    args
}

/// Whether [`decode_args`] asks `ffmpeg` to loop.
pub(crate) fn streams_loop(key: &VideoKey, seek: Duration) -> bool {
    key.looping && key.start_ms == 0 && key.end_ms.is_none() && seek.is_zero()
}

/// `ffmpeg` time syntax, to the millisecond.
fn seconds(time: Duration) -> String {
    format!("{}.{:03}", time.as_secs(), time.subsec_millis())
}

#[cfg(test)]
mod tests {
    use bridge_project::Rate;
    use pretty_assertions::assert_eq;

    use super::*;

    fn key() -> VideoKey {
        VideoKey {
            sha256: "0".repeat(64),
            start_ms: 0,
            end_ms: None,
            looping: false,
            rate_milli: 1000,
            fps: Rate::from_fps(30.0),
            restart_on_activate: false,
            autoplay: true,
        }
    }

    fn line(key: &VideoKey, seek_ms: u64, alpha: bool, decoder: Option<&str>) -> String {
        decode_args(Path::new("clip"), key, Duration::from_millis(seek_ms), alpha, decoder)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    const HEAD: &str = "-hide_banner -nostdin -nostats -loglevel info";
    const MAP: &str = "-map 0:V:0 -an -sn -dn -vf";

    #[test]
    fn the_command_line() {
        let looping = VideoKey { looping: true, ..key() };
        let trimmed = VideoKey {
            start_ms: 1500,
            end_ms: Some(4000),
            looping: true,
            rate_milli: 1500,
            fps: Rate::from_fps(29.97),
            ..key()
        };
        let nv12 = format!("{MAP} setpts=PTS/1,fps=30 -pix_fmt nv12 -f rawvideo pipe:1");
        let cases = [
            (line(&key(), 0, false, None), format!("{HEAD} -i clip {nv12}")),
            (
                line(&looping, 0, false, None),
                format!("{HEAD} -stream_loop -1 -i clip {nv12}"),
            ),
            (
                line(&looping, 250, false, None),
                format!("{HEAD} -ss 0.250 -i clip {nv12}"),
            ),
            (
                line(&trimmed, 500, false, None),
                format!(
                    "{HEAD} -ss 2.000 -to 4.000 -i clip {MAP} setpts=PTS/1.5,fps=30000/1001 -pix_fmt nv12 -f rawvideo pipe:1"
                ),
            ),
            (
                line(&key(), 0, true, Some("libvpx-vp9")),
                format!("{HEAD} -c:v libvpx-vp9 -i clip {MAP} setpts=PTS/1,fps=30 -pix_fmt bgra -f rawvideo pipe:1"),
            ),
        ];
        for (actual, expected) in cases {
            assert_eq!(actual, expected);
        }
    }
}
