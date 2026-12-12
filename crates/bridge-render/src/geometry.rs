//! Plane geometry shared by the layout and the GPU: an affine map, sizes, rectangles.
//!
//! The functions with a Studio counterpart are ports of
//! `moonbase-studio-web/layers/studio/app/infrastructure/pixi/composition-geometry.ts` and must
//! keep its edge cases. `tests/layout.rs` checks them against numbers Studio computes.

use bridge_project::{Crop, FitMode, Transform2D};

/// Width and height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl Size {
    /// A size from its two sides.
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }

    /// Both sides finite and positive. Studio's `isValidSize`.
    pub fn is_valid(self) -> bool {
        self.width.is_finite() && self.height.is_finite() && self.width > 0.0 && self.height > 0.0
    }
}

/// An axis-aligned rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl Rect {
    /// A rectangle at `(x, y)`.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x, y, width, height }
    }

    /// The rectangle `(0, 0, size)`.
    pub const fn from_size(size: Size) -> Self {
        Self::new(0.0, 0.0, size.width, size.height)
    }

    /// Top-left, top-right, bottom-right, bottom-left.
    pub fn corners(self) -> [(f64, f64); 4] {
        let right = self.x + self.width;
        let bottom = self.y + self.height;
        [(self.x, self.y), (right, self.y), (right, bottom), (self.x, bottom)]
    }
}

/// An affine map of the plane, in Pixi's layout: `x' = a·x + c·y + tx`, `y' = b·x + d·y + ty`.
///
/// The y axis points down, so a positive rotation turns clockwise on screen, as in Pixi.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    /// Scale and rotation, x column.
    pub a: f64,
    /// Scale and rotation, x column.
    pub b: f64,
    /// Scale and rotation, y column.
    pub c: f64,
    /// Scale and rotation, y column.
    pub d: f64,
    /// Translation x.
    pub tx: f64,
    /// Translation y.
    pub ty: f64,
}

impl Affine {
    /// The identity.
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    /// A translation.
    pub const fn translate(x: f64, y: f64) -> Self {
        Self {
            tx: x,
            ty: y,
            ..Self::IDENTITY
        }
    }

    /// A scale about the origin.
    pub const fn scale(x: f64, y: f64) -> Self {
        Self {
            a: x,
            d: y,
            ..Self::IDENTITY
        }
    }

    /// A rotation about the origin, in radians, clockwise on screen.
    pub fn rotate(radians: f64) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            ..Self::IDENTITY
        }
    }

    /// `self ∘ inner`: apply `inner` first, then `self`.
    #[must_use]
    pub fn then_after(self, inner: Self) -> Self {
        Self {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            tx: self.a * inner.tx + self.c * inner.ty + self.tx,
            ty: self.b * inner.tx + self.d * inner.ty + self.ty,
        }
    }

    /// Maps a point.
    pub fn apply(self, (x, y): (f64, f64)) -> (f64, f64) {
        (self.a * x + self.c * y + self.tx, self.b * x + self.d * y + self.ty)
    }

    /// The map that undoes this one, `None` when it squashes the plane onto a line.
    pub fn inverse(self) -> Option<Self> {
        let det = self.a * self.d - self.b * self.c;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Self {
            a,
            b,
            c,
            d,
            tx: -(a * self.tx + c * self.ty),
            ty: -(b * self.tx + d * self.ty),
        })
    }

    /// A Pixi container's local transform: `position · rotation · scale · (−pivot)`.
    pub fn container(position: (f64, f64), pivot: (f64, f64), scale: (f64, f64), rotation: f64) -> Self {
        Self::translate(position.0, position.1)
            .then_after(Self::rotate(rotation))
            .then_after(Self::scale(scale.0, scale.1))
            .then_after(Self::translate(-pivot.0, -pivot.1))
    }
}

/// Where a transform puts its box: the box `root` container followed by the `flip` container
/// that mirrors around the box center. Studio's `placementForTransform` plus `applyPlacement`.
pub fn placement(transform: &Transform2D) -> Affine {
    let pivot = (
        transform.anchor_x * transform.width,
        transform.anchor_y * transform.height,
    );
    let root = Affine::container(
        (transform.x + pivot.0, transform.y + pivot.1),
        pivot,
        (transform.scale_x, transform.scale_y),
        transform.rotation.to_radians(),
    );
    let center = (transform.width / 2.0, transform.height / 2.0);
    let flip = Affine::container(
        center,
        center,
        (
            if transform.flip_x { -1.0 } else { 1.0 },
            if transform.flip_y { -1.0 } else { 1.0 },
        ),
        0.0,
    );
    root.then_after(flip)
}

/// The part of the source a crop keeps, in source pixels. Studio's `cropFrame`.
pub fn crop_frame(crop: &Crop, source: Size) -> Rect {
    let left = crop.left.clamp(0.0, 1.0);
    let top = crop.top.clamp(0.0, 1.0);
    let width = (source.width * (1.0 - left - crop.right.max(0.0))).max(1.0);
    let height = (source.height * (1.0 - top - crop.bottom.max(0.0))).max(1.0);
    Rect {
        x: (source.width * left).min(source.width - 1.0),
        y: (source.height * top).min(source.height - 1.0),
        width: width.min(source.width),
        height: height.min(source.height),
    }
}

/// Where content of `content` size goes inside `boxed`. Studio's `fitContentRect`.
///
/// An unknown mode keeps the content at its own size, as Studio does for any mode it does not
/// match.
pub fn fit_content_rect(mode: FitMode, boxed: Size, content: Size) -> Rect {
    if mode == FitMode::Fill {
        return Rect::from_size(boxed);
    }
    let scale = match mode {
        FitMode::Contain => (boxed.width / content.width).min(boxed.height / content.height),
        FitMode::Cover => (boxed.width / content.width).max(boxed.height / content.height),
        FitMode::Fill | FitMode::None | FitMode::Unknown => 1.0,
    };
    let width = content.width * scale;
    let height = content.height * scale;
    Rect {
        x: (boxed.width - width) / 2.0,
        y: (boxed.height - height) / 2.0,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: (f64, f64), right: (f64, f64)) -> bool {
        (left.0 - right.0).abs() < 1e-9 && (left.1 - right.1).abs() < 1e-9
    }

    #[test]
    fn a_quarter_turn_is_clockwise_on_screen() {
        let turned = Affine::rotate(std::f64::consts::FRAC_PI_2).apply((1.0, 0.0));
        assert!(close(turned, (0.0, 1.0)), "{turned:?}");
    }

    /// The same numbers Pixi gives for this container pair (checked in Node with `toGlobal`).
    #[test]
    fn container_and_flip_match_pixi() {
        let root = Affine::container((260.0, 290.0), (160.0, 90.0), (2.0, 1.0), std::f64::consts::FRAC_PI_2);
        let flip = Affine::container((160.0, 90.0), (160.0, 90.0), (-1.0, 1.0), 0.0);
        let world = root.then_after(flip);
        assert!(close(world.apply((0.0, 0.0)), (350.0, 610.0)));
        assert!(close(world.apply((320.0, 0.0)), (350.0, -30.0)));
    }

    #[test]
    fn crop_keeps_at_least_one_pixel() {
        let crop = Crop {
            left: 0.7,
            right: 0.7,
            top: -1.0,
            bottom: 0.0,
        };
        let frame = crop_frame(&crop, Size::new(100.0, 50.0));
        assert_eq!(frame, Rect::new(70.0, 0.0, 1.0, 50.0));
    }

    #[test]
    fn fit_modes_center_the_content() {
        let boxed = Size::new(200.0, 100.0);
        let content = Size::new(100.0, 100.0);
        assert_eq!(
            fit_content_rect(FitMode::Contain, boxed, content),
            Rect::new(50.0, 0.0, 100.0, 100.0)
        );
        assert_eq!(
            fit_content_rect(FitMode::Cover, boxed, content),
            Rect::new(0.0, -50.0, 200.0, 200.0)
        );
        assert_eq!(
            fit_content_rect(FitMode::Fill, boxed, content),
            Rect::new(0.0, 0.0, 200.0, 100.0)
        );
        assert_eq!(
            fit_content_rect(FitMode::None, boxed, content),
            Rect::new(50.0, 0.0, 100.0, 100.0)
        );
    }
}
