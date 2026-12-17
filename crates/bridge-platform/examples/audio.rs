//! Lists the audio inputs of this machine. With the number of an input it also records that input
//! to `audio.wav` and prints how far the device clock drifts against QPC and how evenly its
//! packets arrive. Unplug the microphone, or open it in exclusive mode in another program, to see
//! `device_lost` and `device_busy`.
//!
//! `just audio-win` runs it on Windows. Arguments: the number of the input in the list, then
//! seconds (default 30). Without arguments it only lists: nothing is recorded unless a number
//! is given.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    reason = "a diagnostic tool: seconds and ppm of a few minutes of samples"
)]

use std::time::{Duration, Instant};

use bridge_contract::DeviceKind;
use bridge_platform::{AudioKey, AudioManager, system_audio_sessions, system_backend};

/// An IEEE float WAV file: a 44-byte header and the samples.
fn wav(rate: u32, channels: u16, samples: &[f32]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len() * 4).unwrap_or(u32::MAX);
    let mut file = Vec::with_capacity(44 + samples.len() * 4);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16_u32.to_le_bytes());
    file.extend_from_slice(&3_u16.to_le_bytes());
    file.extend_from_slice(&channels.to_le_bytes());
    file.extend_from_slice(&rate.to_le_bytes());
    file.extend_from_slice(&(rate * u32::from(channels) * 4).to_le_bytes());
    file.extend_from_slice(&(channels * 4).to_le_bytes());
    file.extend_from_slice(&32_u16.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        file.extend_from_slice(&sample.to_le_bytes());
    }
    file
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("bridge_platform=debug"))
        .init();
    let inputs: Vec<_> = system_backend()
        .list()?
        .into_iter()
        .filter(|device| device.kind == DeviceKind::AudioInput)
        .collect();
    if inputs.is_empty() {
        println!("no audio input");
    }
    for (index, input) in inputs.iter().enumerate() {
        let default = if input.is_default { " default" } else { "" };
        println!("{index}: {} ({}){default}", input.name, input.id);
    }
    let Some(number) = std::env::args().nth(1) else {
        println!("nothing recorded: give the number of an input to record it");
        return Ok(());
    };
    let input = number
        .parse::<usize>()
        .ok()
        .and_then(|index| inputs.get(index))
        .ok_or("no such input")?;
    let seconds: u64 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(30);
    println!("recording {} for {seconds} s", input.name);

    let manager = AudioManager::spawn(system_audio_sessions())?;
    let subscription = manager.acquire(AudioKey::Input {
        endpoint: input.id.0.clone(),
    });
    let live = subscription.live().clone();
    let status = live.status.clone();

    let started = Instant::now();
    let mut last_status = format!("{:?}", *status.borrow());
    println!("[{:>5.1}s] status {last_status}", 0.0);
    let mut reader = None;
    let mut samples: Vec<f32> = Vec::new();
    let mut buffer = vec![0.0_f32; 48_000];
    let mut last_end = None;
    let mut marks: Vec<(u64, u64)> = Vec::new();
    let mut spacings: Vec<u64> = Vec::new();
    while started.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(1));
        let now = format!("{:?}", *status.borrow());
        if now != last_status {
            println!("[{:>5.1}s] status {now}", started.elapsed().as_secs_f64());
            last_status = now;
        }
        if let Some(fresh) = live.take_reader() {
            if reader.is_some() {
                // A new open: record again from here, in whatever format it has.
                println!("[{:>5.1}s] reopened", started.elapsed().as_secs_f64());
                samples.clear();
                marks.clear();
                spacings.clear();
                last_end = None;
            }
            reader = Some(fresh);
        }
        let Some(reader) = reader.as_mut() else {
            continue;
        };
        let frames = reader.read(&mut buffer);
        samples.extend_from_slice(&buffer[..frames * usize::from(reader.format().channels)]);
        if let Some(end) = reader.last_packet_end_ns()
            && last_end != Some(end)
        {
            if let Some(previous) = last_end {
                spacings.push(end.saturating_sub(previous));
            }
            last_end = Some(end);
            marks.push((end, reader.written_frames()));
        }
    }
    let Some(reader) = reader else {
        println!("no packet arrived");
        return Ok(());
    };
    let format = reader.format();
    let channels = usize::from(format.channels);
    let frames = samples.len() / channels;
    println!(
        "format {} Hz, {} channels; {frames} frames, {:.2} s",
        format.sample_rate,
        format.channels,
        frames as f64 / f64::from(format.sample_rate)
    );
    println!(
        "{} discontinuities, {} frames dropped",
        reader.discontinuities(),
        reader.dropped_frames()
    );
    if let (Some(&(end0, frames0)), Some(&(end1, frames1))) = (marks.first(), marks.last())
        && end1 > end0
    {
        let secs = (end1 - end0) as f64 / 1e9;
        let rate = (frames1 - frames0) as f64 * 1e9 / (end1 - end0) as f64 / f64::from(format.sample_rate);
        println!(
            "{:+.1} ppm against QPC (+/-{:.0} ppm for 1 ms of stamp jitter; run 60 s or more for +/-20 ppm)",
            (rate - 1.0) * 1e6,
            1e3 / secs
        );
    }
    if !spacings.is_empty() {
        let mut sorted = spacings.clone();
        sorted.sort_unstable();
        let median = sorted[sorted.len() / 2];
        let mean = spacings.iter().sum::<u64>() as f64 / spacings.len() as f64;
        let late = spacings.iter().filter(|&&gap| gap > 2 * median).count();
        println!(
            "packet spacing in QPC: min {:.2} ms, mean {:.2} ms, max {:.2} ms; {late} above twice the median",
            sorted[0] as f64 / 1e6,
            mean / 1e6,
            sorted[sorted.len() - 1] as f64 / 1e6
        );
    }
    std::fs::write("audio.wav", wav(format.sample_rate, format.channels, &samples))?;
    println!("saved audio.wav");
    Ok(())
}
