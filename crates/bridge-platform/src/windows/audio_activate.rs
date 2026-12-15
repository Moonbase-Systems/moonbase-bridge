//! Process loopback: an audio client for what one process tree plays, or for everything else
//! (stage 9, I). Windows 10 build 20348 and later activates it through
//! `ActivateAudioInterfaceAsync` on the virtual device `VAD\Process_Loopback`.
//!
//! The client has no endpoint, so `GetMixFormat`, `GetDevicePeriod`, `GetStreamLatency` and
//! `GetBufferSize` do not answer on it. The caller chooses the format.

use std::mem::{ManuallyDrop, size_of};
use std::sync::mpsc;
use std::time::Duration;

use bridge_contract::source_error_code;
use windows::Win32::Media::Audio::{
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, IActivateAudioInterfaceCompletionHandler,
    IAudioClient, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::BLOB;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, IUnknown, Interface};

use super::wasapi::wasapi_error;
use crate::audio_device::SYSTEM_AUDIO;
use crate::live::LiveError;

/// How long Windows may take to answer an activation.
const ACTIVATION_WAIT: Duration = Duration::from_secs(2);

/// The completion handler, apart so the lints its generated code trips stay local.
mod handler {
    #![allow(
        clippy::ref_as_ptr,
        clippy::inline_always,
        reason = "code the `implement` macro generates"
    )]

    use std::sync::mpsc;

    use windows::Win32::Media::Audio::{
        IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
        IActivateAudioInterfaceCompletionHandler_Impl,
    };
    use windows::core::{Ref, implement};

    /// Tells the activating thread that Windows has an answer. The answer itself is read from the
    /// operation, so nothing but a wake-up crosses.
    #[allow(
        clippy::ref_as_ptr,
        clippy::inline_always,
        reason = "code the `implement` macro generates"
    )]
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    pub(super) struct Completed(pub(super) mpsc::Sender<()>);

    impl IActivateAudioInterfaceCompletionHandler_Impl for Completed_Impl {
        fn ActivateCompleted(
            &self,
            _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
        ) -> windows::core::Result<()> {
            // The waiter is gone when it timed out; there is nobody to wake then.
            let _ = self.0.send(());
            Ok(())
        }
    }
}

use handler::Completed;

fn unsupported(message: String) -> LiveError {
    LiveError {
        code: source_error_code::UNSUPPORTED,
        message,
    }
}

/// An audio client for the process tree of `pid` (`exclude: false`: only that tree) or for
/// everything but it (`exclude: true`). Waits up to 2 s for Windows.
pub(super) fn activate_process_loopback(pid: u32, exclude: bool) -> Result<IAudioClient, LiveError> {
    let mut params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: if exclude {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    });
    // The variant only points at `params`, which lives until the answer is read.
    // Its destructor would call `PropVariantClear` and free that pointer, so it never runs.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: u32::try_from(size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>()).unwrap_or(0),
                        pBlobData: (&raw mut *params).cast(),
                    },
                },
            }),
        },
    });
    let (done, answered) = mpsc::channel();
    let callback: IActivateAudioInterfaceCompletionHandler = Completed(done).into();
    // SAFETY: `variant` and `params` outlive the call, and `params` the request; the handler is agile.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&raw const *variant),
            &callback,
        )
    }
    .map_err(|error| process_error("could not be opened", &error))?;
    if answered.recv_timeout(ACTIVATION_WAIT).is_err() {
        // Windows may still read the parameters of the request it has not answered.
        Box::leak(params);
        return Err(unsupported(format!(
            "{SYSTEM_AUDIO}: Windows did not answer the process loopback request within 2 s"
        )));
    }
    let mut result = HRESULT(0);
    let mut client: Option<IUnknown> = None;
    // SAFETY: both outputs are valid for writes, and the operation has completed.
    unsafe { operation.GetActivateResult(&raw mut result, &raw mut client) }
        .map_err(|error| process_error("could not be opened", &error))?;
    result
        .ok()
        .map_err(|error| process_error("could not be opened", &error))?;
    client
        .ok_or_else(|| unsupported(format!("{SYSTEM_AUDIO}: Windows returned no audio client")))?
        .cast::<IAudioClient>()
        .map_err(|error| process_error("could not be opened", &error))
}

/// An activation error. `E_INVALIDARG` and `E_NOINTERFACE` mean this Windows has no process
/// loopback, which is not a lost device.
fn process_error(what: &str, error: &windows::core::Error) -> LiveError {
    let found = wasapi_error(SYSTEM_AUDIO, &format!("the {SYSTEM_AUDIO} {what}"), error);
    if found.code == source_error_code::DEVICE_LOST
        && matches!(error.code().0.cast_unsigned(), 0x8007_0057 | 0x8000_4002)
    {
        return unsupported(found.message);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A variant that points at a stack value must never reach `PropVariantClear`: the wrapper
    /// keeps its destructor from running, so building and dropping one is harmless.
    #[test]
    fn dropping_the_wrapped_variant_does_not_free_the_stack() {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS::default();
        let variant = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: 8,
                            pBlobData: (&raw mut params).cast(),
                        },
                    },
                }),
            },
        });
        // Leaving scope is the test: a `PropVariantClear` on the stack pointer would crash here.
        let _ = &variant;
        assert_eq!(
            params.ActivationType,
            AUDIOCLIENT_ACTIVATION_PARAMS::default().ActivationType
        );
    }
}
