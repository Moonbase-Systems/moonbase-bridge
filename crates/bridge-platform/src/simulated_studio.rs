//! A studio that is played from files (`--simulate-studio`, `docs/simulation.md`).
//!
//! A pack is a folder with `symulacja.json`, one video file for each camera and one WAV file for
//! each microphone, all of the same length. Bridge offers them as devices beside the real ones,
//! and a document uses them like any camera and microphone.
//!
//! Every device plays one shared timeline on the [`MediaClock`]: the position in the pack is the
//! time since the pack was loaded, modulo its length. A device that opens late joins at that
//! position, so pictures and sound stay together however they are opened and closed.
//!
//! This module holds the pack, the timeline, the device list and the microphones. The cameras need
//! `ffmpeg` and live in `bridge-encoder`.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use bridge_contract::{Device, DeviceId, DeviceKind, VideoMode, source_error_code};
use serde_json::Value;

use crate::audio_live::{AudioFormat, AudioKey, AudioSink, AudioWriter};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
use crate::clock::MediaClock;
use crate::list::{DeviceBackend, DeviceError};
use crate::live::{LiveError, LiveStatus};

/// The file that describes a pack.
pub const PACK_FILE: &str = "symulacja.json";
/// Starts the id of every simulated device.
pub const SIMULATED_PREFIX: &str = "sim:";
/// The only sample rate of a pack.
pub const PACK_SAMPLE_RATE: u32 = 48_000;

const MAX_PACK_BYTES: u64 = 1024 * 1024;
const MAX_DEVICES: usize = 32;
const MAX_SECONDS: f64 = 24.0 * 3600.0;
/// Frames of one packet of a microphone: 10 ms.
const PACKET_FRAMES: u64 = 480;
/// A microphone this far behind (the machine slept) goes on from now.
const MAX_BEHIND_FRAMES: u64 = PACK_SAMPLE_RATE as u64 / 2;

/// Why a pack cannot be used. The message names the file and the fault.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PackError(String);

/// One camera of a pack.
#[derive(Debug, Clone)]
pub struct SimulatedCamera {
    /// `sim:` and the path as the pack writes it.
    pub device_id: String,
    /// What the operator sees.
    pub name: String,
    /// The video file.
    pub file: PathBuf,
    /// Width of the pictures.
    pub width: u32,
    /// Height of the pictures.
    pub height: u32,
}

/// Where the samples of a WAV file are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavInfo {
    /// 1 or 2.
    pub channels: u16,
    /// Offset of the first sample in the file.
    pub data_offset: u64,
    /// Whole frames of the data chunk.
    pub frames: u64,
}

/// One microphone of a pack.
#[derive(Debug, Clone)]
pub struct SimulatedMicrophone {
    /// `sim:` and the path as the pack writes it.
    pub device_id: String,
    /// What the operator sees.
    pub name: String,
    /// The WAV file.
    pub file: PathBuf,
    /// What the file holds.
    pub wav: WavInfo,
}

/// A loaded pack and the moment its timeline started.
#[derive(Debug)]
pub struct SimulatedStudio {
    /// Length of the pack in milliseconds.
    duration_ms: u64,
    fps: u32,
    start_ns: u64,
    cameras: Vec<SimulatedCamera>,
    microphones: Vec<SimulatedMicrophone>,
}

impl SimulatedStudio {
    /// Reads and checks the pack in `dir`. The timeline starts now.
    ///
    /// # Errors
    ///
    /// When `symulacja.json` is missing or wrong, a file is missing, or a WAV file is not 16 bit
    /// PCM at 48 kHz.
    pub fn load(dir: &Path) -> Result<Self, PackError> {
        let value = read_json(&dir.join(PACK_FILE))?;
        let fault = |what: &str| PackError(format!("{PACK_FILE}: {what}"));
        if value.get("schema").and_then(Value::as_u64) != Some(1) {
            return Err(fault("\"schema\" must be 1"));
        }
        let seconds = value
            .get("durationSeconds")
            .and_then(Value::as_f64)
            .filter(|seconds| *seconds >= 0.001 && *seconds <= MAX_SECONDS)
            .ok_or_else(|| fault("\"durationSeconds\" must be a number above 0, at most a day"))?;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked to be a small positive number"
        )]
        let duration_ms = (seconds * 1000.0).round() as u64;
        let fps = whole(&value, "fps", 1, 120).ok_or_else(|| fault("\"fps\" must be a whole number, 1 to 120"))?;

        let mut cameras = Vec::new();
        for (index, entry) in list(&value, "cameras")?.iter().enumerate() {
            let at = format!("cameras[{index}]");
            let (device_id, name, file) = device_file(dir, entry, &at)?;
            let side = |key: &str| {
                whole(entry, key, 16, 4096)
                    .filter(|side| side % 2 == 0)
                    .ok_or_else(|| fault(&format!("{at}.{key} must be an even number, 16 to 4096")))
            };
            cameras.push(SimulatedCamera {
                device_id,
                name,
                file,
                width: side("width")?,
                height: side("height")?,
            });
        }
        let mut microphones = Vec::new();
        for (index, entry) in list(&value, "microphones")?.iter().enumerate() {
            let (device_id, name, file) = device_file(dir, entry, &format!("microphones[{index}]"))?;
            let wav = File::open(&file)
                .and_then(|mut open| read_wav_header(&mut open))
                .map_err(|error| PackError(format!("{}: {error}", file.display())))?;
            microphones.push(SimulatedMicrophone {
                device_id,
                name,
                file,
                wav,
            });
        }
        let mut ids: Vec<&str> = cameras
            .iter()
            .map(|camera| camera.device_id.as_str())
            .chain(microphones.iter().map(|microphone| microphone.device_id.as_str()))
            .collect();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(fault("a file is named twice"));
        }
        if ids.is_empty() {
            return Err(fault("no cameras and no microphones"));
        }
        Ok(Self {
            duration_ms,
            fps,
            start_ns: MediaClock::now_ns(),
            cameras,
            microphones,
        })
    }

    /// The cameras.
    pub fn cameras(&self) -> &[SimulatedCamera] {
        &self.cameras
    }

    /// The microphones.
    pub fn microphones(&self) -> &[SimulatedMicrophone] {
        &self.microphones
    }

    /// Pictures a second of every camera.
    pub const fn fps(&self) -> u32 {
        self.fps
    }

    /// Length of the pack.
    pub const fn duration_ns(&self) -> u64 {
        self.duration_ms * 1_000_000
    }

    /// When the timeline started, on the [`MediaClock`].
    pub const fn start_ns(&self) -> u64 {
        self.start_ns
    }

    /// Pictures of one round of the pack, per camera.
    pub const fn video_frames(&self) -> u64 {
        // Rounded up: the last picture of a length between two pictures is shown too.
        (self.duration_ms * self.fps as u64).div_ceil(1000)
    }

    /// The first picture that is due at `now_ns` or later: the round of the pack and the picture
    /// in it.
    pub fn next_video_frame(&self, now_ns: u64) -> (u64, u64) {
        let elapsed = now_ns.saturating_sub(self.start_ns);
        let (round, position) = (elapsed / self.duration_ns(), elapsed % self.duration_ns());
        let index = (u128::from(position) * u128::from(self.fps)).div_ceil(1_000_000_000);
        match u64::try_from(index) {
            Ok(index) if index < self.video_frames() => (round, index),
            _ => (round + 1, 0),
        }
    }

    /// When picture `index` of round `round` is due.
    pub fn video_due_ns(&self, round: u64, index: u64) -> u64 {
        self.start_ns + round * self.duration_ns() + index * 1_000_000_000 / u64::from(self.fps)
    }

    /// Sound frames of one round.
    pub const fn audio_frames(&self) -> u64 {
        self.duration_ms * (PACK_SAMPLE_RATE as u64 / 1000)
    }

    /// Whole sound frames since the timeline started.
    pub fn audio_frame_at(&self, now_ns: u64) -> u64 {
        let elapsed = u128::from(now_ns.saturating_sub(self.start_ns));
        u64::try_from(elapsed * u128::from(PACK_SAMPLE_RATE) / 1_000_000_000).unwrap_or(u64::MAX)
    }

    /// When sound frame `frame` of the timeline is due.
    pub fn audio_due_ns(&self, frame: u64) -> u64 {
        let ns = u128::from(frame) * 1_000_000_000 / u128::from(PACK_SAMPLE_RATE);
        self.start_ns + u64::try_from(ns).unwrap_or(u64::MAX)
    }

    /// The devices of the pack, as `devices.changed` lists them.
    pub fn devices(&self) -> Vec<Device> {
        let cameras = self.cameras.iter().map(|camera| {
            let mode = VideoMode {
                width: camera.width,
                height: camera.height,
                frame_rate: Some(f64::from(self.fps)),
            };
            Device {
                id: DeviceId::from(camera.device_id.as_str()),
                kind: DeviceKind::Camera,
                name: camera.name.clone(),
                is_default: false,
                video: Some(mode),
                formats: Some(vec![mode]),
            }
        });
        let microphones = self.microphones.iter().map(|microphone| Device {
            id: DeviceId::from(microphone.device_id.as_str()),
            kind: DeviceKind::AudioInput,
            name: microphone.name.clone(),
            is_default: false,
            video: None,
            formats: None,
        });
        cameras.chain(microphones).collect()
    }
}

fn read_json(path: &Path) -> Result<Value, PackError> {
    let fault = |error: &dyn std::fmt::Display| PackError(format!("{}: {error}", path.display()));
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|error| fault(&error))?
        .take(MAX_PACK_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|error| fault(&error))?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    serde_json::from_slice(bytes).map_err(|error| fault(&format!("not JSON: {error}")))
}

fn whole(value: &Value, key: &str, least: u64, most: u64) -> Option<u32> {
    let number = value.get(key)?.as_u64()?;
    (least..=most)
        .contains(&number)
        .then(|| u32::try_from(number).ok())
        .flatten()
}

fn list<'a>(value: &'a Value, key: &str) -> Result<&'a [Value], PackError> {
    value
        .get(key)
        .and_then(Value::as_array)
        .filter(|list| list.len() <= MAX_DEVICES)
        .map(Vec::as_slice)
        .ok_or_else(|| {
            PackError(format!(
                "{PACK_FILE}: \"{key}\" must be an array of at most {MAX_DEVICES}"
            ))
        })
}

/// The device id, the name and the file of one entry.
fn device_file(dir: &Path, entry: &Value, at: &str) -> Result<(String, String, PathBuf), PackError> {
    let written = entry
        .get("file")
        .and_then(Value::as_str)
        .ok_or_else(|| PackError(format!("{PACK_FILE}: {at}.file must be a string")))?;
    let relative = Path::new(written);
    let inside = !written.contains('\\')
        && relative
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    let stem = relative.file_stem().and_then(|stem| stem.to_str());
    let (true, Some(stem)) = (inside, stem) else {
        return Err(PackError(format!(
            "{PACK_FILE}: {at}.file must be a path inside the pack, with `/`: {written}"
        )));
    };
    let file = dir.join(relative);
    if !fs::metadata(&file).is_ok_and(|meta| meta.is_file()) {
        return Err(PackError(format!("{PACK_FILE}: {at}.file: no file {}", file.display())));
    }
    Ok((
        format!("{SIMULATED_PREFIX}{written}"),
        format!("Symulacja: {stem}"),
        file,
    ))
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

/// Reads the chunks of a WAV file up to its samples. Only 16 bit PCM at 48 kHz, mono or stereo.
///
/// # Errors
///
/// When the file cannot be read or is something else.
pub fn read_wav_header(file: &mut (impl Read + Seek)) -> io::Result<WavInfo> {
    let mut head = [0; 12];
    file.read_exact(&mut head)?;
    if &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
        return Err(invalid("not a WAV file"));
    }
    let length = file.seek(SeekFrom::End(0))?;
    let mut at = 12;
    let mut channels = None;
    loop {
        file.seek(SeekFrom::Start(at))?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)
            .map_err(|_| invalid("a WAV file without samples"))?;
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        match &chunk[..4] {
            b"fmt " => {
                if size < 16 {
                    return Err(invalid("a short \"fmt \" chunk"));
                }
                let mut format = [0; 40];
                let take = usize::try_from(size.min(40)).unwrap_or(40);
                file.read_exact(&mut format[..take])?;
                let word = |i: usize| u16::from_le_bytes([format[i], format[i + 1]]);
                let rate = u32::from_le_bytes([format[4], format[5], format[6], format[7]]);
                // 0xFFFE: the extensible form, whose real format is in the subtype.
                let tag = if word(0) == 0xFFFE && take == 40 {
                    word(24)
                } else {
                    word(0)
                };
                if tag != 1 || word(14) != 16 || rate != PACK_SAMPLE_RATE || !(1..=2).contains(&word(2)) {
                    return Err(invalid("expected 16 bit PCM at 48000 Hz, mono or stereo"));
                }
                channels = Some(word(2));
            }
            b"data" => {
                let channels = channels.ok_or_else(|| invalid("\"data\" before \"fmt \""))?;
                let data_offset = at + 8;
                // A writer that did not know the length leaves a size past the end.
                let bytes = size.min(length.saturating_sub(data_offset));
                return Ok(WavInfo {
                    channels,
                    data_offset,
                    frames: bytes / (2 * u64::from(channels)),
                });
            }
            _ => {}
        }
        // Chunks are padded to an even size.
        at += 8 + size + (size & 1);
    }
}

/// A [`DeviceBackend`] that lists the devices of a pack after those of the system.
pub struct SimulatedDevices {
    inner: Box<dyn DeviceBackend>,
    last: Vec<Device>,
    extra: Vec<Device>,
}

impl SimulatedDevices {
    /// The pack on top of `inner`.
    pub fn new(inner: Box<dyn DeviceBackend>, studio: &SimulatedStudio) -> Self {
        Self {
            inner,
            last: Vec::new(),
            extra: studio.devices(),
        }
    }
}

impl DeviceBackend for SimulatedDevices {
    fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        // A system that cannot list its devices still has the pack.
        match self.inner.list() {
            Ok(devices) => self.last = devices,
            Err(error) => tracing::debug!(%error, "cannot list the devices of the system"),
        }
        Ok(self.last.iter().chain(&self.extra).cloned().collect())
    }
}

impl std::fmt::Debug for SimulatedDevices {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SimulatedDevices").finish_non_exhaustive()
    }
}

/// Opens the microphones of a pack, and every other key from `inner`.
pub struct SimulatedMicrophones {
    studio: Arc<SimulatedStudio>,
    inner: Box<dyn AudioSessionFactory>,
}

impl SimulatedMicrophones {
    /// The microphones of `studio` on top of `inner`.
    pub fn new(studio: Arc<SimulatedStudio>, inner: Box<dyn AudioSessionFactory>) -> Self {
        Self { studio, inner }
    }
}

impl std::fmt::Debug for SimulatedMicrophones {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SimulatedMicrophones").finish_non_exhaustive()
    }
}

fn failure(code: &'static str, message: String) -> LiveError {
    LiveError { code, message }
}

impl AudioSessionFactory for SimulatedMicrophones {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        let AudioKey::Input { endpoint } = key else {
            return self.inner.open(key, sink);
        };
        if !endpoint.starts_with(SIMULATED_PREFIX) {
            return self.inner.open(key, sink);
        }
        let Some(microphone) = self
            .studio
            .microphones
            .iter()
            .find(|microphone| &microphone.device_id == endpoint)
        else {
            return Err(failure(
                source_error_code::DEVICE_LOST,
                format!("the simulation has no microphone {endpoint}"),
            ));
        };
        let file = File::open(&microphone.file).map_err(|error| {
            failure(
                source_error_code::DEVICE_LOST,
                format!("cannot open {}: {error}", microphone.file.display()),
            )
        })?;
        let format = AudioFormat {
            sample_rate: PACK_SAMPLE_RATE,
            channels: microphone.wav.channels,
        };
        let writer = sink.start(format);
        let stop = Arc::new(AtomicBool::new(false));
        let player = Microphone {
            studio: Arc::clone(&self.studio),
            file,
            wav: microphone.wav,
            writer,
            sink,
            bytes: Vec::new(),
            samples: Vec::new(),
        };
        let flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("sim-microphone".to_owned())
            .spawn(move || player.run(&flag))
            .map_err(|error| failure(source_error_code::UNSUPPORTED, error.to_string()))?;
        Ok(Box::new(MicrophoneSession {
            stop,
            thread: Some(thread),
        }))
    }
}

struct MicrophoneSession {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl AudioSession for MicrophoneSession {}

impl Drop for MicrophoneSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Microphone {
    studio: Arc<SimulatedStudio>,
    file: File,
    wav: WavInfo,
    writer: AudioWriter,
    sink: AudioSink,
    bytes: Vec<u8>,
    samples: Vec<f32>,
}

impl Microphone {
    /// Writes each packet of 10 ms once its time has passed, as a device does.
    fn run(mut self, stop: &AtomicBool) {
        let _priority = crate::pro_audio_thread();
        // Join the timeline where it is now.
        let mut next = self.studio.audio_frame_at(MediaClock::now_ns());
        while !stop.load(Ordering::Relaxed) {
            let now = self.studio.audio_frame_at(MediaClock::now_ns());
            if now.saturating_sub(next) > MAX_BEHIND_FRAMES {
                self.writer.mark_discontinuity();
                next = now - PACKET_FRAMES;
            }
            while next + PACKET_FRAMES <= now {
                if let Err(error) = self.read(next) {
                    self.sink.set_status(LiveStatus::Failed(failure(
                        source_error_code::DEVICE_LOST,
                        format!("cannot read the WAV file: {error}"),
                    )));
                    return;
                }
                self.writer.write(&self.samples, Some(self.studio.audio_due_ns(next)));
                if self.sink.status() == LiveStatus::Starting {
                    self.sink.set_status(LiveStatus::Live);
                }
                next += PACKET_FRAMES;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Fills `samples` with the packet that starts at frame `first` of the timeline. Past the end
    /// of a file that is shorter than the pack there is silence.
    fn read(&mut self, first: u64) -> io::Result<()> {
        let channels = usize::from(self.wav.channels);
        let round = self.studio.audio_frames();
        self.samples.clear();
        let mut done = 0;
        while done < PACKET_FRAMES {
            let position = (first + done) % round;
            // Up to the end of the round: the rest comes from the start of the file.
            let frames = (PACKET_FRAMES - done).min(round - position);
            let held = frames.min(self.wav.frames.saturating_sub(position));
            let width = 2 * u64::from(self.wav.channels);
            self.bytes.resize(usize::try_from(held * width).unwrap_or(0), 0);
            if held > 0 {
                self.file
                    .seek(SeekFrom::Start(self.wav.data_offset + position * width))?;
                self.file.read_exact(&mut self.bytes)?;
            }
            self.samples.extend(
                self.bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32768.0),
            );
            let silent = usize::try_from(frames - held).unwrap_or(0) * channels;
            self.samples.resize(self.samples.len() + silent, 0.0);
            done += frames;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "simulated_studio_tests.rs"]
mod tests;
