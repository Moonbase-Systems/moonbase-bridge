//! Live sources on the GPU: the newest frame of every screen, camera, video, and video animation in
//! the Program scene.
//!
//! The renderer never waits for a source. Each tick it takes the newest frame the session
//! published and uploads it when it is new. A source with no frame draws nothing.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bridge_contract::{SourceId, source_error_code};
use bridge_platform::{
    CameraRequest, FramePixels, GpuShare, LiveError, LiveSource, LiveStatus, PixelFormat, Plane, SessionKey, SlotGuard,
    SourceManager, Subscription, VideoKey,
};
use bridge_project::{
    AnimationSource, AssetId, AssetLocation, CameraSource, CaptureTarget, ElementKind, MediaKind, PlaybackMode,
    Project, Rate, Scene, SourceKind, VideoSettings, VideoSource,
};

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

/// The digest of the stored file `asset_id` names, or why there is none. `what` names the source
/// in the message.
fn stored_file<'a>(project: &'a Project, asset_id: Option<&AssetId>, what: &str) -> Result<&'a str, LiveError> {
    let error = |code, message: String| LiveError { code, message };
    let Some(asset) = asset_id.and_then(|id| project.asset(id)) else {
        return Err(error(
            source_error_code::ASSET_MISSING,
            format!("the {what} source has no file"),
        ));
    };
    if !matches!(asset.location, AssetLocation::StorageKey(_)) {
        return Err(error(
            source_error_code::UNSUPPORTED,
            format!("asset {} is not a stored file", asset.id),
        ));
    }
    asset.sha256().ok_or_else(|| {
        error(
            source_error_code::ASSET_MISSING,
            format!("asset {} has no digest yet", asset.id),
        )
    })
}

/// What a video element plays, or why it cannot. The settings of the element count, as in Studio,
/// not the `loop` of the source.
fn video(project: &Project, source: &VideoSource, settings: &VideoSettings) -> Wanted {
    let sha256 = match stored_file(project, Some(&source.asset_id), "video") {
        Ok(sha256) => sha256,
        Err(error) => return Wanted::Unavailable(error),
    };
    // A day is far beyond any clip and keeps the cast exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let millis = |seconds: f64| (seconds.clamp(0.0, 86_400.0) * 1000.0).round() as u64;
    let start_ms = millis(settings.start_time);
    let rate = if settings.playback_rate.is_finite() && settings.playback_rate > 0.0 {
        settings.playback_rate.clamp(0.25, 4.0)
    } else {
        1.0
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rate_milli = (rate * 1000.0).round() as u32;
    Wanted::Session(SessionKey::Video(VideoKey {
        sha256: sha256.to_owned(),
        start_ms,
        // An end before the start is no end.
        end_ms: settings.end_time.map(millis).filter(|end| *end > start_ms),
        looping: settings.looping,
        rate_milli,
        fps: Rate::from_fps(project.settings.output_profile.frame_rate),
        restart_on_activate: settings.restart_on_scene_activate,
        autoplay: settings.autoplay,
        sound: false,
    }))
}

/// What an animation that is a video file plays. Studio's composition engine reads only
/// `playbackMode`: it plays at once, from the start, at normal speed, and a clip that does not
/// loop stays on its last frame. The other fields belong to the inspector preview.
fn animation_key(source: &AnimationSource, sha256: &str, fps: Rate) -> VideoKey {
    VideoKey {
        sha256: sha256.to_owned(),
        start_ms: 0,
        end_ms: None,
        looping: source.playback_mode == PlaybackMode::Loop,
        rate_milli: 1000,
        fps,
        restart_on_activate: false,
        autoplay: true,
        sound: false,
    }
}

/// What an animation that is a video file plays, or why it cannot.
fn animation(project: &Project, source: &AnimationSource) -> Wanted {
    match stored_file(project, source.asset_id.as_ref(), "animation") {
        Ok(sha256) => Wanted::Session(SessionKey::Video(animation_key(
            source,
            sha256,
            Rate::from_fps(project.settings.output_profile.frame_rate),
        ))),
        Err(error) => Wanted::Unavailable(error),
    }
}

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
pub(crate) fn wanted(project: &Project, scene: &Scene) -> Vec<(SourceId, Wanted)> {
    let mut wanted: Vec<(SourceId, Wanted)> = Vec::new();
    // Camera sources, with the device they open and what they ask of it.
    let mut cameras: Vec<(SourceId, String, CameraRequest)> = Vec::new();
    for element in scene.elements.iter().filter(|element| element.visibility) {
        let source_id = match &element.kind {
            ElementKind::Screen(screen) => &screen.source_id,
            ElementKind::Camera(camera) => &camera.source_id,
            ElementKind::Video(video) => &video.source_id,
            ElementKind::Animation(animation) => &animation.source_id,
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
            SourceKind::Video(source) => {
                if let ElementKind::Video(element) = &element.kind {
                    wanted.push((source_id.clone(), video(project, source, &element.settings)));
                }
            }
            SourceKind::Animation(source) if source.media_kind == MediaKind::Video => {
                if matches!(element.kind, ElementKind::Animation(_)) {
                    wanted.push((source_id.clone(), animation(project, source)));
                }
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

    /// Follows the sources of the Program scene: subscribes to new ones, releases the ones that
    /// left (their sessions linger a while), and uploads each source's newest frame.
    pub(crate) fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &TextureLayout,
        wanted: &[(SourceId, Wanted)],
    ) {
        self.used.clear();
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
            let live = self.sources.entry(id.clone()).or_insert_with(|| Live {
                subscription: None,
                asked: None,
                unavailable: None,
                yuv: None,
                uploaded: None,
                held: None,
                bad_frame_logged: false,
            });
            live.unavailable = None;
            match request {
                Wanted::Unavailable(error) => {
                    live.subscription = None;
                    live.asked = None;
                    live.uploaded = None;
                    live.yuv = None;
                    self.releasing.extend(live.held.take());
                    live.unavailable = Some(error.clone());
                }
                Wanted::Session(key) => {
                    // A key that changed (another display, the cursor toggled, another camera mode)
                    // is another session.
                    if live.asked.as_ref().is_some_and(|asked| asked != key) {
                        live.subscription = None;
                        live.uploaded = None;
                        live.yuv = None;
                        self.releasing.extend(live.held.take());
                    }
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
            live.upload(device, queue, layout, &mut shared);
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

    /// Every subscribed source with its session, for `runtime.stats`.
    pub(crate) fn live_sources(&self) -> Vec<(SourceId, LiveSource)> {
        self.sources
            .iter()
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
    use serde_json::json;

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
        };
        assert_eq!(key(&source("once")), expected(false));
        assert_eq!(key(&source("loop")), expected(true));
        assert_eq!(key(&source("something-new")), expected(false));
    }
}
