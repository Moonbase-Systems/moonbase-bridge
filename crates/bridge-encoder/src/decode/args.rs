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
    let mut args = input_args(path, key, seek, decoder);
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

/// The arguments of one decode of `path`: [`decode_args`], unless the key asks for sound
/// (`key.sound`) and the file has a sound track (`has_audio`). Then picture and sound come out of
/// the one `ffmpeg` in one AVI stream on stdout, so that they loop and seek together.
///
/// Everything else, a key without sound above all, gets exactly the arguments it always had.
pub fn decode_args_for(
    path: &Path,
    key: &VideoKey,
    seek: Duration,
    alpha: bool,
    decoder: Option<&str>,
    has_audio: bool,
) -> Vec<OsString> {
    if key.sound && has_audio {
        sound_args(path, key, seek, alpha, decoder)
    } else {
        decode_args(path, key, seek, alpha, decoder)
    }
}

/// The arguments of a decode with sound: the picture filters of [`decode_args`], and the sound
/// track at 48 kHz `f32`, mono or stereo as the file is (`-ac 2` would lower a mono file by 3 dB),
/// both in one `-f avi` stream on stdout.
///
/// - `aresample=async=1:min_hard_comp=0.005` keeps the sound on the time line of the picture
///   over every loop. The default (`min_hard_comp=0.1`) lets up to 100 ms build up first.
/// - `-max_interleave_delta 1000000` limits how long `ffmpeg` holds picture while it waits for
///   sound that is shorter than the picture. The default is 10 s of raw frames.
/// - `fps=...:start_time=0` puts the first picture at zero. After a seek between two pictures it
///   would be one picture later, and the AVI muxer fills that gap with an empty picture.
/// - A speed below 0.5 needs two `atempo` filters, because one reaches only 0.5.
fn sound_args(path: &Path, key: &VideoKey, seek: Duration, alpha: bool, decoder: Option<&str>) -> Vec<OsString> {
    let mut args = input_args(path, key, seek, decoder);
    let picture = format!(
        "setpts=PTS/{},fps={}:start_time=0",
        f64::from(key.rate_milli) / 1000.0,
        key.fps
    );
    let filter = format!(
        "[0:V:0]{picture}[v];[0:a:0]aresample=48000:async=1:min_hard_comp=0.005:first_pts=0{},\
         aformat=sample_fmts=flt:channel_layouts=mono|stereo[a]",
        tempo(key.rate_milli)
    );
    let pixels = if alpha { "bgra" } else { "nv12" };
    args.extend(
        [
            "-filter_complex",
            &filter,
            "-map",
            "[v]",
            "-map",
            "[a]",
            "-c:v",
            "rawvideo",
            "-pix_fmt",
            pixels,
            "-c:a",
            "pcm_f32le",
            "-max_interleave_delta",
            "1000000",
            "-f",
            "avi",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    args
}

/// `atempo` filters for a speed in thousandths, each with a comma before it. None at normal speed.
fn tempo(rate_milli: u32) -> String {
    if rate_milli == 1000 {
        String::new()
    } else if rate_milli >= 500 {
        format!(",atempo={}", f64::from(rate_milli) / 1000.0)
    } else {
        format!(",atempo=0.5,atempo={}", f64::from(rate_milli) * 2.0 / 1000.0)
    }
}

/// Everything before the output: the options of the input and the input itself.
fn input_args(path: &Path, key: &VideoKey, seek: Duration, decoder: Option<&str>) -> Vec<OsString> {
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
            sound: false,
            preview: false,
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
    fn the_preview_copy_of_a_film_with_sound_decodes_no_sound() {
        let preview = VideoKey { sound: true, ..key() }.for_preview();
        assert!(!preview.sound);
        assert!(line(&preview, 0, false, None).contains(MAP), "-an is in it");
        assert_eq!(line(&preview, 0, false, None), line(&key(), 0, false, None));
    }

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

    fn sound_line(key: &VideoKey, seek_ms: u64, alpha: bool, decoder: Option<&str>, has_audio: bool) -> String {
        decode_args_for(
            Path::new("clip"),
            key,
            Duration::from_millis(seek_ms),
            alpha,
            decoder,
            has_audio,
        )
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
    }

    fn graph(picture: &str, tempo: &str) -> String {
        format!(
            "[0:V:0]{picture}[v];[0:a:0]aresample=48000:async=1:min_hard_comp=0.005:first_pts=0{tempo},\
             aformat=sample_fmts=flt:channel_layouts=mono|stereo[a]"
        )
    }

    fn tail(pixels: &str) -> String {
        format!(
            "-map [v] -map [a] -c:v rawvideo -pix_fmt {pixels} -c:a pcm_f32le -max_interleave_delta 1000000 -f avi pipe:1"
        )
    }

    #[test]
    fn a_key_without_sound_gets_exactly_the_arguments_it_always_had() {
        let trimmed = VideoKey {
            start_ms: 1500,
            end_ms: Some(4000),
            looping: true,
            rate_milli: 1500,
            fps: Rate::from_fps(29.97),
            ..key()
        };
        for key in [key(), VideoKey { looping: true, ..key() }, trimmed] {
            for (alpha, decoder) in [(false, None), (true, Some("libvpx-vp9"))] {
                let today = line(&key, 250, alpha, decoder);
                // The file has a sound track, the key does not ask for it.
                assert_eq!(sound_line(&key, 250, alpha, decoder, true), today);
                assert_eq!(sound_line(&key, 250, alpha, decoder, false), today);
                // The key asks, the file has none.
                let asking = VideoKey {
                    sound: true,
                    ..key.clone()
                };
                assert_eq!(sound_line(&asking, 250, alpha, decoder, false), today);
            }
        }
    }

    #[test]
    fn a_key_with_sound_and_a_sound_track_writes_picture_and_sound_into_one_avi() {
        let sound = VideoKey { sound: true, ..key() };
        let looping = VideoKey {
            looping: true,
            ..sound.clone()
        };
        let trimmed = VideoKey {
            start_ms: 1500,
            end_ms: Some(4000),
            looping: true,
            rate_milli: 1500,
            fps: Rate::from_fps(29.97),
            ..sound.clone()
        };
        let cases = [
            (
                sound_line(&sound, 0, false, None, true),
                format!(
                    "{HEAD} -i clip -filter_complex {} {}",
                    graph("setpts=PTS/1,fps=30:start_time=0", ""),
                    tail("nv12")
                ),
            ),
            (
                sound_line(&looping, 0, false, None, true),
                format!(
                    "{HEAD} -stream_loop -1 -i clip -filter_complex {} {}",
                    graph("setpts=PTS/1,fps=30:start_time=0", ""),
                    tail("nv12")
                ),
            ),
            (
                // The same range and seek for both: they are input options.
                sound_line(&trimmed, 500, false, None, true),
                format!(
                    "{HEAD} -ss 2.000 -to 4.000 -i clip -filter_complex {} {}",
                    graph("setpts=PTS/1.5,fps=30000/1001:start_time=0", ",atempo=1.5"),
                    tail("nv12")
                ),
            ),
            (
                sound_line(&sound, 0, true, Some("libvpx-vp9"), true),
                format!(
                    "{HEAD} -c:v libvpx-vp9 -i clip -filter_complex {} {}",
                    graph("setpts=PTS/1,fps=30:start_time=0", ""),
                    tail("bgra")
                ),
            ),
        ];
        for (actual, expected) in cases {
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn the_sound_path_keeps_the_sound_on_the_time_line_and_the_pipe_short() {
        let line = sound_line(&VideoKey { sound: true, ..key() }, 0, false, None, true);
        // Without these two the sound drifts by 100 ms and the pipe holds 10 s of raw frames.
        assert!(line.contains("min_hard_comp=0.005"), "{line}");
        assert!(line.contains("-max_interleave_delta 1000000"), "{line}");
        assert!(line.contains(":async=1:"), "{line}");
        assert!(!line.contains("-an"), "{line}");
    }

    #[test]
    fn a_slow_speed_takes_two_tempo_filters() {
        let speeds = [
            (4000, ",atempo=4"),
            (1000, ""),
            (500, ",atempo=0.5"),
            (499, ",atempo=0.5,atempo=0.998"),
            (300, ",atempo=0.5,atempo=0.6"),
            (250, ",atempo=0.5,atempo=0.5"),
        ];
        for (rate_milli, expected) in speeds {
            assert_eq!(tempo(rate_milli), expected, "{rate_milli}");
        }
    }
}
