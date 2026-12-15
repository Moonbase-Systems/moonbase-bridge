//! Audio endpoints from `MMDevice`. The id is the endpoint id, stable across restarts. Only the
//! list is read here: capture is in `audio_capture.rs`.

use bridge_contract::{Device, DeviceKind};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::PWSTR;

use super::device;

pub(super) fn text(pointer: PWSTR) -> String {
    // SAFETY: the system returned a NUL-terminated string.
    let text = unsafe { pointer.to_string() }.unwrap_or_default();
    // SAFETY: strings from `GetId` and `PropVariantToStringAlloc` are freed with `CoTaskMemFree`.
    unsafe { CoTaskMemFree(Some(pointer.0.cast_const().cast())) };
    text
}

pub(super) fn id(endpoint: &IMMDevice) -> windows::core::Result<String> {
    // SAFETY: plain query on a live endpoint.
    unsafe { endpoint.GetId() }.map(text)
}

fn friendly_name(endpoint: &IMMDevice) -> windows::core::Result<String> {
    // SAFETY: plain queries on a live endpoint and its property store.
    let value = unsafe {
        let store = endpoint.OpenPropertyStore(STGM_READ)?;
        store.GetValue(&PKEY_Device_FriendlyName)?
    };
    // SAFETY: `value` is a property variant the store just returned.
    unsafe { PropVariantToStringAlloc(&raw const value) }.map(text)
}

fn flow(
    enumerator: &IMMDeviceEnumerator,
    data_flow: EDataFlow,
    kind: DeviceKind,
) -> windows::core::Result<Vec<Device>> {
    // SAFETY: plain queries on a live enumerator.
    let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(data_flow, eConsole) }
        .ok()
        .and_then(|endpoint| id(&endpoint).ok());
    // SAFETY: as above.
    let collection = unsafe { enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE) }?;
    // SAFETY: as above.
    let count = unsafe { collection.GetCount() }?;
    let mut devices = Vec::new();
    for index in 0..count {
        // SAFETY: `index` is below the count the collection reported.
        let Ok(endpoint) = (unsafe { collection.Item(index) }) else {
            continue;
        };
        let Ok(endpoint_id) = id(&endpoint) else {
            continue;
        };
        let name = friendly_name(&endpoint).unwrap_or_else(|_| "Audio device".to_owned());
        let is_default = default_id.as_deref() == Some(endpoint_id.as_str());
        devices.push(device(kind, endpoint_id, name, is_default));
    }
    Ok(devices)
}

pub(super) fn list() -> windows::core::Result<Vec<Device>> {
    // SAFETY: plain object creation; COM is initialized by the caller.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
    let mut devices = flow(&enumerator, eCapture, DeviceKind::AudioInput)?;
    devices.extend(flow(&enumerator, eRender, DeviceKind::AudioOutput)?);
    Ok(devices)
}
