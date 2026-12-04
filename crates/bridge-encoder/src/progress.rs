//! `ffmpeg -progress` output: `key=value` lines, one block per period, closed by `progress=`.

/// One `-progress` block. `None` where `ffmpeg` printed `N/A` or nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EncoderProgress {
    /// Frames encoded so far.
    pub frame: Option<u64>,
    /// Frames per second.
    pub fps: Option<f64>,
    /// Output bitrate in kbit/s.
    pub bitrate_kbps: Option<f64>,
    /// Bytes written to the output so far.
    pub total_size: Option<u64>,
    /// Encoding speed relative to real time.
    pub speed: Option<f64>,
    /// Frames dropped so far.
    pub dropped_frames: Option<u64>,
    /// `progress=end`: `ffmpeg` is finishing.
    pub end: bool,
}

impl EncoderProgress {
    /// `true` once the muxer wrote bytes to the output, so the publication is up.
    pub fn wrote_output(&self) -> bool {
        self.total_size.is_some_and(|size| size > 0)
    }
}

/// Reads `-progress` lines and returns each finished block.
#[derive(Debug, Default)]
pub struct ProgressParser {
    current: EncoderProgress,
}

impl ProgressParser {
    /// Feeds one line. Returns the block when the line closes it.
    pub fn push(&mut self, line: &str) -> Option<EncoderProgress> {
        let (key, value) = line.trim().split_once('=')?;
        let value = value.trim();
        match key.trim() {
            "frame" => self.current.frame = number(value),
            "fps" => self.current.fps = number(value),
            "bitrate" => self.current.bitrate_kbps = number(value.trim_end_matches("kbits/s")),
            "total_size" => self.current.total_size = number(value),
            "speed" => self.current.speed = number(value.trim_end_matches('x')),
            "drop_frames" => self.current.dropped_frames = number(value),
            "progress" => {
                let mut block = std::mem::take(&mut self.current);
                block.end = value == "end";
                return Some(block);
            }
            _ => {}
        }
        None
    }
}

fn number<T: std::str::FromStr>(value: &str) -> Option<T> {
    let value = value.trim();
    if value.is_empty() || value == "N/A" {
        None
    } else {
        value.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// Two blocks as `ffmpeg` 6.1 prints them while publishing.
    const SAMPLE: &str = "frame=0
fps=0.00
stream_0_0_q=0.0
bitrate=N/A
total_size=N/A
out_time_us=N/A
out_time_ms=N/A
out_time=N/A
dup_frames=0
drop_frames=0
speed=N/A
progress=continue
frame=31
fps=30.01
stream_0_0_q=28.0
bitrate=4489.3kbits/s
total_size=581632
out_time_us=1036372
out_time_ms=1036372
out_time=00:00:01.036372
dup_frames=0
drop_frames=2
speed=1.003x
progress=continue
";

    fn blocks(text: &str) -> Vec<EncoderProgress> {
        let mut parser = ProgressParser::default();
        text.lines().filter_map(|line| parser.push(line)).collect()
    }

    #[test]
    fn reads_blocks() {
        let blocks = blocks(SAMPLE);
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[0],
            EncoderProgress {
                frame: Some(0),
                fps: Some(0.0),
                dropped_frames: Some(0),
                ..EncoderProgress::default()
            }
        );
        assert!(!blocks[0].wrote_output());
        assert_eq!(
            blocks[1],
            EncoderProgress {
                frame: Some(31),
                fps: Some(30.01),
                bitrate_kbps: Some(4489.3),
                total_size: Some(581_632),
                speed: Some(1.003),
                dropped_frames: Some(2),
                end: false,
            }
        );
        assert!(blocks[1].wrote_output());
    }

    #[test]
    fn end_block() {
        let blocks = blocks("frame=10\nspeed= 1x\nprogress=end\n");
        assert_eq!(blocks[0].speed, Some(1.0));
        assert!(blocks[0].end);
    }

    #[test]
    fn junk_lines_are_skipped() {
        let blocks = blocks("garbage\nfps=abc\n\r\nprogress=continue\r\n");
        assert_eq!(blocks, vec![EncoderProgress::default()]);
    }
}
