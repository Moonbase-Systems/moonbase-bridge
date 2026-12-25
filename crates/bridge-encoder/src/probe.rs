//! What the local `ffmpeg` is and which encoders really work.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use bridge_contract::EncoderInfo;
use tokio::task::JoinSet;

use crate::encoders::{global_args_on, info, spec, upload_filter, video_args};
use crate::input_queue;
use crate::process::ffmpeg_command;
use crate::vaapi;

/// The first line of `ffmpeg -version`, for example `ffmpeg version 7.1 ...`. Ask before the first
/// job: the arguments depend on it.
pub async fn version(ffmpeg: &Path, timeout: Duration) -> Option<String> {
    let mut command = ffmpeg_command(ffmpeg);
    command.arg("-version").stdout(Stdio::piped());
    let output = tokio::time::timeout(timeout, command.output()).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::to_owned)?;
    input_queue::keep(&line);
    Some(line)
}

/// The encoders from `candidates` that encode a few frames on this machine, in candidate order.
///
/// A build lists `h264_nvenc` without an NVIDIA card, so the list alone proves nothing. Each
/// candidate encodes three small frames to `null`, in parallel, within `timeout`.
pub async fn probe_encoders(ffmpeg: &Path, candidates: &[&str], timeout: Duration) -> Vec<EncoderInfo> {
    let started = Instant::now();
    let listed = listed_encoders(ffmpeg, timeout).await;
    let mut tasks = JoinSet::new();
    for (index, id) in candidates.iter().enumerate() {
        let Some(spec) = spec(id) else { continue };
        if !listed.iter().any(|listed| listed == id) {
            tracing::debug!(encoder = id, "not in this ffmpeg build");
            continue;
        }
        let ffmpeg = ffmpeg.to_owned();
        tasks.spawn(async move { (index, spec, probe_one(&ffmpeg, spec.id, timeout).await) });
    }

    let mut working = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        let Ok((index, spec, result)) = joined else { continue };
        match result {
            Ok(()) => {
                tracing::info!(encoder = spec.id, "encoder works");
                working.push((index, info(spec)));
            }
            Err(reason) => tracing::info!(encoder = spec.id, %reason, "encoder does not work here"),
        }
    }
    working.sort_by_key(|(index, _)| *index);
    tracing::info!(elapsed = ?started.elapsed(), count = working.len(), "encoder probe finished");
    working.into_iter().map(|(_, info)| info).collect()
}

/// Video encoder names in `ffmpeg -encoders`.
async fn listed_encoders(ffmpeg: &Path, timeout: Duration) -> Vec<String> {
    let mut command = ffmpeg_command(ffmpeg);
    command.args(["-hide_banner", "-encoders"]).stdout(Stdio::piped());
    let Ok(Ok(output)) = tokio::time::timeout(timeout, command.output()).await else {
        return Vec::new();
    };
    parse_encoder_list(&String::from_utf8_lossy(&output.stdout))
}

/// Names from the `ffmpeg -encoders` table: lines like ` V....D libx264  libx264 H.264 ...`.
pub(crate) fn parse_encoder_list(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let flags = words.next()?;
            let name = words.next()?;
            (flags.len() == 6 && flags.starts_with('V') && name != "=").then(|| name.to_owned())
        })
        .collect()
}

/// One test encode. VA-API tries every card and keeps the first that works.
async fn probe_one(ffmpeg: &Path, id: &str, timeout: Duration) -> Result<(), String> {
    if id != "h264_vaapi" {
        return test_encode(ffmpeg, id, "", timeout).await;
    }
    let node = vaapi::first_working(vaapi::to_probe(), |node| async move {
        test_encode(ffmpeg, id, &node.to_string_lossy(), timeout).await
    })
    .await?;
    tracing::info!(node = %node.display(), "VA-API card chosen");
    vaapi::keep(&node);
    Ok(())
}

async fn test_encode(ffmpeg: &Path, id: &str, node: &str, timeout: Duration) -> Result<(), String> {
    let mut command = ffmpeg_command(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error"])
        .args(global_args_on(id, node))
        .args([
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x144:r=30:d=0.2",
            "-frames:v",
            "3",
        ])
        .args(upload_filter(id).into_iter().flat_map(|filter| ["-vf", filter]))
        .args(video_args(id))
        .args(["-f", "null", "-"])
        .stderr(Stdio::piped());
    match tokio::time::timeout(timeout, command.output()).await {
        Err(_) => Err(format!("no answer within {timeout:?}")),
        Ok(Err(error)) => Err(error.to_string()),
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => Err(failure_line(&String::from_utf8_lossy(&output.stderr))),
    }
}

/// The line of a failed probe that says why: the first one naming an error, else the last.
fn failure_line(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    lines
        .iter()
        .find(|line| {
            let line = line.to_lowercase();
            ["cannot", "error", "failed", "no capable", "not found"]
                .iter()
                .any(|word| line.contains(word))
        })
        .or(lines.last())
        .map_or_else(|| "failed".to_owned(), |line| (*line).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_encoder_table() {
        let text = "Encoders:
 V..... = Video
 A..... = Audio
 ------
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC (codec h264)
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)
 A....D aac                  AAC (Advanced Audio Coding)
";
        assert_eq!(parse_encoder_list(text), vec!["libx264", "h264_nvenc"]);
    }

    #[test]
    fn the_failure_line_names_the_error() {
        let stderr = "[h264_nvenc @ 0x1] Cannot load libcuda.so.1\n[vost#0:0 @ 0x1] Error while opening encoder\n[out#0/null @ 0x1] Nothing was written into output file\n";
        assert_eq!(failure_line(stderr), "[h264_nvenc @ 0x1] Cannot load libcuda.so.1");
        assert_eq!(failure_line(""), "failed");
    }
}
