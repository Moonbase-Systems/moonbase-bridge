//! The volume of an output and of this process's session on it, read only. A loopback sits after
//! both, so the hardware checks need them to know what level a tone should show. Nothing here
//! sets a volume or a mute.

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{HSTRING, Interface};

use super::Com;
use super::wasapi::{fail, wasapi_error};
use crate::live::LiveError;
use crate::tone_check::{OutputVolume, SessionVolume};

/// Reads the volume and mute of the output `endpoint`, and of the session of process `pid` on it.
pub(crate) fn read(endpoint: &str, pid: u32) -> Result<OutputVolume, LiveError> {
    let _com = Com::init();
    let name = crate::audio_device::OUTPUT;
    // SAFETY: plain object creation; COM is initialized above.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|error| wasapi_error(name, "the audio devices could not be listed", &error))?;
    // SAFETY: plain query with a NUL-terminated id.
    let device = unsafe { enumerator.GetDevice(&HSTRING::from(endpoint)) }.map_err(fail(name, "could not be found"))?;
    // SAFETY: activation of the volume interface of an endpoint.
    let volume: IAudioEndpointVolume =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(fail(name, "volume could not be read"))?;
    // SAFETY: plain reads on a live interface.
    let endpoint_db = unsafe { volume.GetMasterVolumeLevel() }.map_err(fail(name, "volume could not be read"))?;
    // SAFETY: as above.
    let endpoint_muted = unsafe { volume.GetMute() }
        .map_err(fail(name, "mute could not be read"))?
        .as_bool();
    Ok(OutputVolume {
        endpoint_db,
        endpoint_muted,
        session: session_volume(&device, pid),
    })
}

/// The session of `pid`, if it has one on this endpoint. Any failure is "no session": the
/// application may simply not have played yet.
fn session_volume(device: &windows::Win32::Media::Audio::IMMDevice, pid: u32) -> Option<SessionVolume> {
    // SAFETY: activation of the session manager of an endpoint.
    let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
    // SAFETY: plain queries on a live manager and its enumerator.
    let sessions = unsafe { manager.GetSessionEnumerator() }.ok()?;
    // SAFETY: as above.
    let count = unsafe { sessions.GetCount() }.ok()?;
    let mut found: Option<SessionVolume> = None;
    for index in 0..count {
        // SAFETY: `index` is below the count the enumerator reported.
        let Ok(control) = (unsafe { sessions.GetSession(index) }) else {
            continue;
        };
        let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
            continue;
        };
        // SAFETY: plain query on a live session.
        if unsafe { control2.GetProcessId() }.ok() != Some(pid) {
            continue;
        }
        let Ok(simple) = control.cast::<ISimpleAudioVolume>() else {
            continue;
        };
        // SAFETY: plain reads on a live interface.
        let (Ok(scalar), Ok(muted)) = (unsafe { simple.GetMasterVolume() }, unsafe { simple.GetMute() }) else {
            continue;
        };
        let session = SessionVolume {
            scalar,
            muted: muted.as_bool(),
        };
        // Several sessions of one process: the quietest decides what the loopback can show.
        found = Some(match found {
            Some(other) if other.muted || other.scalar <= session.scalar && !session.muted => other,
            _ => session,
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use bridge_contract::source_error_code;

    use super::*;

    /// Reads, plays nothing. The values are the operator's setting, so only their range is checked.
    #[test]
    fn the_volume_of_the_default_output_is_read_without_a_sound() {
        let _com = Com::init();
        let Some(default) = super::super::audio::list()
            .unwrap_or_default()
            .into_iter()
            .find(|device| device.kind == bridge_contract::DeviceKind::AudioOutput && device.is_default)
        else {
            return;
        };
        let volume = read(default.id.as_ref(), std::process::id()).unwrap();
        assert!(
            volume.endpoint_db <= 0.0 && volume.endpoint_db.is_finite(),
            "{volume:?}"
        );
        // The tests next to this one open the output, which can give this process a session.
        if let Some(session) = volume.session {
            assert!((0.0..=1.0).contains(&session.scalar), "{session:?}");
        }
        // No process has this id (they are multiples of 4), so it has no session.
        let nobody = read(default.id.as_ref(), u32::MAX).unwrap();
        assert_eq!(nobody.session, None);
    }

    #[test]
    fn an_unknown_endpoint_is_device_lost() {
        let Err(error) = read("{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}", 1) else {
            panic!("read");
        };
        assert_eq!(error.code, source_error_code::DEVICE_LOST, "{}", error.message);
    }
}
