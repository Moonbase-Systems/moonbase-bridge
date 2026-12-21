//! How often a screen, window or page capture may deliver a frame.
//!
//! Windows.Graphics.Capture waits for a whole number of monitor refreshes before it hands out the
//! next frame, and the default minimum interval reads back as 16 ms. On a 200 Hz monitor that is
//! 4 refreshes of 5 ms, 20 ms, so 50 frames per second at most. A shorter interval asks for fewer
//! refreshes. This is the one place that sets it.

use std::time::Duration;

/// The shortest time between two frames that capture asks Windows for.
///
/// 9 ms gives at least 60 frames per second at every common refresh rate (see [`fps_at`]) and stays
/// away from the whole-refresh boundaries, where the capture was seen to jitter: 12 ms gives
/// 50 fps at 100 Hz and sits on a boundary at 165 Hz.
pub(crate) const MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(9);

/// [`MIN_UPDATE_INTERVAL`] in the 100 ns units of a `TimeSpan`.
#[cfg_attr(not(windows), allow(dead_code, reason = "used by the Windows capture"))]
pub(crate) fn min_update_interval_100ns() -> i64 {
    i64::try_from(MIN_UPDATE_INTERVAL.as_nanos() / 100).unwrap_or(i64::MAX)
}

/// The frames per second a capture delivers on a monitor of `refresh_hz` when it asks for at least
/// `interval` between frames: the frame time is the smallest whole number of refreshes that is not
/// shorter than the interval.
#[cfg_attr(not(test), allow(dead_code, reason = "the model the constant is chosen with"))]
pub(crate) fn fps_at(interval: Duration, refresh_hz: u32) -> f64 {
    let hz = u128::from(refresh_hz.max(1));
    let refreshes = (interval.as_nanos() * hz).div_ceil(1_000_000_000).max(1);
    #[allow(clippy::cast_precision_loss, reason = "small numbers")]
    {
        hz as f64 / refreshes as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [u32; 10] = [60, 75, 100, 120, 144, 165, 180, 200, 240, 360];

    #[test]
    fn the_minimum_interval_gives_at_least_60_fps_on_common_monitors() {
        for hz in RATES {
            let fps = fps_at(MIN_UPDATE_INTERVAL, hz);
            assert!(fps >= 60.0 - 1e-9, "{hz} Hz gives {fps} fps");
        }
        assert_eq!(min_update_interval_100ns(), 90_000);
    }

    #[test]
    fn the_default_interval_does_not() {
        let default = Duration::from_millis(16);
        for hz in [100, 144, 200] {
            assert!(fps_at(default, hz) < 60.0, "{hz} Hz");
        }
        assert!((fps_at(default, 200) - 50.0).abs() < 1e-9);
    }
}
