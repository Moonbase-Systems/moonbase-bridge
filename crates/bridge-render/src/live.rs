//! Live sources on the GPU: the newest frame of every screen, camera, video, and video animation in
//! the Program scene.
//!
//! The renderer never waits for a source. Each tick it takes the newest frame the session
//! published and uploads it when it is new. A source with no frame draws nothing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bridge_contract::{SourceId, source_error_code};
use bridge_platform::{
    BrowserKey, CameraRequest, FramePixels, GpuShare, LiveError, LiveSource, LiveStatus, PAGE_FAILED, PixelFormat,
    Plane, SessionKey, SlotGuard, SourceManager, Subscription, element_video_key, pages_fit,
};
use bridge_project::{BrowserSource, CameraSource, CaptureTarget, ElementKind, Project, Scene, SourceKind};

use crate::geometry::Size;
use crate::shared_texture::SharedTextures;
use crate::textures::TextureLayout;
use crate::yuv::{Nv12Converter, Nv12Planes};

/// What the renderer asks the source manager for, for one source of the Program scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// A session to subscribe to.
    Session(SessionKey),
    /// The source cannot have a session; it says why.
    Unavailable(LiveError),
}

/// A browser engine this Bridge can open pages with. A Bridge without one reports a browser source as
/// unsupported once and opens nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserEngine {
    /// The port Bridge itself listens on. A page may not point at it.
    pub bridge_port: u16,
}

/// Where the renderer reads whether there is an engine. It may arrive while Bridge runs (Linux
/// downloads it), and is never taken away.
pub type BrowserEngineSlot = std::sync::Arc<std::sync::OnceLock<BrowserEngine>>;

/// The size and rate a camera source asks for: its own settings, else the output size and the
/// capture rate of the project (D7).
pub fn camera_request(project: &Project, camera: &CameraSource) -> CameraRequest {
    let settings = camera.settings.as_ref();
    let whole = |value: Option<f64>, fallback: f64| -> u32 {
        let value = value
            .filter(|value| value.is_finite() && *value >= 1.0)
            .unwrap_or(fallback);
        // A frame size or rate is far below `u32::MAX`; the clamp keeps the cast exact.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let whole = value.round().clamp(1.0, f64::from(u32::MAX)) as u32;
        whole
    };
    CameraRequest {
        width: whole(
            settings.and_then(|settings| settings.width),
            project.settings.output_profile.width,
        ),
        height: whole(
            settings.and_then(|settings| settings.height),
            project.settings.output_profile.height,
        ),
        frame_rate: whole(
            settings.and_then(|settings| settings.frame_rate),
            project.settings.capture.frame_rate,
        ),
    }
}

/// The live sources the visible elements of `scene` show.
pub(crate) fn wanted(project: &Project, scene: &Scene, engine: Option<BrowserEngine>) -> Vec<(SourceId, Wanted)> {
    let mut wanted: Vec<(SourceId, Wanted)> = Vec::new();
    // Camera sources, with the device they open and what they ask of it.
    let mut cameras: Vec<(SourceId, String, CameraRequest)> = Vec::new();
    for element in scene.elements.iter().filter(|element| element.visibility) {
        let source_id = match &element.kind {
            ElementKind::Screen(screen) => &screen.source_id,
            ElementKind::Camera(camera) => &camera.source_id,
            ElementKind::Video(video) => &video.source_id,
            ElementKind::Animation(animation) => &animation.source_id,
            ElementKind::Browser(browser) => &browser.source_id,
            _ => continue,
        };
        if wanted.iter().any(|(id, _)| id == source_id) || cameras.iter().any(|(id, ..)| id == source_id) {
            continue;
        }
        let Some(source) = project.source(source_id) else {
            continue;
        };
        match &source.kind {
            SourceKind::Screen(source) => {
                let ElementKind::Screen(screen) = &element.kind else {
                    continue;
                };
                let Some(display_id) = source.display_id.clone().filter(|id| !id.is_empty()) else {
                    // Not assigned in Studio yet: nothing to capture and nothing to report.
                    continue;
                };
                let settings = source.settings.as_ref();
                let entry = match settings.and_then(|settings| settings.capture_target) {
                    // A window is found again by its id and title (D4).
                    Some(CaptureTarget::Window) => Wanted::Session(SessionKey::Window {
                        id: display_id,
                        title: settings.and_then(|settings| settings.window_title.clone()),
                        cursor: screen.settings.show_cursor,
                    }),
                    _ => Wanted::Session(SessionKey::Display {
                        id: display_id,
                        cursor: screen.settings.show_cursor,
                    }),
                };
                wanted.push((screen.source_id.clone(), entry));
            }
            SourceKind::Camera(camera) => {
                let Some(device) = camera
                    .device_id
                    .as_ref()
                    .map(ToString::to_string)
                    .filter(|id| !id.is_empty())
                else {
                    // Not assigned in Studio yet.
                    continue;
                };
                cameras.push((source_id.clone(), device, camera_request(project, camera)));
            }
            // Picture and sound of a video play from one key, which the mixer builds the same way.
            SourceKind::Video(_) | SourceKind::Animation(_) => match element_video_key(project, element, source) {
                Some(Ok(key)) => wanted.push((source_id.clone(), Wanted::Session(SessionKey::Video(key)))),
                Some(Err(error)) => wanted.push((source_id.clone(), Wanted::Unavailable(error))),
                None => {}
            },
            SourceKind::Browser(browser) => {
                wanted.extend(browser_wanted(project, browser, engine).map(|request| (source_id.clone(), request)));
            }
            _ => {}
        }
    }
    // A camera opens once (D6): the sources that show it share the largest of their requests.
    for (source_id, device, _) in &cameras {
        let request = cameras
            .iter()
            .filter(|(_, other, _)| other == device)
            .map(|(_, _, request)| *request)
            .reduce(CameraRequest::max)
            .expect("the source itself is in the list");
        wanted.push((
            source_id.clone(),
            Wanted::Session(SessionKey::Camera {
                id: device.clone(),
                request,
            }),
        ));
    }
    wanted
}

/// What the renderer follows: the sources of the Program scene, then those only the previewed
/// scene shows, and which of them these are.
///
/// Program's come first and never change for the preview. A source both scenes show is Program's.
/// Of the rest of the preview, a source that cannot have a session is left out (it is not reported
/// either), a film gets its own silent decoder ([`VideoKey::for_preview`](bridge_platform::VideoKey)),
/// and a page is taken only while it fits beside the pages listed before it, so that it takes no
/// room a Program page needs.
pub(crate) fn wanted_with_preview(
    project: &Project,
    program: Option<&Scene>,
    preview: Option<&Scene>,
    engine: Option<BrowserEngine>,
) -> (Vec<(SourceId, Wanted)>, HashSet<SourceId>) {
    let mut list = program.map(|scene| wanted(project, scene, engine)).unwrap_or_default();
    let mut preview_only = HashSet::new();
    let Some(preview) = preview else {
        return (list, preview_only);
    };
    for (id, request) in wanted(project, preview, engine) {
        if list.iter().any(|(listed, _)| *listed == id) {
            continue;
        }
        let Wanted::Session(mut key) = request else {
            continue;
        };
        match &key {
            SessionKey::Video(video) => key = SessionKey::Video(video.for_preview()),
            SessionKey::Browser(page) => {
                // One session per key: a page listed already costs nothing.
                let pages: HashMap<&BrowserKey, (u32, u32)> = list
                    .iter()
                    .filter_map(|(_, listed)| match listed {
                        Wanted::Session(SessionKey::Browser(page)) => Some((page, (page.width, page.height))),
                        _ => None,
                    })
                    .collect();
                if !pages.contains_key(page) && !pages_fit(pages.into_values(), (page.width, page.height)) {
                    continue;
                }
            }
            _ => {}
        }
        preview_only.insert(id.clone());
        list.push((id, Wanted::Session(key)));
    }
    (list, preview_only)
}

/// What a browser source asks for. `None` when it has no address yet: nothing to draw and nothing
/// to report.
fn browser_wanted(project: &Project, browser: &BrowserSource, engine: Option<BrowserEngine>) -> Option<Wanted> {
    let unavailable = |code, message: String| Some(Wanted::Unavailable(LiveError { code, message }));
    let Some(engine) = engine else {
        // No engine: one report, no session, nothing to retry.
        return unavailable(
            source_error_code::UNSUPPORTED,
            "there is no browser engine, so Bridge cannot show web pages".to_owned(),
        );
    };
    let output = (
        whole_pixels(project.settings.output_profile.width),
        whole_pixels(project.settings.output_profile.height),
    );
    match BrowserKey::new(browser, output, engine.bridge_port)? {
        // A page too large is refused here, so that no session is opened and retried every 2 s.
        Ok(key) => match key.check_size() {
            Ok(()) => Some(Wanted::Session(SessionKey::Browser(key))),
            Err(error) => Some(Wanted::Unavailable(error)),
        },
        Err(error) => unavailable(PAGE_FAILED, error.to_string()),
    }
}

/// A size of the output frame in whole pixels.
fn whole_pixels(value: f64) -> u32 {
    // The clamp keeps the cast exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = if value.is_finite() {
        value.round().clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        0
    };
    whole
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
}

struct Uploaded {
    /// Imported from capture, which writes it. Never a copy destination.
    shared: bool,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    seq: u64,
}

struct Live {
    subscription: Option<Subscription>,
    /// The key the scene asked for last. A camera can hold another key: the session that was
    /// already open when this source arrived.
    asked: Option<SessionKey>,
    /// Why there is no session.
    unavailable: Option<LiveError>,
    /// The planes of a camera, converted into `uploaded`.
    yuv: Option<Nv12Planes>,
    uploaded: Option<Uploaded>,
    /// The shared texture slot the renderer holds. Capture does not write it.
    held: Option<(Arc<SlotGuard>, usize)>,
    /// Frames that failed the consistency check, logged once.
    bad_frame_logged: bool,
    /// Only the scene preview shows it, so it is no source of Program.
    preview_only: bool,
}

/// Subscriptions and textures of the sources in the Program scene.
#[derive(Default)]
pub(crate) struct LiveTextures {
    manager: Option<Arc<SourceManager>>,
    sources: HashMap<SourceId, Live>,
    shared: Option<SharedTextures>,
    /// Slots to give back to capture after this tick's draw.
    releasing: Vec<(Arc<SlotGuard>, usize)>,
    /// Shared textures this tick draws.
    used: Vec<wgpu::Texture>,
    /// Converts camera frames. Built when the first one arrives.
    converter: Option<Nv12Converter>,
}

/// What the upload of a GPU frame needs besides the device.
struct SharedContext<'a> {
    shared: &'a mut Option<SharedTextures>,
    releasing: &'a mut Vec<(Arc<SlotGuard>, usize)>,
    used: &'a mut Vec<wgpu::Texture>,
    converter: &'a mut Option<Nv12Converter>,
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

    /// Prepares sharing textures with capture. `None` when this renderer cannot (not Direct3D 12).
    pub(crate) fn enable_gpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Arc<GpuShare>> {
        self.shared = SharedTextures::new(device, queue);
        self.shared.as_ref().map(SharedTextures::gpu_share)
    }

    /// After the draw: returns shared textures to the common state, signals the renderer's fence,
    /// and frees the slots that left the screen.
    pub(crate) fn finish_tick(&mut self) {
        if let Some(shared) = &mut self.shared {
            shared.finish_tick(&self.used, &mut self.releasing);
        }
        self.used.clear();
    }

    /// Follows the sources `wanted` names: subscribes to new ones, releases the ones that left
    /// (their sessions linger a while), and uploads each source's newest frame. A source in
    /// `preview_only` is uploaded only when `upload_preview` is set, so it costs Program nothing
    /// in the ticks in which the preview does not draw.
    pub(crate) fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &TextureLayout,
        wanted: &[(SourceId, Wanted)],
        preview_only: &HashSet<SourceId>,
        upload_preview: bool,
    ) {
        self.used.clear();
        self.retain_wanted(wanted);
        for (id, request) in wanted {
            let live = self.sources.entry(id.clone()).or_insert_with(|| Live {
                subscription: None,
                asked: None,
                unavailable: None,
                yuv: None,
                uploaded: None,
                held: None,
                bad_frame_logged: false,
                preview_only: false,
            });
            live.preview_only = preview_only.contains(id);
            live.unavailable = None;
            match request {
                // `retain_wanted` already reset what a changed key or an unavailable source holds.
                Wanted::Unavailable(error) => live.unavailable = Some(error.clone()),
                Wanted::Session(key) => {
                    if live.subscription.is_none()
                        && let Some(manager) = &self.manager
                    {
                        // Another consumer may have the camera open already: join its session.
                        let joined = match key {
                            SessionKey::Camera { id, request } => manager.camera_key(id, *request),
                            other => other.clone(),
                        };
                        live.subscription = Some(manager.acquire(joined));
                        live.asked = Some(key.clone());
                    }
                }
            }
            let mut shared = SharedContext {
                shared: &mut self.shared,
                releasing: &mut self.releasing,
                used: &mut self.used,
                converter: &mut self.converter,
            };
            if upload_preview || !live.preview_only {
                live.upload(device, queue, layout, &mut shared);
            }
        }
    }

    /// After a draw of the scene preview, which read `drawn`: returns the shared textures among
    /// them to the common state and signals the renderer's fence again. Frees no slot.
    pub(crate) fn finish_preview<'a>(&mut self, drawn: impl Iterator<Item = &'a SourceId>) {
        let textures: Vec<wgpu::Texture> = drawn
            .collect::<HashSet<_>>()
            .into_iter()
            .filter_map(|id| self.sources.get(id)?.uploaded.as_ref())
            .filter(|uploaded| uploaded.shared)
            .map(|uploaded| uploaded.texture.clone())
            .collect();
        if let Some(shared) = &mut self.shared {
            shared.finish_tick(&textures, &mut Vec::new());
        }
    }

    /// Lets go of what `wanted` no longer asks for, and of the session of a source whose key
    /// changed or that cannot have one. It never acquires: a sleeping renderer calls this alone, so
    /// the sessions of an old document can close while nobody draws. Sources `wanted` still names
    /// keep their subscription and picture.
    pub(crate) fn retain_wanted(&mut self, wanted: &[(SourceId, Wanted)]) {
        let gone: Vec<SourceId> = self
            .sources
            .keys()
            .filter(|id| !wanted.iter().any(|(wanted_id, _)| wanted_id == *id))
            .cloned()
            .collect();
        for id in gone {
            if let Some(mut live) = self.sources.remove(&id) {
                self.releasing.extend(live.held.take());
            }
        }
        for (id, request) in wanted {
            let Some(live) = self.sources.get_mut(id) else {
                continue;
            };
            match request {
                Wanted::Unavailable(_) => {
                    live.subscription = None;
                    live.asked = None;
                    live.uploaded = None;
                    live.yuv = None;
                    self.releasing.extend(live.held.take());
                }
                // A key that changed (another display, the cursor toggled, another camera mode)
                // is another session.
                Wanted::Session(key) => {
                    if live.asked.as_ref().is_some_and(|asked| asked != key) {
                        live.subscription = None;
                        live.uploaded = None;
                        live.yuv = None;
                        self.releasing.extend(live.held.take());
                    }
                }
            }
        }
    }

    /// Lets go of everything after the device was lost (D12). Slots the renderer held are free at
    /// once: nothing on the dead device reads them. The subscriptions are returned to keep.
    pub(crate) fn abandon(&mut self) -> Vec<Subscription> {
        let free = |(guard, slot): (Arc<SlotGuard>, usize)| guard.in_use[slot].store(false, Ordering::Release);
        self.releasing.drain(..).for_each(free);
        self.used.clear();
        self.shared = None;
        self.converter = None;
        self.sources
            .drain()
            .filter_map(|(_, mut live)| {
                if let Some(held) = live.held.take() {
                    free(held);
                }
                live.subscription.take()
            })
            .collect()
    }

    /// Every subscribed source of Program with its session, for `runtime.stats`.
    pub(crate) fn live_sources(&self) -> Vec<(SourceId, LiveSource)> {
        self.sources
            .iter()
            .filter(|(_, live)| !live.preview_only)
            .filter_map(|(id, live)| Some((id.clone(), live.subscription.as_ref()?.source().clone())))
            .collect()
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
        if live.uploaded.is_some() {
            return Some(LiveReport::Drawing);
        }
        if let Some(error) = &live.unavailable {
            return Some(LiveReport::Failed(error.clone()));
        }
        let status = live.subscription.as_ref()?.source().status.borrow().clone();
        Some(match status {
            LiveStatus::Failed(error) => LiveReport::Failed(error),
            LiveStatus::Starting | LiveStatus::Live => LiveReport::Waiting,
        })
    }
}

impl Live {
    fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &TextureLayout,
        shared: &mut SharedContext<'_>,
    ) {
        let Some(subscription) = &self.subscription else {
            return;
        };
        let Some(frame) = subscription.source().frames.borrow().clone() else {
            // The device went away: draw nothing instead of the last picture.
            self.uploaded = None;
            shared.releasing.extend(self.held.take());
            return;
        };
        if let Some(uploaded) = &self.uploaded
            && uploaded.seq == frame.seq
        {
            if uploaded.shared {
                shared.used.push(uploaded.texture.clone());
            }
            return;
        }
        if let FramePixels::Gpu(shared_frame) = &frame.pixels {
            self.upload_shared(device, layout, shared, &frame, shared_frame);
            return;
        }
        // Memory frames after GPU frames (the share failed): the slot is not needed any more.
        shared.releasing.extend(self.held.take());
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
        let FramePixels::Cpu { format, data, planes } = &frame.pixels else {
            return;
        };
        match format {
            PixelFormat::Bgra8 => {}
            PixelFormat::Nv12 => {
                self.upload_nv12(device, queue, layout, shared.converter, &frame, data, planes);
                return;
            }
            // The camera session converts YUY2 before it publishes.
            PixelFormat::Yuy2 => return,
        }
        self.yuv = None;
        let stride = planes[0].stride;
        let extent = wgpu::Extent3d {
            width: frame.width,
            height: frame.height,
            depth_or_array_layers: 1,
        };
        let reuse = self.uploaded.as_ref().is_some_and(|uploaded| {
            !uploaded.shared && uploaded.width == frame.width && uploaded.height == frame.height
        });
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
                shared: false,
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

impl Live {
    /// Uploads an NV12 camera frame and converts it into the texture the source is drawn from.
    #[allow(clippy::too_many_arguments, reason = "the pieces of one upload")]
    fn upload_nv12(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &TextureLayout,
        converter: &mut Option<Nv12Converter>,
        frame: &bridge_platform::VideoFrame,
        data: &[u8],
        planes: &[Plane],
    ) {
        let converter = converter.get_or_insert_with(|| Nv12Converter::new(device));
        let same_size = self
            .yuv
            .as_ref()
            .is_some_and(|yuv| yuv.size() == (frame.width, frame.height));
        if !same_size || self.uploaded.is_none() {
            // A new size is new textures (the camera mode changed).
            let yuv = Nv12Planes::new(device, converter, frame.width, frame.height);
            let view = yuv.output.create_view(&wgpu::TextureViewDescriptor::default());
            self.uploaded = Some(Uploaded {
                shared: false,
                texture: yuv.output.clone(),
                bind_group: layout.bind(device, &view, "camera"),
                width: frame.width,
                height: frame.height,
                seq: frame.seq,
            });
            self.yuv = Some(yuv);
        }
        if let (Some(yuv), Some(uploaded)) = (&self.yuv, &mut self.uploaded) {
            yuv.convert(device, queue, converter, data, planes, frame.color);
            uploaded.seq = frame.seq;
        }
    }

    /// Draws a frame that stays on the GPU. On failure it tells capture to use memory.
    fn upload_shared(
        &mut self,
        device: &wgpu::Device,
        layout: &TextureLayout,
        context: &mut SharedContext<'_>,
        frame: &bridge_platform::VideoFrame,
        shared_frame: &bridge_platform::SharedFrame,
    ) {
        let Some(subscription) = &self.subscription else {
            return;
        };
        // Hold the slot before anything reads it, so capture does not overwrite it meanwhile.
        shared_frame.guard.in_use[shared_frame.slot].store(true, Ordering::Release);
        let prepared = match context.shared {
            Some(shared) => shared.prepare(shared_frame, (frame.width, frame.height), device, layout),
            None => Err("this renderer cannot read shared textures".to_owned()),
        };
        match prepared {
            Ok((texture, bind_group)) => {
                let held = (Arc::clone(&shared_frame.guard), shared_frame.slot);
                if let Some(previous) = self.held.replace(held) {
                    context.releasing.push(previous);
                }
                context.used.push(texture.clone());
                self.uploaded = Some(Uploaded {
                    shared: true,
                    texture,
                    bind_group,
                    width: frame.width,
                    height: frame.height,
                    seq: frame.seq,
                });
            }
            Err(error) => {
                tracing::warn!(%error, "a shared texture cannot be drawn; the source falls back to the memory path");
                shared_frame.guard.in_use[shared_frame.slot].store(false, Ordering::Release);
                subscription.source().report_gpu_failure();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::ProjectBlob;
    use bridge_platform::{VideoKey, animation_key, scene_video_key};
    use bridge_project::{AnimationSource, Rate};
    use serde_json::{Value, json};

    use super::*;

    fn source(playback_mode: &str) -> AnimationSource {
        serde_json::from_value(json!({
            "mediaKind": "video", "format": "mp4", "startFrame": 4, "startOffsetMs": 500,
            "startPositionMs": 1500, "durationMs": 2000, "trigger": "manual", "intervalMs": null,
            "playbackMode": playback_mode, "repeatCount": 3, "playbackRate": 2, "pauseOnHide": false,
            "resetOnSceneStart": true, "endBehavior": "reset", "volume": 0.5
        }))
        .expect("animation source")
    }

    fn key(source: &AnimationSource) -> VideoKey {
        animation_key(source, "abc", Rate::from_fps(30.0))
    }

    #[test]
    fn only_the_playback_mode_of_an_animation_counts() {
        let expected = |looping| VideoKey {
            sha256: "abc".to_owned(),
            start_ms: 0,
            end_ms: None,
            looping,
            rate_milli: 1000,
            fps: Rate::from_fps(30.0),
            restart_on_activate: false,
            autoplay: true,
            sound: false,
            preview: false,
        };
        assert_eq!(key(&source("once")), expected(false));
        assert_eq!(key(&source("loop")), expected(true));
        assert_eq!(key(&source("something-new")), expected(false));
    }

    const VIDEO_ASSET: &str = "00000000-0000-4000-8000-000000000004";
    const VIDEO_SOURCE: &str = "00000000-0000-4000-8000-000000000011";
    const ANIMATION_SOURCE: &str = "00000000-0000-4000-8000-000000000022";

    /// The fixture with a video element and an animation that is a video file on its first scene,
    /// both visible, and the mixer channels `channels` (each lists the sources it names).
    fn project_with_channels(channels: &[&[&str]], hide: &[&str]) -> Project {
        let mut document: Value = serde_json::from_str(include_str!(
            "../../bridge-project/tests/fixtures/studio/elements-all.json"
        ))
        .expect("json");
        let project = &mut document["project"];
        let asset = project["assets"]
            .as_array_mut()
            .expect("assets")
            .iter_mut()
            .find(|asset| asset["id"] == VIDEO_ASSET)
            .expect("video asset");
        asset["location"] = json!({ "kind": "storageKey", "key": "video" });
        asset["metadata"]["sha256"] = json!("a".repeat(64));
        let animation = project["sources"]
            .as_array_mut()
            .expect("sources")
            .iter_mut()
            .find(|source| source["id"] == ANIMATION_SOURCE)
            .expect("animation source");
        animation["mediaKind"] = json!("video");
        animation["assetId"] = json!(VIDEO_ASSET);
        let scene = &mut project["scenes"][0];
        for element in scene["elements"].as_array_mut().expect("elements") {
            if hide.iter().any(|id| element["sourceId"] == *id) {
                element["visibility"] = json!(false);
            }
        }
        let template = project["audioMixer"]["channels"][0].clone();
        project["audioMixer"]["channels"] = Value::Array(
            channels
                .iter()
                .enumerate()
                .map(|(index, sources)| {
                    let mut channel = template.clone();
                    channel["id"] = json!(format!("00000000-0000-4000-8000-0000000001{index:02}"));
                    channel["sourceIds"] = json!(sources);
                    channel
                })
                .collect(),
        );
        let Value::Object(map) = document else { unreachable!() };
        bridge_project::parse(&ProjectBlob(map)).expect("project").project
    }

    fn video_keys(project: &Project) -> Vec<(SourceId, VideoKey)> {
        wanted(project, &project.scenes[0], None)
            .into_iter()
            .filter_map(|(id, wanted)| match wanted {
                Wanted::Session(SessionKey::Video(key)) => Some((id, key)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_renderer_and_the_mixer_build_the_same_key_for_a_source() {
        let project = project_with_channels(&[&[VIDEO_SOURCE], &[]], &[]);
        let keys = video_keys(&project);
        assert_eq!(keys.len(), 2);
        for (id, key) in &keys {
            let from_the_mixer = scene_video_key(&project, &project.scenes[0], id)
                .expect("a visible element")
                .expect("a key");
            assert_eq!(*key, from_the_mixer, "{id}");
        }
        // The video source is in a channel and its decoder decodes the sound. The animation
        // source is in none.
        let sound = |wanted: &str| {
            keys.iter()
                .find(|(id, _)| id.to_string() == wanted)
                .map(|(_, key)| key.sound)
        };
        assert_eq!(sound(VIDEO_SOURCE), Some(true));
        assert_eq!(sound(ANIMATION_SOURCE), Some(false));
    }

    #[test]
    fn a_source_with_no_channel_plays_the_key_it_always_had() {
        let silent = video_keys(&project_with_channels(&[&[]], &[]));
        assert_eq!(silent.len(), 2);
        assert!(silent.iter().all(|(_, key)| !key.sound));
        // Listing it changes the key by the one field, and by nothing else.
        let listed = video_keys(&project_with_channels(&[&[VIDEO_SOURCE]], &[]));
        for ((id, before), (_, after)) in silent.iter().zip(&listed) {
            assert_eq!(
                *after,
                VideoKey {
                    sound: id.to_string() == VIDEO_SOURCE,
                    ..before.clone()
                }
            );
        }
    }

    #[test]
    fn a_hidden_element_has_no_key_for_the_mixer_and_none_for_the_renderer() {
        let project = project_with_channels(&[&[VIDEO_SOURCE]], &[VIDEO_SOURCE]);
        let keys = video_keys(&project);
        assert_eq!(keys.len(), 1);
        assert!(scene_video_key(&project, &project.scenes[0], &SourceId::from(VIDEO_SOURCE)).is_none());
    }

    const BROWSER_SOURCE: &str = "00000000-0000-4000-8000-000000000017";

    /// The fixture, whose first scene shows the browser source, with `url` as its address.
    fn project_with_url(url: &str) -> Project {
        let mut document: Value = serde_json::from_str(include_str!(
            "../../bridge-project/tests/fixtures/studio/elements-all.json"
        ))
        .expect("json");
        let source = document["project"]["sources"]
            .as_array_mut()
            .expect("sources")
            .iter_mut()
            .find(|source| source["id"] == BROWSER_SOURCE)
            .expect("browser source");
        source["url"] = json!(url);
        let Value::Object(map) = document else { unreachable!() };
        bridge_project::parse(&ProjectBlob(map)).expect("project").project
    }

    fn browser_request(project: &Project, engine: Option<BrowserEngine>) -> Option<Wanted> {
        wanted(project, &project.scenes[0], engine)
            .into_iter()
            .find(|(id, _)| id.to_string() == BROWSER_SOURCE)
            .map(|(_, wanted)| wanted)
    }

    const ENGINE: Option<BrowserEngine> = Some(BrowserEngine { bridge_port: 9473 });

    #[test]
    fn without_an_engine_a_browser_is_unsupported_and_asks_for_no_session() {
        // Whatever the address is, also none.
        for url in [
            "https://example.com/chat",
            "",
            "file:///etc/passwd",
            "http://localhost:9473/",
        ] {
            let project = project_with_url(url);
            let Some(Wanted::Unavailable(error)) = browser_request(&project, None) else {
                panic!("expected unsupported for {url}");
            };
            assert_eq!(error.code, bridge_contract::source_error_code::UNSUPPORTED);
            assert!(!error.message.contains("example.com"), "{}", error.message);
        }
    }

    #[test]
    fn a_page_over_the_size_limit_is_unsupported_at_once_and_opens_no_session() {
        let mut project = project_with_url("https://example.com/chat?token=SECRET");
        let set_size = |project: &mut Project, width: f64, height: f64| {
            for source in &mut project.sources {
                if let bridge_project::SourceKind::Browser(browser) = &mut source.kind {
                    browser.width = width;
                    browser.height = height;
                }
            }
        };
        set_size(&mut project, 4096.0, 4096.0);
        assert!(matches!(
            browser_request(&project, ENGINE),
            Some(Wanted::Session(SessionKey::Browser(_)))
        ));
        for (width, height) in [(4097.0, 100.0), (100.0, 4097.0), (1.0e9, 600.0)] {
            set_size(&mut project, width, height);
            let Some(Wanted::Unavailable(error)) = browser_request(&project, ENGINE) else {
                panic!("expected a refusal for {width}x{height}");
            };
            assert_eq!(error.code, bridge_contract::source_error_code::UNSUPPORTED);
            assert!(!error.message.contains("SECRET"), "{}", error.message);
        }
    }

    const SCREEN_SOURCE: &str = "00000000-0000-4000-8000-000000000007";

    /// The fixture's first scene as Program and an empty copy of it as the preview, both made
    /// from the elements `keep` picks by their source.
    fn two_scenes(project: &Project, program: impl Fn(&str) -> bool, preview: impl Fn(&str) -> bool) -> (Scene, Scene) {
        let pick = |keep: &dyn Fn(&str) -> bool| {
            let mut scene = project.scenes[0].clone();
            scene
                .elements
                .retain(|element| element.source_id().is_some_and(|id| keep(id.as_ref())));
            scene
        };
        (pick(&program), pick(&preview))
    }

    fn ids(list: &[(SourceId, Wanted)]) -> Vec<String> {
        list.iter().map(|(id, _)| id.to_string()).collect()
    }

    #[test]
    fn program_comes_first_and_the_preview_adds_only_what_it_lacks() {
        let project = project_with_url("https://example.com/chat");
        let (program, preview) = two_scenes(&project, |id| id == SCREEN_SOURCE, |_| true);
        let alone = wanted(&project, &program, ENGINE);
        let (list, only) = wanted_with_preview(&project, Some(&program), Some(&preview), ENGINE);
        assert_eq!(list[..alone.len()], alone[..], "Program's list changed");
        assert!(!only.contains(&SourceId::from(SCREEN_SOURCE)));
        assert!(only.contains(&SourceId::from(BROWSER_SOURCE)));
        assert_eq!(list.len(), alone.len() + only.len());
        assert_eq!(ids(&list).iter().filter(|id| *id == SCREEN_SOURCE).count(), 1);
        // Without a preview the list is Program's.
        assert_eq!(
            wanted_with_preview(&project, Some(&program), None, ENGINE),
            (alone, HashSet::new())
        );
    }

    #[test]
    fn a_film_of_the_preview_is_its_own_silent_copy_and_nothing_that_cannot_open_is_taken() {
        let project = project_with_channels(&[&[VIDEO_SOURCE]], &[]);
        let (program, preview) = two_scenes(&project, |_| false, |_| true);
        let (list, only) = wanted_with_preview(&project, Some(&program), Some(&preview), None);
        let films: Vec<&VideoKey> = list
            .iter()
            .filter_map(|(_, wanted)| match wanted {
                Wanted::Session(SessionKey::Video(key)) => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(films.len(), 2);
        assert!(films.iter().all(|key| key.preview && !key.sound), "{films:?}");
        assert!(only.contains(&SourceId::from(VIDEO_SOURCE)));
        // Without a browser engine the page cannot open.
        assert!(!ids(&list).iter().any(|listed| listed == BROWSER_SOURCE));
        assert!(list.iter().all(|(_, wanted)| matches!(wanted, Wanted::Session(_))));
        // The same film on Program is Program's, sound and all.
        let (list, only) = wanted_with_preview(&project, Some(&preview), Some(&preview), None);
        assert!(only.is_empty());
        assert!(
            list.iter()
                .all(|(_, wanted)| !matches!(wanted, Wanted::Session(SessionKey::Video(key)) if key.preview))
        );
    }

    #[test]
    fn a_preview_page_that_does_not_fit_beside_program_is_left_out() {
        // Two pages of 4096 by 3000 fit in the pixels of the shown pages, three do not.
        let mut project = project_with_url("https://example.com/program");
        // Two more pages, in place of the animation and the video source.
        let page = project
            .source(&SourceId::from(BROWSER_SOURCE))
            .expect("browser")
            .kind
            .clone();
        for (id, url) in [
            (ANIMATION_SOURCE, "https://example.com/second"),
            (VIDEO_SOURCE, "https://example.com/third"),
        ] {
            let source = project
                .sources
                .iter_mut()
                .find(|source| source.id.to_string() == id)
                .expect("source");
            source.kind = page.clone();
            if let SourceKind::Browser(browser) = &mut source.kind {
                url.clone_into(&mut browser.url);
            }
        }
        for source in &mut project.sources {
            if let SourceKind::Browser(browser) = &mut source.kind {
                browser.width = 4096.0;
                browser.height = 3000.0;
            }
        }
        let (program, mut preview) = two_scenes(&project, |id| id == BROWSER_SOURCE, |id| id == BROWSER_SOURCE);
        let element = preview.elements[0].clone();
        let mut second = element.clone();
        if let ElementKind::Browser(element) = &mut second.kind {
            element.source_id = SourceId::from(ANIMATION_SOURCE);
        }
        preview.elements = vec![second.clone()];
        let pages = |list: &[(SourceId, Wanted)]| list.len();
        // Beside one page of Program it fits.
        let (list, only) = wanted_with_preview(&project, Some(&program), Some(&preview), ENGINE);
        assert_eq!((pages(&list), only.len()), (2, 1));
        // Beside two it does not.
        let mut program_of_two = program.clone();
        program_of_two.elements.push(second);
        let mut third = element;
        if let ElementKind::Browser(element) = &mut third.kind {
            element.source_id = SourceId::from(VIDEO_SOURCE);
        }
        preview.elements = vec![third];
        let (list, only) = wanted_with_preview(&project, Some(&program_of_two), Some(&preview), ENGINE);
        assert_eq!((pages(&list), only.len()), (2, 0));
    }

    #[test]
    fn with_an_engine_a_browser_asks_for_a_page_or_says_why_not() {
        let project = project_with_url("https://example.com/chat?token=SECRET");
        let Some(Wanted::Session(SessionKey::Browser(key))) = browser_request(&project, ENGINE) else {
            panic!("expected a page");
        };
        assert_eq!((key.width, key.height), (800, 600));
        assert!(!format!("{key:?}").contains("SECRET"));
        // No address: nothing to draw and nothing to report.
        assert_eq!(browser_request(&project_with_url(""), ENGINE), None);
        // A refused address is `page_failed`, and the message holds no address.
        for url in [
            "file:///C:/secret.html",
            "http://localhost:9473/SECRET",
            "https://u:p@example.com/SECRET",
        ] {
            let Some(Wanted::Unavailable(error)) = browser_request(&project_with_url(url), ENGINE) else {
                panic!("expected a refusal for {url}");
            };
            assert_eq!(error.code, bridge_platform::PAGE_FAILED);
            assert!(
                !error.message.contains("SECRET") && !error.message.contains("secret"),
                "{}",
                error.message
            );
        }
    }
}
