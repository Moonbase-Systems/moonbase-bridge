//! Decibels to linear gain.

/// Linear gain of a level in dB, as Studio's `dbToGain` (`models/audio.domain.ts`).
pub fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_db_is_unity() {
        assert!((db_to_gain(0.0) - 1.0).abs() < 1e-12);
    }
}
