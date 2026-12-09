//! Live sources on the GPU: the newest frame of every screen in the Program scene.
//!
//! The renderer never waits for a source. Each tick it takes the newest frame the session
//! published and uploads it when it is new. A source with no frame draws nothing.

use std::collections::HashMap;
use std::sync::Arc;

use bridge_contract::SourceId;
use bridge_platform::{FramePixels, LiveError, LiveStatus, PixelFormat, SessionKey, SourceManager, Subscription};
use bridge_project::{CaptureTarget, ElementKind, Project, Scene, SourceKind};

use crate::geometry::Size;
use crate::textures::TextureLayout;

/// What the renderer asks the source manager for, for one source of the Program scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// A session to subscribe to.
    Session(SessionKey),
    /// The source cannot be captured by this build.
    Unsupported(&'static str),
}

/// The live sources the visible elements of `scene` show.
pub(crate) fn wanted(project: &Project, scene: &Scene) -> Vec<(SourceId, Wanted)> {
    let mut wanted: Vec<(SourceId, Wanted)> = Vec::new();
    for element in scene.elements.iter().filter(|element| element.visibility) {
        let ElementKind::Screen(screen) = &element.kind else {
            continue;
        };
        if wanted.iter().any(|(id, _)| id == &screen.source_id) {
            continue;
        }
        let Some(source) = project.source(&screen.source_id) else {
            continue;
        };
        let SourceKind::Screen(source) = &source.kind else {
            continue;
        };
        let Some(display_id) = source.display_id.clone().filter(|id| !id.is_empty()) else {
            // Not assigned in Studio yet: nothing to capture and nothing to report.
            continue;
        };
        let target = source.settings.as_ref().and_then(|settings| settings.capture_target);
        let entry = match target {
            Some(CaptureTarget::Window) => Wanted::Unsupported("window capture is not available in this build yet"),
            _ => Wanted::Session(SessionKey::Display {
                id: display_id,
                cursor: screen.settings.show_cursor,
            }),
        };
        wanted.push((screen.source_id.clone(), entry));
    }
    wanted
}

/// What a live source is doing, for `source.error` and `source.recovered`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiveReport {
    /// Its frame is on the GPU.
    Drawing,
    /// Waiting for the first frame.
    Waiting,
    /// Not delivering.
    Failed(LiveError),
    /// This build cannot capture it.
    Unsupported(&'static str),
}

struct Uploaded {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    seq: u64,
}

struct Live {
    subscription: Option<Subscription>,
    unsupported: Option<&'static str>,
    uploaded: Option<Uploaded>,
    /// Frames that failed the consistency check, logged once.
    bad_frame_logged: bool,
}

/// Subscriptions and textures of the sources in the Program scene.
#[derive(Default)]
pub(crate) struct LiveTextures {
    manager: Option<Arc<SourceManager>>,
    sources: HashMap<SourceId, Live>,
}

impl std::fmt::Debug for LiveTextures {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveTextures")
            .field("sources", &self.sources.len())
            .finish_non_exhaustive()
    }
}

impl LiveTextures {
    pub(crate) fn set_manager(&mut self, manager: Arc<SourceManager>) {
        self.manager = Some(manager);
    }

    /// Follows the sources of the Program scene: subscribes to new ones, releases the ones that
    /// left (their sessions linger a while), and uploads each source's newest frame.
    pub(crate) fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &TextureLayout,
        wanted: &[(SourceId, Wanted)],
    ) {
        self.sources
            .retain(|id, _| wanted.iter().any(|(wanted_id, _)| wanted_id == id));
        for (id, request) in wanted {
            let live = self.sources.entry(id.clone()).or_insert_with(|| Live {
                subscription: None,
                unsupported: None,
                uploaded: None,
                bad_frame_logged: false,
            });
            match request {
                Wanted::Unsupported(reason) => live.unsupported = Some(reason),
                Wanted::Session(key) => {
                    live.unsupported = None;
                    // A key that changed (another display, the cursor toggled) is another session.
                    if live.subscription.as_ref().is_some_and(|held| held.key() != key) {
                        live.subscription = None;
                        live.uploaded = None;
                    }
                    if live.subscription.is_none()
                        && let Some(manager) = &self.manager
                    {
                        live.subscription = Some(manager.acquire(key.clone()));
                    }
                }
            }
            live.upload(device, queue, layout);
        }
    }

    pub(crate) fn size(&self, source: &SourceId) -> Option<Size> {
        let uploaded = self.sources.get(source)?.uploaded.as_ref()?;
        Some(Size::new(f64::from(uploaded.width), f64::from(uploaded.height)))
    }

    pub(crate) fn bind_group(&self, source: &SourceId) -> Option<&wgpu::BindGroup> {
        Some(&self.sources.get(source)?.uploaded.as_ref()?.bind_group)
    }

    pub(crate) fn report(&self, source: &SourceId) -> Option<LiveReport> {
        let live = self.sources.get(source)?;
        if let Some(reason) = live.unsupported {
            return Some(LiveReport::Unsupported(reason));
        }
        if live.uploaded.is_some() {
            return Some(LiveReport::Drawing);
        }
        let status = live.subscription.as_ref()?.source().status.borrow().clone();
        Some(match status {
            LiveStatus::Failed(error) => LiveReport::Failed(error),
            LiveStatus::Starting | LiveStatus::Live => LiveReport::Waiting,
        })
    }
}

impl Live {
    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, layout: &TextureLayout) {
        let Some(subscription) = &self.subscription else {
            return;
        };
        let Some(frame) = subscription.source().frames.borrow().clone() else {
            // The device went away: draw nothing instead of the last picture.
            self.uploaded = None;
            return;
        };
        if self.uploaded.as_ref().is_some_and(|uploaded| uploaded.seq == frame.seq) {
            return;
        }
        if !frame.is_consistent() {
            if !self.bad_frame_logged {
                tracing::warn!(
                    width = frame.width,
                    height = frame.height,
                    "a source delivered a frame whose bytes do not match its size"
                );
                self.bad_frame_logged = true;
            }
            return;
        }
        let FramePixels::Cpu { format, data, planes } = &frame.pixels;
        if *format != PixelFormat::Bgra8 {
            // Camera formats come with the camera step.
            return;
        }
        let stride = planes[0].stride;
        let extent = wgpu::Extent3d {
            width: frame.width,
            height: frame.height,
            depth_or_array_layers: 1,
        };
        let reuse = self
            .uploaded
            .as_ref()
            .is_some_and(|uploaded| uploaded.width == frame.width && uploaded.height == frame.height);
        if !reuse {
            // A new size is a new texture (a window resized, a display mode changed).
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("live source"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = layout.bind(device, &view, "live source");
            self.uploaded = Some(Uploaded {
                texture,
                bind_group,
                width: frame.width,
                height: frame.height,
                seq: frame.seq,
            });
        }
        let Some(uploaded) = &mut self.uploaded else {
            return;
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &uploaded.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &data[planes[0].offset..],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: u32::try_from(stride).ok(),
                rows_per_image: Some(frame.height),
            },
            extent,
        );
        uploaded.seq = frame.seq;
    }
}
