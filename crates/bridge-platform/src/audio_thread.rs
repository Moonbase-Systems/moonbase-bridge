//! Real-time priority for audio threads (D3).

/// The mixer thread's scheduling class, kept while it runs. Dropping it reverts the thread.
#[derive(Debug)]
pub struct AudioThreadPriority {
    _private: (),
}

/// Raises the calling thread to the MMCSS class "Pro Audio" (D3). Step F implements it with
/// `AvSetMmThreadCharacteristicsW` on Windows; until then it does nothing.
pub fn pro_audio_thread() -> AudioThreadPriority {
    AudioThreadPriority { _private: () }
}
