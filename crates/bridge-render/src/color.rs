//! CSS colors from the document as premultiplied RGBA.
//!
//! Studio stores colors as CSS strings and Pixi blends gamma-encoded sRGB values (ADR-011), so
//! the channels stay in sRGB: no conversion to linear light.

/// A premultiplied RGBA color, channels 0 to 1, sRGB-encoded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    /// Red times alpha.
    pub r: f32,
    /// Green times alpha.
    pub g: f32,
    /// Blue times alpha.
    pub b: f32,
    /// Alpha.
    pub a: f32,
}

impl Rgba {
    /// Fully transparent.
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    /// Opaque black, what Program shows under a scene without a background.
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    /// Premultiplies a straight color.
    pub fn straight(r: f32, g: f32, b: f32, a: f32) -> Self {
        let a = a.clamp(0.0, 1.0);
        Self {
            r: r.clamp(0.0, 1.0) * a,
            g: g.clamp(0.0, 1.0) * a,
            b: b.clamp(0.0, 1.0) * a,
            a,
        }
    }

    /// The same color with its alpha multiplied by `opacity`.
    #[must_use]
    pub fn with_opacity(self, opacity: f32) -> Self {
        let opacity = opacity.clamp(0.0, 1.0);
        Self {
            r: self.r * opacity,
            g: self.g * opacity,
            b: self.b * opacity,
            a: self.a * opacity,
        }
    }

    /// As an array for a GPU buffer.
    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// Parses a CSS color: hex, a named color, `rgb()`, `hsl()`, and the other forms CSS knows.
///
/// `None` for anything that is not a color. The caller draws nothing and logs it once.
pub fn parse(css: &str) -> Option<Rgba> {
    let color = csscolorparser::parse(css.trim()).ok()?;
    let [r, g, b, a] = color.to_array();
    Some(Rgba::straight(r, g, b, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(css: &str) -> [f32; 4] {
        parse(css).unwrap_or_else(|| panic!("{css} did not parse")).to_array()
    }

    fn assert_rgba(got: [f32; 4], want: [f32; 4]) {
        let off = got
            .iter()
            .zip(want)
            .map(|(got, want)| (got - want).abs())
            .fold(0.0, f32::max);
        assert!(off < 1e-6, "{got:?} is not {want:?}");
    }

    #[test]
    fn hex_forms() {
        assert_rgba(rgba("#ffffff"), [1.0, 1.0, 1.0, 1.0]);
        assert_rgba(rgba("#000"), [0.0, 0.0, 0.0, 1.0]);
        let half_red = 128.0 / 255.0;
        assert_rgba(rgba("#ff000080"), [half_red, 0.0, 0.0, half_red]);
        let short = 136.0 / 255.0;
        assert_rgba(rgba("#f008"), [short, 0.0, 0.0, short]);
    }

    #[test]
    fn alpha_is_premultiplied() {
        assert_rgba(rgba("rgba(255, 0, 0, 0.5)"), [0.5, 0.0, 0.0, 0.5]);
    }

    #[test]
    fn names_and_functions() {
        assert_rgba(rgba("white"), [1.0, 1.0, 1.0, 1.0]);
        assert_rgba(rgba("transparent"), [0.0, 0.0, 0.0, 0.0]);
        assert_rgba(rgba("hsl(120, 100%, 50%)"), [0.0, 1.0, 0.0, 1.0]);
    }

    #[test]
    fn garbage_is_none() {
        assert_eq!(parse("not a color"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn opacity_scales_every_channel() {
        assert_rgba(
            Rgba::straight(1.0, 1.0, 1.0, 1.0).with_opacity(0.5).to_array(),
            [0.5, 0.5, 0.5, 0.5],
        );
    }
}
