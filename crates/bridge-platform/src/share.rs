//! What the renderer shares with capture, and whether it is there right now (D12).
//!
//! The renderer's shared fence and its card belong to one GPU device. When that device is lost,
//! the renderer is rebuilt on a new one, and display and window sessions must not open on the old
//! share meanwhile. [`GpuShareSlot`] holds the current share and says when it is being replaced.

use std::sync::{Arc, Mutex, PoisonError};

use crate::frame::GpuShare;
use crate::live::{CpuReason, LiveError};

#[derive(Debug, Clone)]
enum SlotState {
    /// The renderer is up. `share` is `None` when frames go through memory, for `no_share`.
    Ready {
        share: Option<Arc<GpuShare>>,
        no_share: CpuReason,
    },
    /// The renderer's device is lost and a new one is not ready yet.
    Resetting,
}

/// The renderer's share, replaced when the renderer is rebuilt. Clones see the same slot.
#[derive(Debug, Clone)]
pub struct GpuShareSlot(Arc<Mutex<SlotState>>);

impl GpuShareSlot {
    /// A slot holding `share`, or the memory path for `no_share`.
    pub fn new(share: Option<Arc<GpuShare>>, no_share: CpuReason) -> Self {
        Self(Arc::new(Mutex::new(SlotState::Ready { share, no_share })))
    }

    /// A slot whose renderer is not ready yet. Display and window sessions wait for [`set`](Self::set).
    pub fn resetting() -> Self {
        Self(Arc::new(Mutex::new(SlotState::Resetting)))
    }

    /// The renderer is ready with this share.
    pub fn set(&self, share: Option<Arc<GpuShare>>, no_share: CpuReason) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = SlotState::Ready { share, no_share };
    }

    /// The renderer lost its device. Sessions that open now fail until [`set`](Self::set).
    pub fn reset(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = SlotState::Resetting;
    }

    /// The share and the reason for the memory path, or `device_lost` while the renderer is rebuilt.
    pub fn current(&self) -> Result<(Option<Arc<GpuShare>>, CpuReason), LiveError> {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            SlotState::Ready { share, no_share } => Ok((share.clone(), *no_share)),
            SlotState::Resetting => Err(LiveError {
                code: bridge_contract::source_error_code::DEVICE_LOST,
                message: "waiting for the renderer's GPU".to_owned(),
            }),
        }
    }
}

/// Whether a Direct3D or DXGI error means the GPU device is gone: removed, reset, hung, or the
/// driver failed (`DXGI_ERROR_DEVICE_REMOVED`, `_RESET`, `_HUNG`, `_DRIVER_INTERNAL_ERROR`).
pub fn is_device_removed(hresult: i32) -> bool {
    // The HRESULTs are negative as `i32`; compare their bits.
    #[allow(clippy::cast_sign_loss, reason = "HRESULT bits")]
    let bits = hresult as u32;
    matches!(bits, 0x887A_0005 | 0x887A_0006 | 0x887A_0007 | 0x887A_0020)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::*;
    use crate::frame::NtHandle;

    fn share() -> Arc<GpuShare> {
        Arc::new(GpuShare {
            luid_low: 1,
            luid_high: 0,
            read_done: Arc::new(NtHandle(0)),
            counter: AtomicU64::new(0),
        })
    }

    #[test]
    fn a_resetting_slot_refuses_display_sessions() {
        let slot = GpuShareSlot::new(Some(share()), CpuReason::GpuPathDisabled);
        assert!(matches!(slot.current(), Ok((Some(_), _))));
        let clone = slot.clone();
        clone.reset();
        let error = slot.current().expect_err("resetting");
        assert_eq!(error.code, bridge_contract::source_error_code::DEVICE_LOST);
        slot.set(None, CpuReason::NotDx12);
        assert!(matches!(clone.current(), Ok((None, CpuReason::NotDx12))));
    }

    #[test]
    fn device_removed_hresults() {
        #[allow(clippy::cast_possible_wrap, reason = "HRESULT bits")]
        let code = |bits: u32| bits as i32;
        assert!(is_device_removed(code(0x887A_0005)));
        assert!(is_device_removed(code(0x887A_0006)));
        assert!(is_device_removed(code(0x887A_0007)));
        assert!(is_device_removed(code(0x887A_0020)));
        assert!(!is_device_removed(code(0x8007_0005)), "access denied is not a removal");
        assert!(!is_device_removed(0));
    }
}
