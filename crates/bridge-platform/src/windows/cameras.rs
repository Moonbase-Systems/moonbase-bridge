//! Cameras from Media Foundation. The id is the symbolic link (D5). Formats are not read here:
//! that opens the device, which can light its LED or fail while another program holds it, so the
//! camera backend reads them when the operator picks the camera (step E).

use bridge_contract::{Device, DeviceKind};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    MF_VERSION, MFCreateAttributes, MFEnumDeviceSources, MFSTARTUP_LITE, MFShutdown, MFStartup,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::GUID;

use super::device;

/// Media Foundation started for the length of one listing.
struct MediaFoundation;

impl MediaFoundation {
    fn start() -> windows::core::Result<Self> {
        // SAFETY: plain startup, paired with `MFShutdown` in `Drop`.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }?;
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: pairs the successful `MFStartup` of `start`.
        let _ = unsafe { MFShutdown() };
    }
}

fn string(activate: &IMFActivate, key: &GUID) -> Option<String> {
    let mut buffer = windows::core::PWSTR::null();
    let mut length = 0_u32;
    // SAFETY: both out parameters are valid for writes.
    unsafe { activate.GetAllocatedString(key, &raw mut buffer, &raw mut length) }.ok()?;
    // SAFETY: on success the system allocated `length` UTF-16 units at `buffer`.
    let text = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(buffer.0, length as usize)) };
    // SAFETY: `GetAllocatedString` documents that the caller frees the string with `CoTaskMemFree`.
    unsafe { CoTaskMemFree(Some(buffer.0.cast_const().cast())) };
    Some(text)
}

/// Every video capture device Media Foundation sees, with its symbolic link. Media Foundation
/// must be started.
pub(super) fn activates() -> windows::core::Result<Vec<(String, IMFActivate)>> {
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: `attributes` is valid for writes.
    unsafe { MFCreateAttributes(&raw mut attributes, 1) }?;
    let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: plain attribute write on an object we own.
    unsafe {
        attributes.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )
    }?;

    let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0_u32;
    // SAFETY: both out parameters are valid for writes.
    unsafe { MFEnumDeviceSources(&attributes, &raw mut array, &raw mut count) }?;
    if array.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: on success `array` points at `count` interface pointers that we now own.
    let activates: Vec<Option<IMFActivate>> = (0..count as usize)
        .map(|index| unsafe { std::ptr::read(array.add(index)) })
        .collect();
    // SAFETY: the array itself is freed with `CoTaskMemFree`; the elements moved into `activates`
    // and are released when it drops.
    unsafe { CoTaskMemFree(Some(array.cast_const().cast())) };
    Ok(activates
        .into_iter()
        .flatten()
        .filter_map(|activate| {
            Some((
                string(&activate, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?,
                activate,
            ))
        })
        .collect())
}

pub(super) fn list() -> windows::core::Result<Vec<Device>> {
    let _mf = MediaFoundation::start()?;
    let mut devices = Vec::new();
    for (link, activate) in activates()? {
        let name = string(&activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_else(|| "Camera".to_owned());
        // Windows has no default camera. The first one Media Foundation lists is the one apps pick.
        let is_default = devices.is_empty();
        devices.push(device(DeviceKind::Camera, link, name, is_default));
    }
    Ok(devices)
}
