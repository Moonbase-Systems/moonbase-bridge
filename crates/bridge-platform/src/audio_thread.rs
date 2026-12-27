//! Real-time priority for audio threads (D3).

use std::marker::PhantomData;

/// An audio thread's scheduling class, kept while it runs. Dropping it reverts the thread. It is
/// `!Send`: MMCSS must be given back on the thread that took it (F7).
#[derive(Debug)]
pub struct AudioThreadPriority {
    #[cfg(windows)]
    raised: Option<crate::windows::Mmcss>,
    #[cfg(target_os = "linux")]
    raised: Option<crate::linux::RealtimeThread>,
    _thread: PhantomData<*const ()>,
}

impl AudioThreadPriority {
    /// Whether the thread really got the class. Always `false` off Windows and Linux.
    pub fn is_raised(&self) -> bool {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.raised.is_some()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            false
        }
    }
}

/// Raises the calling thread to the MMCSS class "Pro Audio" (D3) on Windows, and on Linux to the
/// real-time class of PipeWire's threads. Elsewhere, and when the system refuses, the thread keeps
/// its priority.
pub fn pro_audio_thread() -> AudioThreadPriority {
    AudioThreadPriority {
        #[cfg(windows)]
        raised: crate::windows::Mmcss::pro_audio(),
        #[cfg(target_os = "linux")]
        raised: crate::linux::RealtimeThread::acquire(),
        _thread: PhantomData,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pro_audio_can_be_raised_and_given_back() {
        let priority = pro_audio_thread();
        // Printed, not asserted: a CI machine may lack MMCSS or `rtkit`.
        println!("real-time class raised: {}", priority.is_raised());
    }
}
