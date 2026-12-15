//! WASAPI formats and errors as plain functions (stage 9, D4). Nothing here touches the system, so
//! the code is tested on every operating system; the Windows session in `windows/audio_capture.rs`
//! only calls it.

use bridge_contract::source_error_code;

use crate::audio_live::AudioFormat;
use crate::live::LiveError;

/// The shared-mode buffer the session asks for: 20 ms, in 100 ns units (D4).
pub(crate) const BUFFER_100NS: i64 = 200_000;
/// How long the capture thread waits for the buffer event before it looks at the stop flag.
pub(crate) const WAIT_MS: u32 = 100;
/// An input without a packet for this long is lost (D14).
pub(crate) const INPUT_STARVED_NS: u64 = 2_000_000_000;

pub(crate) const WAVE_FORMAT_PCM: u16 = 1;
pub(crate) const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
pub(crate) const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM`, as the 128 bits of the GUID.
pub(crate) const SUBTYPE_PCM: u128 = 0x0000_0001_0000_0010_8000_00aa_0038_9b71;
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`, as the 128 bits of the GUID.
pub(crate) const SUBTYPE_IEEE_FLOAT: u128 = 0x0000_0003_0000_0010_8000_00aa_0038_9b71;

/// The name of a capture device in error texts. Only a microphone gets the privacy hint.
pub(crate) const MICROPHONE: &str = "microphone";

/// The name of an output a loopback reads in error texts.
pub(crate) const OUTPUT: &str = "output";
/// The name of the system audio capture in error texts.
pub(crate) const SYSTEM_AUDIO: &str = "system audio";
/// The name of the monitor's output in error texts.
pub(crate) const MONITOR_OUTPUT: &str = "monitor output";

/// The HRESULTs Bridge tells apart. The `windows` crate has no `E_NOTFOUND`, only `ERROR_NOT_FOUND`.
pub(crate) mod hresult {
    pub(crate) const E_NOTFOUND: u32 = 0x8007_0490;
    pub(crate) const E_ACCESSDENIED: u32 = 0x8007_0005;
    pub(crate) const AUDCLNT_E_DEVICE_INVALIDATED: u32 = 0x8889_0004;
    pub(crate) const AUDCLNT_E_DEVICE_IN_USE: u32 = 0x8889_000A;
    pub(crate) const AUDCLNT_E_SERVICE_NOT_RUNNING: u32 = 0x8889_0010;
}

/// How a device stores one sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleKind {
    F32,
    I16,
    /// Three packed bytes.
    I24,
    I32,
}

impl SampleKind {
    const fn bytes(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I16 => 2,
            Self::I24 => 3,
        }
    }
}

/// The fields of a `WAVEFORMATEX` (and its extensible tail) that matter, read by the Windows code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaveDescription {
    pub tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
    pub block_align: u16,
    /// `wValidBitsPerSample` of an extensible format.
    pub valid_bits: Option<u16>,
    /// `SubFormat` of an extensible format.
    pub sub_format: Option<u128>,
}

/// A device's mix format, as far as Bridge reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DeviceFormat {
    pub sample_rate: u32,
    pub channels: usize,
    pub kind: SampleKind,
    pub block_align: usize,
}

fn unsupported(message: String) -> LiveError {
    LiveError {
        code: source_error_code::UNSUPPORTED,
        message,
    }
}

impl DeviceFormat {
    /// F32: tag 3, or extensible with IEEE float and 32 bits. I16, I24 and I32: tag 1, or
    /// extensible with PCM, and 16, 24 or 32 bits (32 bits with 24 valid is I32). Anything else is
    /// unsupported, and so is a block that is not `channels * bits / 8` or no channels.
    pub(crate) fn from_wave(device: &str, wave: WaveDescription) -> Result<Self, LiveError> {
        let kind = match (wave.tag, wave.sub_format) {
            (WAVE_FORMAT_IEEE_FLOAT, _) | (WAVE_FORMAT_EXTENSIBLE, Some(SUBTYPE_IEEE_FLOAT)) if wave.bits == 32 => {
                Some(SampleKind::F32)
            }
            (WAVE_FORMAT_PCM, _) | (WAVE_FORMAT_EXTENSIBLE, Some(SUBTYPE_PCM)) => match wave.bits {
                16 => Some(SampleKind::I16),
                24 => Some(SampleKind::I24),
                32 => Some(SampleKind::I32),
                _ => None,
            },
            _ => None,
        };
        let Some(kind) = kind else {
            return Err(unsupported(format!(
                "the {device} format is not supported (tag 0x{:04X}, {} bits)",
                wave.tag, wave.bits
            )));
        };
        let channels = usize::from(wave.channels);
        let block_align = usize::from(wave.block_align);
        if channels == 0 || block_align != channels * kind.bytes() {
            return Err(unsupported(format!(
                "the {device} format is not supported ({channels} channels, {} bits, block {block_align})",
                wave.bits
            )));
        }
        Ok(Self {
            sample_rate: wave.sample_rate,
            channels,
            kind,
            block_align,
        })
    }

    /// The channels Bridge keeps: the first two.
    pub(crate) fn out_channels(&self) -> u16 {
        u16::try_from(self.channels.min(2)).unwrap_or(2)
    }

    /// The session's format, or unsupported when the rate is outside 8 000 to 192 000 Hz.
    pub(crate) fn audio_format(&self, device: &str) -> Result<AudioFormat, LiveError> {
        AudioFormat::new(self.sample_rate, self.out_channels()).ok_or_else(|| {
            unsupported(format!(
                "the {device} runs at {} Hz, which Bridge does not read",
                self.sample_rate
            ))
        })
    }

    /// The first `out_channels` of each frame as `f32`. Returns the frames converted, bounded by
    /// `frames`, by the bytes in `data` and by the room in `out`.
    pub(crate) fn convert(&self, data: &[u8], frames: usize, out: &mut [f32]) -> usize {
        let out_channels = usize::from(self.out_channels());
        let frames = frames.min(data.len() / self.block_align).min(out.len() / out_channels);
        let width = self.kind.bytes();
        for (frame, target) in data
            .chunks_exact(self.block_align)
            .zip(out.chunks_exact_mut(out_channels))
            .take(frames)
        {
            for (bytes, sample) in frame.chunks_exact(width).zip(target.iter_mut()) {
                *sample = self.sample(bytes);
            }
        }
        frames
    }

    /// Writes interleaved stereo `stereo` as device frames into `out`, the inverse of
    /// [`Self::convert`]. A mono device gets (L+R)/2, a device with more channels gets L and R and
    /// zeros. Samples are clamped to -1..=1 and NaN is 0. Returns the frames written, bounded by
    /// `stereo` and by the room in `out`. Nothing here allocates.
    pub(crate) fn write_stereo(&self, stereo: &[f32], out: &mut [u8]) -> usize {
        let width = self.kind.bytes();
        let frames = (stereo.len() / 2).min(out.len() / self.block_align);
        for (pair, frame) in stereo
            .as_chunks::<2>()
            .0
            .iter()
            .zip(out.chunks_exact_mut(self.block_align))
            .take(frames)
        {
            let (left, right) = (clean(pair[0]), clean(pair[1]));
            for (channel, bytes) in frame.chunks_exact_mut(width).enumerate() {
                let value = match (self.channels, channel) {
                    (1, _) => f32::midpoint(left, right),
                    (_, 0) => left,
                    (_, 1) => right,
                    _ => 0.0,
                };
                self.encode(value, bytes);
            }
        }
        frames
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "the value is in -1..=1; the scale is that of `sample`, and +1.0 saturates one step below the scale"
    )]
    fn encode(&self, value: f32, bytes: &mut [u8]) {
        match self.kind {
            SampleKind::F32 => bytes.copy_from_slice(&value.to_le_bytes()),
            SampleKind::I16 => bytes.copy_from_slice(&((f64::from(value) * 32_768.0).round() as i16).to_le_bytes()),
            SampleKind::I24 => {
                let integer = (f64::from(value) * 8_388_608.0).round().min(8_388_607.0) as i32;
                bytes.copy_from_slice(&integer.to_le_bytes()[..3]);
            }
            SampleKind::I32 => {
                bytes.copy_from_slice(&((f64::from(value) * 2_147_483_648.0).round() as i32).to_le_bytes());
            }
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "a 32-bit integer over 2^31 is in -1..1, which f32 holds to 24 bits"
    )]
    fn sample(&self, bytes: &[u8]) -> f32 {
        match self.kind {
            SampleKind::F32 => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            SampleKind::I16 => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.0,
            SampleKind::I24 => {
                let value = i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8;
                (f64::from(value) / 8_388_608.0) as f32
            }
            SampleKind::I32 => {
                (f64::from(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])) / 2_147_483_648.0) as f32
            }
        }
    }
}

/// A sample a device may play: NaN is silence, anything else is held to -1..=1.
fn clean(sample: f32) -> f32 {
    if sample.is_nan() { 0.0 } else { sample.clamp(-1.0, 1.0) }
}

/// The `source.error` for a failed WASAPI call. `device` names what failed ("microphone" or
/// "monitor output"), `what` says which call, `text` is Windows' own message for codes Bridge
/// does not know.
pub(crate) fn audio_error(device: &str, what: &str, hresult: u32, text: &str) -> LiveError {
    use hresult::{
        AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, E_ACCESSDENIED,
        E_NOTFOUND,
    };
    let (code, message) = match hresult {
        E_NOTFOUND => (
            source_error_code::DEVICE_LOST,
            format!(
                "{what}: Windows does not know this {device}; it was unplugged, or the document names a browser \
                 device id (0x80070490)"
            ),
        ),
        AUDCLNT_E_DEVICE_INVALIDATED => (
            source_error_code::DEVICE_LOST,
            format!("{what}: the {device} was unplugged or disabled (0x88890004)"),
        ),
        AUDCLNT_E_DEVICE_IN_USE => (
            source_error_code::DEVICE_BUSY,
            format!("{what}: another program uses the {device} in exclusive mode (0x8889000A)"),
        ),
        E_ACCESSDENIED => (
            source_error_code::PERMISSION_DENIED,
            if device == MICROPHONE {
                format!(
                    "{what}: Windows does not let Bridge use the microphone (Settings, Privacy, Microphone, let \
                     desktop apps access it) (0x80070005)"
                )
            } else {
                format!("{what}: Windows does not let Bridge use the {device} (0x80070005)")
            },
        ),
        AUDCLNT_E_SERVICE_NOT_RUNNING => (
            source_error_code::DEVICE_LOST,
            format!("{what}: the Windows Audio service is not running (0x88890010)"),
        ),
        other => (
            source_error_code::DEVICE_LOST,
            format!("{what}: {text} (0x{other:08X})"),
        ),
    };
    LiveError { code, message }
}

/// An endpoint that is not active (`state` is the `DEVICE_STATE_*` value).
pub(crate) fn inactive(device: &str, state: u32) -> LiveError {
    LiveError {
        code: source_error_code::DEVICE_LOST,
        message: format!("the {device} is unplugged or disabled (state {state})"),
    }
}

/// An endpoint that opened but delivers or asks for nothing.
pub(crate) fn starved(device: &str) -> LiveError {
    let message = if device == MICROPHONE {
        "the microphone delivered nothing for 2 s".to_owned()
    } else {
        format!("the {device} did not ask for audio for 2 s")
    };
    LiveError {
        code: source_error_code::DEVICE_LOST,
        message,
    }
}

/// How far a loopback packet's stamp may be from the clock before it is not believed.
pub(crate) const LOOPBACK_STAMP_SLACK_NS: u64 = 100_000_000;

/// The `MediaClock` time of the first frame of a loopback packet of `frames` frames at `rate`.
/// `stamp` is the device's stamp, `None` when it flagged a timestamp error. Loopback packets are
/// delivered when they are played, so a stamp whose end is more than 100 ms from `now_ns` is wrong
/// and the packet is taken to end now.
pub(crate) fn loopback_stamp(stamp: Option<u64>, frames: usize, rate: u32, now_ns: u64) -> u64 {
    let length = u64::try_from(frames as u128 * 1_000_000_000 / u128::from(rate.max(1))).unwrap_or(0);
    match stamp {
        Some(start) if start.saturating_add(length).abs_diff(now_ns) <= LOOPBACK_STAMP_SLACK_NS => start,
        _ => now_ns.saturating_sub(length),
    }
}

/// Watches that packets keep coming (D14).
#[derive(Debug, Clone, Copy)]
pub(crate) struct InputWatch {
    last_ns: u64,
}

impl InputWatch {
    /// Counts the silence from `opened_ns`.
    pub(crate) fn new(opened_ns: u64) -> Self {
        Self { last_ns: opened_ns }
    }

    /// A packet arrived at `now_ns`.
    pub(crate) fn packet(&mut self, now_ns: u64) {
        self.last_ns = now_ns;
    }

    /// Whether the last packet, or the open, is [`INPUT_STARVED_NS`] or more before `now_ns`.
    pub(crate) fn starved(self, now_ns: u64) -> bool {
        now_ns.saturating_sub(self.last_ns) >= INPUT_STARVED_NS
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::hresult::*;
    use super::*;

    #[test]
    fn a_loopback_stamp_near_the_clock_is_kept() {
        let now = 10_000_000_000;
        // 480 frames at 48 kHz are 10 ms: the packet starts at now - 10 ms.
        assert_eq!(
            loopback_stamp(Some(now - 10_000_000), 480, 48_000, now),
            now - 10_000_000
        );
        assert_eq!(
            loopback_stamp(Some(now - 100_000_000 - 10_000_000 + 1), 480, 48_000, now),
            now - 110_000_000 + 1
        );
        assert_eq!(loopback_stamp(Some(now - 9_000_000), 480, 48_000, now), now - 9_000_000);
    }

    #[test]
    fn a_loopback_stamp_far_from_the_clock_or_missing_ends_now() {
        let now = 10_000_000_000;
        let ends_now = now - 10_000_000;
        assert_eq!(loopback_stamp(None, 480, 48_000, now), ends_now);
        assert_eq!(loopback_stamp(Some(now - 500_000_000), 480, 48_000, now), ends_now);
        assert_eq!(loopback_stamp(Some(now + 500_000_000), 480, 48_000, now), ends_now);
        assert_eq!(loopback_stamp(Some(0), 480, 48_000, now), ends_now);
        assert_eq!(loopback_stamp(None, 480, 48_000, 5_000_000), 0);
    }

    fn wave(tag: u16, channels: u16, rate: u32, bits: u16, align: u16) -> WaveDescription {
        WaveDescription {
            tag,
            channels,
            sample_rate: rate,
            bits,
            block_align: align,
            valid_bits: None,
            sub_format: None,
        }
    }

    fn extensible(channels: u16, rate: u32, bits: u16, align: u16, valid: u16, sub: u128) -> WaveDescription {
        WaveDescription {
            valid_bits: Some(valid),
            sub_format: Some(sub),
            ..wave(WAVE_FORMAT_EXTENSIBLE, channels, rate, bits, align)
        }
    }

    fn format(kind: SampleKind, channels: usize) -> DeviceFormat {
        DeviceFormat {
            sample_rate: 48_000,
            channels,
            kind,
            block_align: channels * kind.bytes(),
        }
    }

    #[test]
    fn the_float_mix_format_is_read() {
        let read = DeviceFormat::from_wave(MICROPHONE, extensible(2, 48_000, 32, 8, 32, SUBTYPE_IEEE_FLOAT)).unwrap();
        assert_eq!(read, format(SampleKind::F32, 2));
    }

    #[test]
    fn plain_tags_are_read() {
        let float = DeviceFormat::from_wave(MICROPHONE, wave(WAVE_FORMAT_IEEE_FLOAT, 2, 48_000, 32, 8)).unwrap();
        assert_eq!(float.kind, SampleKind::F32);
        let short = DeviceFormat::from_wave(MICROPHONE, wave(WAVE_FORMAT_PCM, 2, 44_100, 16, 4)).unwrap();
        assert_eq!(
            (short.kind, short.sample_rate, short.channels),
            (SampleKind::I16, 44_100, 2)
        );
    }

    #[test]
    fn pcm_24_packed_and_24_in_32() {
        let packed = DeviceFormat::from_wave(MICROPHONE, extensible(2, 48_000, 24, 6, 24, SUBTYPE_PCM)).unwrap();
        assert_eq!(packed.kind, SampleKind::I24);
        let wide = DeviceFormat::from_wave(MICROPHONE, extensible(2, 48_000, 32, 8, 24, SUBTYPE_PCM)).unwrap();
        assert_eq!(wide.kind, SampleKind::I32);
    }

    #[test]
    fn other_formats_are_unsupported() {
        let cases = [
            wave(0x0055, 2, 48_000, 16, 4),
            extensible(2, 48_000, 32, 8, 32, 0x1234),
            wave(WAVE_FORMAT_PCM, 2, 48_000, 8, 2),
            wave(WAVE_FORMAT_IEEE_FLOAT, 2, 48_000, 32, 7),
            wave(WAVE_FORMAT_IEEE_FLOAT, 0, 48_000, 32, 0),
            wave(WAVE_FORMAT_IEEE_FLOAT, 2, 48_000, 64, 16),
        ];
        for case in cases {
            let error = DeviceFormat::from_wave(MICROPHONE, case).unwrap_err();
            assert_eq!(error.code, source_error_code::UNSUPPORTED, "{case:?}");
        }
    }

    fn convert(kind: SampleKind, channels: usize, data: &[u8], frames: usize) -> Vec<f32> {
        let format = format(kind, channels);
        let mut out = vec![9.0; frames * usize::from(format.out_channels())];
        let done = format.convert(data, frames, &mut out);
        out.truncate(done * usize::from(format.out_channels()));
        out
    }

    #[test]
    fn i16_converts_exactly() {
        let data: Vec<u8> = [0_i16, 32_767, -32_768, 16_384]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let out = convert(SampleKind::I16, 1, &data, 4);
        assert_eq!(out, [0.0, 32_767.0 / 32_768.0, -1.0, 0.5]);
    }

    #[test]
    fn i24_converts_exactly() {
        let data = [
            0xFF, 0xFF, 0x7F, // 0x7FFFFF
            0x00, 0x00, 0x80, // 0x800000
            0x00, 0x00, 0x40, // 0x400000
            0x00, 0x00, 0x00,
        ];
        let out = convert(SampleKind::I24, 1, &data, 4);
        assert_eq!(out, [8_388_607.0 / 8_388_608.0, -1.0, 0.5, 0.0]);
    }

    #[test]
    fn i32_converts_exactly() {
        let data: Vec<u8> = [i32::MIN, 0x4000_0000]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(convert(SampleKind::I32, 1, &data, 2), [-1.0, 0.5]);
    }

    #[test]
    fn f32_passes_through() {
        let data: Vec<u8> = [0.25_f32, -0.5, 1.5, f32::MIN_POSITIVE]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(
            convert(SampleKind::F32, 2, &data, 2),
            [0.25, -0.5, 1.5, f32::MIN_POSITIVE]
        );
    }

    #[test]
    fn six_channels_give_the_first_two() {
        let data: Vec<u8> = (1..=12_u8).flat_map(|sample| f32::from(sample).to_le_bytes()).collect();
        let six = format(SampleKind::F32, 6);
        assert_eq!(six.out_channels(), 2);
        assert_eq!(convert(SampleKind::F32, 6, &data, 2), [1.0, 2.0, 7.0, 8.0]);
    }

    #[test]
    fn mono_stays_mono() {
        let mono = format(SampleKind::F32, 1);
        assert_eq!(mono.out_channels(), 1);
        let data: Vec<u8> = [0.5_f32, -0.5].iter().flat_map(|sample| sample.to_le_bytes()).collect();
        assert_eq!(convert(SampleKind::F32, 1, &data, 2), [0.5, -0.5]);
    }

    #[test]
    fn convert_stops_at_the_shorter_buffer() {
        let stereo = format(SampleKind::I16, 2);
        let data = [0_u8; 12];
        let mut out = [0.0_f32; 4];
        // Data for three frames, room for two, three asked for.
        assert_eq!(stereo.convert(&data, 3, &mut out), 2);
        // Data for one whole frame and a half.
        assert_eq!(stereo.convert(&data[..6], 3, &mut [0.0; 8]), 1);
        // Fewer frames asked for than there is.
        assert_eq!(stereo.convert(&data, 1, &mut [0.0; 8]), 1);
    }

    #[test]
    fn a_192_khz_device_is_read_and_384_khz_is_unsupported() {
        let fast = DeviceFormat::from_wave(MICROPHONE, wave(WAVE_FORMAT_IEEE_FLOAT, 2, 192_000, 32, 8)).unwrap();
        assert_eq!(
            fast.audio_format(MICROPHONE).unwrap(),
            AudioFormat::new(192_000, 2).unwrap()
        );
        let faster = DeviceFormat::from_wave(MICROPHONE, wave(WAVE_FORMAT_IEEE_FLOAT, 2, 384_000, 32, 8)).unwrap();
        let error = faster.audio_format(MICROPHONE).unwrap_err();
        assert_eq!(error.code, source_error_code::UNSUPPORTED);
        assert!(error.message.contains("384000 Hz"), "{}", error.message);
    }

    #[test]
    fn hresults_map_to_source_error_codes() {
        let cases = [
            (E_NOTFOUND, source_error_code::DEVICE_LOST, "0x80070490"),
            (
                AUDCLNT_E_DEVICE_INVALIDATED,
                source_error_code::DEVICE_LOST,
                "0x88890004",
            ),
            (AUDCLNT_E_DEVICE_IN_USE, source_error_code::DEVICE_BUSY, "0x8889000A"),
            (E_ACCESSDENIED, source_error_code::PERMISSION_DENIED, "0x80070005"),
            (
                AUDCLNT_E_SERVICE_NOT_RUNNING,
                source_error_code::DEVICE_LOST,
                "0x88890010",
            ),
            (0x8000_4005, source_error_code::DEVICE_LOST, "0x80004005"),
            (0x8007_000E, source_error_code::DEVICE_LOST, "0x8007000E"),
        ];
        for (hresult, code, text) in cases {
            let error = audio_error(MICROPHONE, "opening", hresult, "Windows says no");
            assert_eq!(error.code, code, "{hresult:#X}");
            assert!(error.message.contains(text), "{}", error.message);
            assert!(error.message.starts_with("opening: "), "{}", error.message);
        }
        assert!(
            audio_error(MICROPHONE, "x", 0x8000_4005, "Windows says no")
                .message
                .contains("Windows says no")
        );
    }

    #[test]
    fn two_seconds_without_a_packet_is_a_starved_input() {
        let mut watch = InputWatch::new(1_000);
        assert!(!watch.starved(2_000_000_999));
        assert!(watch.starved(2_000_001_000));
        watch.packet(1_500_000_000);
        assert!(!watch.starved(3_400_000_000));
        assert!(watch.starved(3_500_000_000));
    }

    #[test]
    fn an_inactive_or_starved_microphone_is_device_lost() {
        assert_eq!(inactive(MICROPHONE, 4).code, source_error_code::DEVICE_LOST);
        assert!(inactive(MICROPHONE, 4).message.contains("state 4"));
        assert_eq!(starved(MICROPHONE).code, source_error_code::DEVICE_LOST);
    }

    #[test]
    fn microphone_texts_are_the_ones_the_microphone_always_had() {
        assert_eq!(
            audio_error(MICROPHONE, "opening", hresult::E_NOTFOUND, "").message,
            "opening: Windows does not know this microphone; it was unplugged, or the document names a browser \
             device id (0x80070490)"
        );
        assert_eq!(
            audio_error(MICROPHONE, "opening", hresult::E_ACCESSDENIED, "").message,
            "opening: Windows does not let Bridge use the microphone (Settings, Privacy, Microphone, let desktop \
             apps access it) (0x80070005)"
        );
        assert_eq!(
            inactive(MICROPHONE, 8).message,
            "the microphone is unplugged or disabled (state 8)"
        );
        assert_eq!(starved(MICROPHONE).message, "the microphone delivered nothing for 2 s");
    }

    #[test]
    fn monitor_texts_never_mention_the_microphone() {
        let mut texts = vec![
            inactive(MONITOR_OUTPUT, 8).message,
            starved(MONITOR_OUTPUT).message,
            DeviceFormat::from_wave(MONITOR_OUTPUT, wave(0x0055, 2, 48_000, 16, 4))
                .unwrap_err()
                .message,
            DeviceFormat::from_wave(MONITOR_OUTPUT, wave(WAVE_FORMAT_IEEE_FLOAT, 0, 48_000, 32, 0))
                .unwrap_err()
                .message,
            DeviceFormat::from_wave(MONITOR_OUTPUT, wave(WAVE_FORMAT_IEEE_FLOAT, 2, 384_000, 32, 8))
                .unwrap()
                .audio_format(MONITOR_OUTPUT)
                .unwrap_err()
                .message,
        ];
        for hresult in [
            hresult::E_NOTFOUND,
            hresult::E_ACCESSDENIED,
            hresult::AUDCLNT_E_DEVICE_INVALIDATED,
            hresult::AUDCLNT_E_DEVICE_IN_USE,
            hresult::AUDCLNT_E_SERVICE_NOT_RUNNING,
            0x8000_4005,
        ] {
            texts.push(audio_error(MONITOR_OUTPUT, "opening", hresult, "Windows says no").message);
        }
        for text in texts {
            assert!(!text.to_lowercase().contains("microphone"), "{text}");
        }
    }

    /// Stereo written and read back, in the format `kind` with `channels` channels.
    fn round_trip(kind: SampleKind, channels: usize, stereo: &[f32]) -> Vec<f32> {
        let format = format(kind, channels);
        let mut bytes = vec![0xAA_u8; stereo.len() / 2 * format.block_align];
        assert_eq!(format.write_stereo(stereo, &mut bytes), stereo.len() / 2);
        let mut back = vec![9.0; stereo.len() / 2 * usize::from(format.out_channels())];
        assert_eq!(format.convert(&bytes, stereo.len() / 2, &mut back), stereo.len() / 2);
        back
    }

    #[test]
    fn stereo_survives_a_round_trip_within_one_lsb() {
        let stereo: Vec<f32> = (0..200_u16)
            .flat_map(|index| {
                let phase = f32::from(index) * 0.173;
                [phase.sin() * 0.9, (phase * 1.3).cos() * -0.7]
            })
            .collect();
        for (kind, lsb) in [
            (SampleKind::F32, 0.0_f32),
            (SampleKind::I16, 1.0 / 32_768.0),
            (SampleKind::I24, 1.0 / 8_388_608.0),
            (SampleKind::I32, 1.0 / 2_147_483_648.0),
        ] {
            let back = round_trip(kind, 2, &stereo);
            for (sent, got) in stereo.iter().zip(&back) {
                assert!(
                    (sent - got).abs() <= lsb.max(f32::EPSILON),
                    "{kind:?}: {sent} came back {got}"
                );
            }
        }
    }

    #[test]
    fn full_scale_keeps_its_sign_in_every_format() {
        for kind in [SampleKind::F32, SampleKind::I16, SampleKind::I24, SampleKind::I32] {
            let back = round_trip(kind, 2, &[1.0, -1.0]);
            assert!(back[0] > 0.999_9, "{kind:?}: {}", back[0]);
            assert!(back[1] < -0.999_9, "{kind:?}: {}", back[1]);
        }
    }

    #[test]
    fn a_mono_device_gets_the_mean() {
        assert_eq!(round_trip(SampleKind::F32, 1, &[0.5, -0.25, 1.0, 0.0]), [0.125, 0.5]);
    }

    #[test]
    fn a_device_with_eight_channels_gets_left_and_right_and_zeros() {
        let format = format(SampleKind::F32, 8);
        let mut bytes = vec![0xAA_u8; format.block_align];
        assert_eq!(format.write_stereo(&[0.25, -0.5], &mut bytes), 1);
        let mut back = [9.0_f32; 2];
        format.convert(&bytes, 1, &mut back);
        assert_eq!(back.map(f32::to_bits), [0.25_f32, -0.5].map(f32::to_bits));
        let rest: Vec<u32> = bytes[8..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert_eq!(rest, [0; 6]);
    }

    #[test]
    fn too_loud_samples_are_clamped_and_nan_is_silence() {
        for kind in [SampleKind::F32, SampleKind::I16, SampleKind::I24, SampleKind::I32] {
            let back = round_trip(kind, 2, &[1.5, -3.0, f32::NAN, f32::INFINITY]);
            assert!(back[0] > 0.999_9 && back[0] <= 1.0, "{kind:?}: {}", back[0]);
            assert!(back[1] < -0.999_9 && back[1] >= -1.0, "{kind:?}: {}", back[1]);
            assert_eq!(back[2].to_bits(), 0, "{kind:?}");
            assert!(back[3] > 0.999_9 && back[3] <= 1.0, "{kind:?}: {}", back[3]);
        }
    }

    #[test]
    fn write_stereo_stops_at_the_shorter_buffer() {
        let stereo_format = format(SampleKind::I16, 2);
        let mut out = [0_u8; 8];
        assert_eq!(stereo_format.write_stereo(&[0.0; 8], &mut out), 2);
        assert_eq!(stereo_format.write_stereo(&[0.0; 2], &mut out), 1);
        assert_eq!(stereo_format.write_stereo(&[0.0; 3], &mut out), 1);
    }
}
