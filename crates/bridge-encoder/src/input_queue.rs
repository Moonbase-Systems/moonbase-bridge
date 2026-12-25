//! Whether `ffmpeg` needs `-thread_queue_size` before an input.
//!
//! `ffmpeg` 6 reads each input on a thread with a queue of 8 packets, too short for a picture and
//! a sound that wait for each other. `ffmpeg` 7 has another scheduler that ignores the option for
//! an input, and `ffmpeg` 9.1 refuses it there and does not start. So only version 6 gets it.

use std::sync::atomic::{AtomicBool, Ordering};

/// What the version probe found, for the whole process.
static NEEDED: AtomicBool = AtomicBool::new(false);

/// Whether the arguments name the queue. False until a probe says otherwise: every version starts
/// without it.
pub(crate) fn needed() -> bool {
    NEEDED.load(Ordering::Relaxed)
}

/// Keeps what the first line of `ffmpeg -version` says.
pub(crate) fn keep(version_line: &str) {
    NEEDED.store(major(version_line) == Some(6), Ordering::Relaxed);
}

/// `6` of `ffmpeg version 6.1.1-3ubuntu5 ...` and of `ffmpeg version n6.1 ...`. `None` for a build
/// without a release number (`N-118193-g...`): those are newer.
fn major(version_line: &str) -> Option<u32> {
    let version = version_line.strip_prefix("ffmpeg version ")?;
    let version = version.strip_prefix('n').unwrap_or(version);
    let digits = version.find(|c: char| !c.is_ascii_digit()).unwrap_or(version.len());
    version[..digits].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_major_version_is_read_from_every_kind_of_build() {
        for (line, expected) in [
            ("ffmpeg version 6.1.1-3ubuntu5 Copyright (c) 2000-2023", Some(6)),
            ("ffmpeg version n9.1 Copyright (c) 2000-2026", Some(9)),
            ("ffmpeg version 7.1-full_build-www.gyan.dev Copyright", Some(7)),
            ("ffmpeg version 60 Copyright", Some(60)),
            ("ffmpeg version N-118193-g5f38c82536 Copyright", None),
            ("something else", None),
        ] {
            assert_eq!(major(line), expected, "{line}");
        }
    }
}
