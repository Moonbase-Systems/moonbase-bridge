//! MMCSS: the multimedia class scheduler, for the audio threads (stage 9, D3).

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW};
use windows::core::w;

/// The calling thread's membership of the task class "Pro Audio". Dropping it gives the class
/// back, on the thread that took it.
#[derive(Debug)]
pub(crate) struct Mmcss(HANDLE);

impl Mmcss {
    /// Joins the calling thread to "Pro Audio". `None` when the system refuses; the thread then
    /// keeps its normal priority.
    pub(crate) fn pro_audio() -> Option<Self> {
        let mut index = 0_u32;
        // SAFETY: a task name and an index that is valid for writes.
        match unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &raw mut index) } {
            Ok(handle) => Some(Self(handle)),
            Err(error) => {
                tracing::debug!(%error, "MMCSS Pro Audio is not available; the audio thread keeps its normal priority");
                None
            }
        }
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        // SAFETY: pairs the successful `AvSetMmThreadCharacteristicsW` of `pro_audio`; `Mmcss`
        // is `!Send` through its holder, so this runs on the same thread.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}
