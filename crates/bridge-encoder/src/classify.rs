//! Why `ffmpeg` failed, from the end of its stderr.

/// Stable reason in `output_failed.details.reason`. Studio builds its text from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    /// No `ffmpeg` executable.
    FfmpegMissing,
    /// The process could not be started.
    SpawnFailed,
    /// No data reached the server within the connect timeout.
    ConnectTimeout,
    /// The server address does not resolve.
    HostNotFound,
    /// The server refused or did not answer the connection.
    ConnectionRefused,
    /// The server rejected the key or the credentials.
    AuthFailed,
    /// The video encoder could not open.
    EncoderFailed,
    /// The publication ended for another reason.
    Exited,
}

impl FailureReason {
    /// The wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FfmpegMissing => "ffmpeg_missing",
            Self::SpawnFailed => "spawn_failed",
            Self::ConnectTimeout => "connect_timeout",
            Self::HostNotFound => "host_not_found",
            Self::ConnectionRefused => "connection_refused",
            Self::AuthFailed => "auth_failed",
            Self::EncoderFailed => "encoder_failed",
            Self::Exited => "exited",
        }
    }
}

const ENCODER: [&str; 10] = [
    "error while opening encoder",
    "cannot load nvcuda",
    "cannot load libnvidia-encode",
    "no capable devices found",
    "no nvenc capable devices",
    "openencodesessionex failed",
    "failed to initialise vaapi",
    "unknown encoder",
    "error initializing output stream",
    "error creating a mfx session",
];
// Bare status numbers would match hex addresses such as `0x55a401`, so only words count.
const AUTH: [&str; 5] = [
    "unauthorized",
    "forbidden",
    "authentication",
    "netstream.publish.badname",
    "netconnection.connect.rejected",
];
const HOST: [&str; 4] = [
    "failed to resolve hostname",
    "name or service not known",
    "no such host",
    "temporary failure in name resolution",
];
const REFUSED: [&str; 5] = [
    "connection refused",
    "connection timed out",
    "no route to host",
    "network is unreachable",
    "cannot open connection",
];

/// `ffmpeg` could not open Bridge's PCM input. On Windows the cause is only "Error number -138",
/// so the line that names the input decides, before "connection refused" can match.
const PCM_INPUT: [&str; 1] = ["error opening input file tcp://"];

/// The reason for an exit nobody asked for, from the last lines of stderr.
pub fn classify(stderr: &[String]) -> FailureReason {
    let text = stderr.join("\n").to_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if any(&PCM_INPUT) {
        FailureReason::SpawnFailed
    } else if any(&ENCODER) {
        FailureReason::EncoderFailed
    } else if any(&AUTH) {
        FailureReason::AuthFailed
    } else if any(&HOST) {
        FailureReason::HostNotFound
    } else if any(&REFUSED) {
        FailureReason::ConnectionRefused
    } else {
        FailureReason::Exited
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(lines: &[&str]) -> FailureReason {
        classify(&lines.iter().map(|line| (*line).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn recorded_failures() {
        let cases: [(&[&str], FailureReason); 7] = [
            (
                &[
                    "[tcp @ 0x55] Connection to tcp://127.0.0.1:1935?tcp_nodelay=0 failed: Connection refused",
                    "[out#0/flv @ 0x55] Error opening output rtmp://127.0.0.1:1935/live/****: Connection refused",
                ],
                FailureReason::ConnectionRefused,
            ),
            (
                &["[tcp @ 0x55] Failed to resolve hostname nope.invalid: Name or service not known"],
                FailureReason::HostNotFound,
            ),
            (
                &[
                    "[h264_nvenc @ 0x55] Cannot load libnvidia-encode.so.1",
                    "[vost#0:0/h264_nvenc @ 0x55] Error while opening encoder - maybe incorrect parameters",
                ],
                FailureReason::EncoderFailed,
            ),
            (
                &["[rtmp @ 0x55] Server error: Authentication failed"],
                FailureReason::AuthFailed,
            ),
            (
                &["[rtmp @ 0x55] Server error: NetStream.Publish.BadName"],
                FailureReason::AuthFailed,
            ),
            (
                &[
                    "[flv @ 0x55] Failed to update header with correct duration.",
                    "Broken pipe",
                ],
                FailureReason::Exited,
            ),
            (&[], FailureReason::Exited),
        ];
        for (lines, expected) in cases {
            assert_eq!(reason(lines), expected, "{lines:?}");
        }
    }

    #[test]
    fn a_failed_pcm_input_is_a_spawn_failure() {
        assert_eq!(
            reason(&[
                "[in#1 @ 000001c5] Error opening input: Error number -138 occurred",
                "Error opening input file tcp://127.0.0.1:9.",
            ]),
            FailureReason::SpawnFailed
        );
        assert_eq!(
            reason(&[
                "[tcp @ 0x1] Connection to tcp://127.0.0.1:1935 failed: Connection refused",
                "[out#0/flv @ 0x1] Error opening output rtmp://127.0.0.1:1935/live/****: Connection refused",
            ]),
            FailureReason::ConnectionRefused
        );
    }

    #[test]
    fn wire_strings_are_snake_case() {
        assert_eq!(FailureReason::ConnectionRefused.as_str(), "connection_refused");
        assert_eq!(FailureReason::FfmpegMissing.as_str(), "ffmpeg_missing");
    }
}
