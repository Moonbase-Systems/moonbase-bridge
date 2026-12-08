//! Program Output of MoonBase Bridge (ADR-011).
//!
//! The pure part turns the Program scene into a [`DrawList`]: drawing order, placement, crop,
//! fit, opacity, and blend mode, as the Studio preview computes them. It has no GPU and is
//! checked against layout fixtures Studio generates (`tests/layout.rs`).

pub mod color;
pub mod geometry;
pub mod layout;
pub mod order;

pub use color::Rgba;
pub use geometry::{Affine, Rect, Size};
pub use layout::{Background, Content, DrawItem, DrawList, MediaSizes, MetadataSizes, layout};
