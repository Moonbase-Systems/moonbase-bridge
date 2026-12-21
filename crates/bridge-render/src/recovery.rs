//! Opening the renderer, and opening it again after its GPU device was lost (D12).
//!
//! [`RendererSetup`] remembers what a compositor needs besides the device: the adapter choice, the
//! asset directory, the source manager, and the share for capture. Bridge opens the first
//! compositor with it, and the Program loop calls it again ([`Rebuild`]) when the device is lost.

use std::sync::Arc;

use bridge_platform::{CpuReason, GpuShareSlot, LiveError, SessionKey, SourceManager, TickHint};

use crate::geometry::Size;
use crate::gpu::{Compositor, Gpu, RenderError, SoftwareAdapter};
use crate::live::BrowserEngine;
use crate::program::Rebuild;
use crate::textures::AssetDir;

/// Tries on hardware only after a loss. During a driver reset Windows can list only the
/// "Microsoft Basic Render Driver" for a few seconds; after these tries a software adapter will do.
const HARDWARE_TRIES: u32 = 4;

/// What every compositor of this Bridge gets.
#[derive(Debug, Clone)]
pub struct RendererSetup {
    /// `--gpu`: the adapter to open, by index or part of its name.
    pub gpu: Option<String>,
    /// Pictures and fonts.
    pub assets: Option<AssetDir>,
    /// Capture sessions the compositor draws.
    pub sources: Option<Arc<SourceManager>>,
    /// Where capture finds the renderer's share.
    pub share: Option<GpuShareSlot>,
    /// `--capture-path auto`: frames may stay on the GPU. `false` sends them through memory.
    pub share_allowed: bool,
    /// Where video decoders read the time of the newest tick.
    pub tick_hint: Option<Arc<TickHint>>,
    /// Whether a browser engine exists, and the port of Bridge itself. Off until the engine is
    /// wired in. Every compositor this setup opens, also after a GPU loss, gets it.
    pub browser_engine: Option<BrowserEngine>,
    /// Whether the first device was a software adapter. Such a Bridge may rebuild on one at once.
    started_on_software: Option<bool>,
}

impl RendererSetup {
    /// A setup for `--gpu` `gpu`, with frames on the GPU when `share_allowed`.
    pub fn new(gpu: Option<String>, share_allowed: bool) -> Self {
        Self {
            gpu,
            assets: None,
            sources: None,
            share: None,
            share_allowed,
            tick_hint: None,
            browser_engine: None,
            started_on_software: None,
        }
    }

    /// Opens a GPU and a compositor for frames of `logical` size, and hands it the assets, the
    /// sources, and capture the share. An adapter `--gpu` names that is gone falls back to the
    /// default one.
    pub fn open(&mut self, logical: Size, software: SoftwareAdapter) -> Result<Compositor, RenderError> {
        let gpu = match Gpu::open_with(self.gpu.as_deref(), software) {
            Err(RenderError::NoAdapter(error)) if self.gpu.is_some() => {
                tracing::warn!(%error, "the chosen GPU is not there; using the default one");
                Gpu::open_with(None, software)?
            }
            other => other?,
        };
        self.started_on_software.get_or_insert(gpu.info().software);
        let mut compositor = Compositor::new(gpu, logical);
        if let Some(assets) = &self.assets {
            compositor.set_assets(assets.clone());
        }
        if let Some(hint) = &self.tick_hint {
            compositor.set_tick_hint(Arc::clone(hint));
        }
        let share = compositor.gpu_share();
        if let Some(slot) = &self.share {
            match share {
                Some(share) if self.share_allowed => slot.set(Some(share), CpuReason::GpuPathDisabled),
                Some(_) => slot.set(None, CpuReason::GpuPathDisabled),
                None => slot.set(None, CpuReason::NotDx12),
            }
        }
        compositor.set_browser_engine(self.browser_engine);
        if let Some(sources) = &self.sources {
            compositor.set_sources(Arc::clone(sources));
        }
        Ok(compositor)
    }

    /// Display and window sessions draw through the share of one device: they reopen on the next.
    fn restart_sessions(&self) {
        if let Some(sources) = &self.sources {
            sources.restart(
                SessionKey::shares_with_renderer,
                &LiveError {
                    code: bridge_contract::source_error_code::DEVICE_LOST,
                    message: "the renderer's GPU was reset".to_owned(),
                },
            );
        }
    }
}

impl Rebuild for RendererSetup {
    fn lost(&mut self) {
        if let Some(slot) = &self.share {
            slot.reset();
        }
        self.restart_sessions();
    }

    fn rebuild(&mut self, logical: Size, attempt: u32) -> Result<Compositor, RenderError> {
        let software = if attempt > HARDWARE_TRIES || self.started_on_software == Some(true) {
            SoftwareAdapter::Allow
        } else {
            SoftwareAdapter::Refuse
        };
        let compositor = self.open(logical, software)?;
        // Sessions that tried to open while the share was being replaced open now, on the new one.
        self.restart_sessions();
        Ok(compositor)
    }
}
