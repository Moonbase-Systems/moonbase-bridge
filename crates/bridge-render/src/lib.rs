//! Program Output of Moonbase Bridge (ADR-011).
//!
//! The pure part turns the Program scene into a [`DrawList`]: drawing order, placement, crop,
//! fit, opacity, and blend mode, as the Studio preview computes them. It has no GPU and is
//! checked against layout fixtures Studio generates (`tests/layout.rs`).
//!
//! [`Compositor`] draws a [`DrawList`] with `wgpu` into an off-screen target and reads the
//! frame back. [`ProgramRenderer`] runs it on the Program clock and feeds the [`FrameBus`].

mod backdrop;
pub mod bench;
pub mod color;
pub mod effects;
pub mod geometry;
pub mod gpu;
mod layers;
pub mod layout;
mod live;
mod lut;
pub mod order;
pub mod program;
mod recovery;
mod scene_preview;
mod shared_texture;
mod text;
mod text_ink;
pub mod textures;
pub mod transition;
mod yuv;

pub use color::Rgba;
pub use effects::DRAWN_EFFECTS;
pub use geometry::{Affine, Rect, Size};
pub use gpu::{Compositor, DeviceHealth, DeviceLossTrigger, Frame, Gpu, RenderError, SoftwareAdapter, frame_size};
pub use layout::{Background, Content, DrawItem, DrawList, MediaSizes, MetadataSizes, layout};
pub use live::{BrowserEngine, BrowserEngineSlot, camera_request};
pub use program::{
    FrameBus, FrameSubscription, PreviewSubscription, ProgramHooks, ProgramRenderer, ProgramStats, RECOVERY_DELAYS,
    Rebuild, SourceEvent,
};
pub use recovery::RendererSetup;
pub use textures::{AssetDir, TextureStatus};
pub use transition::{MAX_TRANSITION_MS, Mix, fade_progress};
