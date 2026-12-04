//! Frame rate as the fraction `ffmpeg` expects.

use std::fmt;

/// A frame rate as `num/den`, for example `30000/1001` for 29.97.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// Numerator.
    pub num: u32,
    /// Denominator.
    pub den: u32,
}

/// Rates that broadcast hardware runs at `n * 1000 / 1001`.
const NTSC_BASES: [u32; 5] = [24, 30, 48, 60, 120];

impl Rate {
    /// The fraction for a frame rate from the project.
    ///
    /// 23.976, 29.97, 59.94 and friends become their exact NTSC fraction. Other rates are
    /// rounded to a thousandth. A rate that is not positive becomes 30.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "range checked")]
    pub fn from_fps(fps: f64) -> Self {
        if !(fps.is_finite() && fps > 0.0 && fps < 1000.0) {
            return Self { num: 30, den: 1 };
        }
        for base in NTSC_BASES {
            if (fps - f64::from(base) * 1000.0 / 1001.0).abs() < 0.005 {
                return Self {
                    num: base * 1000,
                    den: 1001,
                };
            }
        }
        let thousandths = (fps * 1000.0).round() as u32;
        let divisor = gcd(thousandths, 1000);
        Self {
            num: thousandths / divisor,
            den: 1000 / divisor,
        }
    }

    /// The rate as a number.
    pub fn as_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den)
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(formatter, "{}", self.num)
        } else {
            write!(formatter, "{}/{}", self.num, self.den)
        }
    }
}

const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    if a == 0 { 1 } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_rates() {
        let cases = [
            (23.976, "24000/1001"),
            (24.0, "24"),
            (25.0, "25"),
            (29.97, "30000/1001"),
            (30.0, "30"),
            (50.0, "50"),
            (59.94, "60000/1001"),
            (60.0, "60"),
            (12.5, "25/2"),
            (0.0, "30"),
            (f64::NAN, "30"),
        ];
        for (fps, expected) in cases {
            assert_eq!(Rate::from_fps(fps).to_string(), expected, "{fps}");
        }
    }

    #[test]
    fn as_f64_is_close_to_the_input() {
        assert!((Rate::from_fps(29.97).as_f64() - 29.97).abs() < 0.001);
    }
}
