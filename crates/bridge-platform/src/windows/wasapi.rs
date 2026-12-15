//! What the WASAPI capture and render sessions share: the event handle, the mix format as the
//! system allocates it, the HRESULT mapping, and the flag cast.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE};
use windows::Win32::System::Com::CoTaskMemFree;

use crate::audio_device::{WAVE_FORMAT_EXTENSIBLE, WaveDescription, audio_error};
use crate::live::LiveError;

/// An event handle, closed on drop.
pub(super) struct OwnedEvent(pub(super) HANDLE);

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateEventW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The format `GetMixFormat` allocated, freed on drop.
pub(super) struct MixFormat(pub(super) *mut WAVEFORMATEX);

impl Drop for MixFormat {
    fn drop(&mut self) {
        // SAFETY: `GetMixFormat` allocates with `CoTaskMemAlloc`.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

pub(super) fn wasapi_error(device: &str, what: &str, error: &windows::core::Error) -> LiveError {
    #[allow(clippy::cast_sign_loss, reason = "an HRESULT is a bit pattern")]
    let hresult = error.code().0 as u32;
    audio_error(device, what, hresult, &error.message())
}

/// A `map_err` function for "the `device` `what`", for example "the microphone could not be opened".
pub(super) fn fail<'a>(device: &'a str, what: &'a str) -> impl Fn(windows::core::Error) -> LiveError + 'a {
    move |error| wasapi_error(device, &format!("the {device} {what}"), &error)
}

/// The fields of the mix format that decide how to read it.
pub(super) fn describe(mix: &MixFormat) -> WaveDescription {
    // SAFETY: `GetMixFormat` returned a `WAVEFORMATEX`, which is packed, so it is read unaligned.
    let base = unsafe { mix.0.read_unaligned() };
    let mut description = WaveDescription {
        tag: base.wFormatTag,
        channels: base.nChannels,
        sample_rate: base.nSamplesPerSec,
        bits: base.wBitsPerSample,
        block_align: base.nBlockAlign,
        valid_bits: None,
        sub_format: None,
    };
    if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE && usize::from(base.cbSize) >= 22 {
        // SAFETY: an extensible format with `cbSize` 22 or more is a `WAVEFORMATEXTENSIBLE`.
        let extended = unsafe { mix.0.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
        // SAFETY: `wValidBitsPerSample` is the member of the union the extensible format uses.
        description.valid_bits = Some(unsafe { extended.Samples.wValidBitsPerSample });
        let sub_format = extended.SubFormat;
        description.sub_format = Some(sub_format.to_u128());
    }
    description
}

/// A `AUDCLNT_BUFFERFLAGS_*` value as the `u32` `GetBuffer` fills in.
#[allow(clippy::cast_sign_loss, reason = "a flag is a positive bit")]
pub(super) const fn flag(value: i32) -> u32 {
    value as u32
}
