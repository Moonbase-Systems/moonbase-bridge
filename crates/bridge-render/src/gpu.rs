//! The GPU: adapter and device, the off-screen target, pipelines, and frame readback.
//!
//! No window and no surface. The target is `Rgba8Unorm`, not `Rgba8UnormSrgb`: Pixi blends
//! gamma-encoded values, and so does Program Output (ADR-011).

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use bridge_contract::{AdapterInfo, RendererInfo, SourceId};
use bridge_platform::{MediaClock, TickHint};
use bridge_project::{
    Asset, AssetId, BlendMode, ElementId, ElementKind, GradientKind, Project, Scene, SceneElement, ShapeSettings,
    ShapeType,
};
use bytemuck::{Pod, Zeroable};

use crate::backdrop::{Backdrops, Glass};
use crate::color::{self, Rgba};
use crate::effects::{self, IRect};
use crate::geometry::{Affine, Rect, Size};
use crate::layers::{self, CompositeUniform, EffectLayers};
use crate::layout::{Background, DrawItem, DrawList, MediaSizes, MetadataSizes, element_asset, shows_live};
use crate::live::{self, BrowserEngineSlot, LiveReport, LiveTextures};
use crate::text::{Placement, TextLayer};
use crate::textures::{AssetDir, LutTable, TextureLayout, TextureStatus, Textures};
use crate::transition::{FadeLayer, Mix};

/// Format of the target and of every frame read back: 8-bit RGBA, sRGB values, alpha 1.
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Bytes per pixel of [`FORMAT`].
pub const BYTES_PER_PIXEL: u32 = 4;
/// Gradient stops a shape keeps. Studio does not limit them; more are dropped with a warning.
const MAX_STOPS: usize = 8;

/// Why the renderer could not start or draw.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    /// No GPU adapter, not even a software one.
    #[error("no GPU adapter: {0}")]
    NoAdapter(String),
    /// The adapter refused to create a device.
    #[error("GPU device: {0}")]
    Device(String),
    /// Reading a frame back failed.
    #[error("frame readback: {0}")]
    Readback(String),
}

/// Whether the GPU device still works (D12). Clones see the same state.
///
/// wgpu reports a lost device through a callback that may run inside any wgpu call, so the
/// callback only sets this flag. The Program loop looks at it every tick.
#[derive(Debug, Clone, Default)]
pub struct DeviceHealth(Arc<HealthState>);

#[derive(Debug, Default)]
struct HealthState {
    lost: AtomicBool,
    why: Mutex<Option<String>>,
    validation: AtomicU64,
}

impl DeviceHealth {
    /// Why the device is lost, or `None` while it works.
    pub fn lost(&self) -> Option<String> {
        if !self.0.lost.load(Ordering::Acquire) {
            return None;
        }
        Some(
            self.0
                .why
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .unwrap_or_else(|| "the GPU device was lost".to_owned()),
        )
    }

    /// wgpu validation errors seen while the device worked.
    pub fn validation_errors(&self) -> u64 {
        self.0.validation.load(Ordering::Relaxed)
    }

    /// Marks the device lost. Only the first call is kept and logged.
    pub(crate) fn mark_lost(&self, why: impl Into<String>) {
        let mut slot = self.0.why.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            let why = why.into();
            tracing::error!(%why, "the GPU device of Program Output is lost");
            *slot = Some(why);
        }
        self.0.lost.store(true, Ordering::Release);
    }

    /// Watches `device`: a lost device, and errors that mean one (D12).
    fn watch(&self, device: &wgpu::Device) {
        let health = self.clone();
        device.set_device_lost_callback(move |reason, message| {
            // May run inside a wgpu call: set the flag and nothing else.
            health.mark_lost(format!("{reason:?}: {message}"));
        });
        let health = self.clone();
        let logged = Mutex::new(std::collections::HashSet::<String>::new());
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| match error {
            wgpu::Error::OutOfMemory { .. } | wgpu::Error::Internal { .. } => {
                health.mark_lost(error.to_string());
            }
            wgpu::Error::Validation { .. } if health.lost().is_some() => {}
            wgpu::Error::Validation { description, .. } => {
                health.0.validation.fetch_add(1, Ordering::Relaxed);
                // A validation error is a bug. Debug builds stop as wgpu does by default; release
                // keeps the stream going and logs each message once.
                #[allow(clippy::manual_assert, reason = "debug builds only")]
                if cfg!(debug_assertions) {
                    panic!("wgpu validation error: {description}");
                }
                if logged
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(description.clone())
                {
                    tracing::error!(%description, "wgpu validation error");
                }
            }
        }));
    }
}

/// Which adapters a GPU may open on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoftwareAdapter {
    /// Hardware first, else the software fallback (WARP, lavapipe).
    Allow,
    /// Hardware only. Right after a driver reset Windows may briefly list only WARP.
    Refuse,
}

/// Loses a GPU device on purpose, for tests and fault injection (D12).
#[derive(Debug, Clone)]
pub struct DeviceLossTrigger {
    device: wgpu::Device,
}

impl DeviceLossTrigger {
    /// Destroys the device. wgpu reports it lost on the next poll.
    pub fn destroy(&self) {
        self.device.destroy();
    }

    /// Removes the Direct3D 12 device as a driver reset would (`ID3D12Device5::RemoveDevice`).
    /// `false` when the device is not on Direct3D 12.
    pub fn remove(&self) -> bool {
        crate::shared_texture::remove_device(&self.device)
    }
}

/// An adapter and its device.
#[derive(Debug)]
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: RendererInfo,
    health: DeviceHealth,
}

impl Gpu {
    /// Opens the preferred adapter: a hardware one, else the software fallback (WARP on
    /// Windows, lavapipe on Linux). `WGPU_BACKEND` overrides the backend, for tests.
    pub fn new() -> Result<Self, RenderError> {
        Self::open(None)
    }

    /// Like [`Gpu::new`], with `choice` picking the adapter: its index in
    /// `capabilities.renderer.adapters`, or part of its name (`--gpu`).
    pub fn open(choice: Option<&str>) -> Result<Self, RenderError> {
        Self::open_with(choice, SoftwareAdapter::Allow)
    }

    /// Like [`Gpu::open`]. With [`SoftwareAdapter::Refuse`] a software adapter is an error.
    pub fn open_with(choice: Option<&str>, software_adapter: SoftwareAdapter) -> Result<Self, RenderError> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        let backends = wgpu::Backends::from_env().unwrap_or(default_backends());
        descriptor.backends = backends;
        let instance = wgpu::Instance::new(descriptor);
        let all = pollster::block_on(instance.enumerate_adapters(backends));
        let infos: Vec<wgpu::AdapterInfo> = all.iter().map(wgpu::Adapter::get_info).collect();

        let adapter = if let Some(choice) = choice {
            let names: Vec<(String, String)> = infos
                .iter()
                .map(|info| (info.name.clone(), info.backend.to_str().to_owned()))
                .collect();
            let index = pick_adapter(&names, choice).map_err(RenderError::NoAdapter)?;
            all[index].clone()
        } else {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            }))
            .or_else(|_| {
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    force_fallback_adapter: true,
                    compatible_surface: None,
                    apply_limit_buckets: false,
                }))
            })
            .map_err(|error| RenderError::NoAdapter(error.to_string()))?
        };

        let adapter_info = adapter.get_info();
        let software = adapter_info.device_type == wgpu::DeviceType::Cpu;
        if software && software_adapter == SoftwareAdapter::Refuse {
            return Err(RenderError::NoAdapter(format!(
                "only a software adapter ({}) is there",
                adapter_info.name
            )));
        }
        let backend = adapter_info.backend.to_str().to_owned();
        let same = |other: &wgpu::AdapterInfo| {
            other.name == adapter_info.name
                && other.backend == adapter_info.backend
                && other.vendor == adapter_info.vendor
                && other.device == adapter_info.device
        };
        let mut adapters: Vec<AdapterInfo> = infos
            .iter()
            .map(|info| AdapterInfo {
                name: info.name.clone(),
                backend: info.backend.to_str().to_owned(),
                software: info.device_type == wgpu::DeviceType::Cpu,
                selected: same(info),
            })
            .collect();
        if !adapters.iter().any(|adapter| adapter.selected) {
            adapters.push(AdapterInfo {
                name: adapter_info.name.clone(),
                backend: backend.clone(),
                software,
                selected: true,
            });
        }
        let info = RendererInfo {
            adapter: adapter_info.name.clone(),
            backend,
            software,
            adapters,
        };
        if info.software {
            tracing::warn!(adapter = %info.adapter, backend = %info.backend, "software GPU adapter, Program Output may not keep up");
        } else {
            tracing::info!(adapter = %info.adapter, backend = %info.backend, "GPU adapter");
        }

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("program-output"),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..wgpu::DeviceDescriptor::default()
        }))
        .map_err(|error| RenderError::Device(error.to_string()))?;
        let health = DeviceHealth::default();
        health.watch(&device);
        Ok(Self {
            device,
            queue,
            info,
            health,
        })
    }

    /// What `capabilities.renderer` reports.
    pub fn info(&self) -> &RendererInfo {
        &self.info
    }

    /// Whether the device still works.
    pub fn health(&self) -> &DeviceHealth {
        &self.health
    }

    /// Loses this device on purpose, for tests.
    pub fn loss_trigger(&self) -> DeviceLossTrigger {
        DeviceLossTrigger {
            device: self.device.clone(),
        }
    }
}

/// The adapter `choice` names: its index in `adapters`, else the first whose name contains it
/// (ignoring case). An unknown choice lists what is there.
fn pick_adapter(adapters: &[(String, String)], choice: &str) -> Result<usize, String> {
    if let Ok(index) = choice.trim().parse::<usize>()
        && index < adapters.len()
    {
        return Ok(index);
    }
    let needle = choice.trim().to_lowercase();
    if let Some(index) = adapters
        .iter()
        .position(|(name, _)| name.to_lowercase().contains(&needle))
    {
        return Ok(index);
    }
    let list: Vec<String> = adapters
        .iter()
        .enumerate()
        .map(|(index, (name, backend))| format!("{index}: {name} ({backend})"))
        .collect();
    Err(format!(
        "no GPU adapter matches \"{choice}\"; available: {}",
        list.join(", ")
    ))
}

fn default_backends() -> wgpu::Backends {
    if cfg!(windows) {
        wgpu::Backends::DX12
    } else {
        wgpu::Backends::VULKAN
    }
}

/// Pixel size of the Program frame: the output profile rounded to even sides, at least 2.
///
/// `yuv420p` needs even sides. The layout stays in profile pixels; the target stretches them by
/// less than one pixel.
pub fn frame_size(profile: Size) -> (u32, u32) {
    let even = |side: f64| {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped")]
        let side = side.round().clamp(2.0, 16_384.0) as u32;
        side & !1
    };
    (even(profile.width), even(profile.height))
}

/// One frame read back from the GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Frame number on the Program clock.
    pub seq: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Media clock time at which the sources were sampled for this frame, in nanoseconds: the
    /// time of `update_live`. `0` when the frame was drawn without it.
    pub drawn_ns: u64,
    /// Rows top to bottom, [`BYTES_PER_PIXEL`] per pixel, no padding.
    pub data: Vec<u8>,
}

impl Frame {
    /// The RGBA bytes at `(x, y)`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * self.width + x) * BYTES_PER_PIXEL) as usize;
        [self.data[at], self.data[at + 1], self.data[at + 2], self.data[at + 3]]
    }
}

/// Puts the finished slots `(drawn_ns, seq, slot)` in the order they were drawn. `seq` alone is not
/// enough: the Program clock starts at 0 again after a change of the rate, and a frame from before
/// the change can still be on its way back.
fn ready_order(ready: &mut [(u64, u64, usize)]) {
    ready.sort_unstable();
}

/// Uniform block of `shape.wgsl`. Every field is 16 bytes, so the Rust and WGSL layouts agree.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ShapeUniform {
    row0: [f32; 4],
    row1: [f32; 4],
    size: [f32; 4],
    mode: [u32; 4],
    fill: [f32; 4],
    stroke: [f32; 4],
    gradient: [f32; 4],
    alpha: [f32; 4],
    stop_colors: [[f32; 4]; MAX_STOPS],
    stop_offsets: [[f32; 4]; 2],
}

/// Readback buffers in flight. Frame `n` is copied while frames `n-1` and `n-2` may still be
/// on their way back, so the render loop never waits for the GPU in the common case (D5).
const RING: usize = 3;

/// The target, its readback ring, and the size they were made for.
#[derive(Debug)]
struct Target {
    logical: Size,
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    padded_row: u32,
    slots: [Slot; RING],
    next: usize,
}

#[derive(Debug)]
struct Slot {
    buffer: wgpu::Buffer,
    pending: Option<Pending>,
}

/// A copy submitted to a slot and mapped asynchronously.
#[derive(Debug)]
struct Pending {
    seq: u64,
    drawn_ns: u64,
    submission: wgpu::SubmissionIndex,
    mapped: Arc<OnceLock<Result<(), wgpu::BufferAsyncError>>>,
}

impl Target {
    fn new(device: &wgpu::Device, logical: Size) -> Self {
        let (width, height) = frame_size(logical);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("program-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let padded_row = (width * BYTES_PER_PIXEL).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let slots = std::array::from_fn(|_| Slot {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("program-readback"),
                size: u64::from(padded_row) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            pending: None,
        });
        Self {
            logical,
            width,
            height,
            texture,
            view,
            padded_row,
            slots,
            next: 0,
        }
    }

    /// Copies the mapped slot into a frame and frees the slot.
    fn take(&mut self, index: usize) -> Result<Frame, RenderError> {
        let slot = &mut self.slots[index];
        let Some(pending) = slot.pending.take() else {
            return Err(RenderError::Readback("slot has no frame".to_owned()));
        };
        match pending.mapped.get() {
            Some(Ok(())) => {}
            Some(Err(error)) => return Err(RenderError::Readback(error.to_string())),
            None => return Err(RenderError::Readback("frame is not mapped yet".to_owned())),
        }
        let row = (self.width * BYTES_PER_PIXEL) as usize;
        let mut data = Vec::with_capacity(row * self.height as usize);
        {
            let mapped = slot
                .buffer
                .slice(..)
                .get_mapped_range()
                .map_err(|error| RenderError::Readback(error.to_string()))?;
            for line in mapped.chunks(self.padded_row as usize) {
                data.extend_from_slice(&line[..row]);
            }
        }
        slot.buffer.unmap();
        Ok(Frame {
            seq: pending.seq,
            width: self.width,
            height: self.height,
            drawn_ns: pending.drawn_ns,
            data,
        })
    }
}

/// Dynamic-offset uniform blocks of one type, one per draw.
#[derive(Debug)]
pub(crate) struct Uniforms {
    label: &'static str,
    block: u64,
    stride: u64,
    capacity: u64,
    layout: wgpu::BindGroupLayout,
    buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

impl Uniforms {
    pub(crate) fn new(device: &wgpu::Device, label: &'static str, block: usize) -> Self {
        let block = block as u64;
        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(block),
                },
                count: None,
            }],
        });
        let stride = block.next_multiple_of(alignment);
        let (buffer, bind_group) = uniform_buffer(device, &layout, label, block, stride * 64);
        Self {
            label,
            block,
            stride,
            capacity: 64,
            layout,
            buffer,
            bind_group,
        }
    }

    pub(crate) fn layout(&self) -> &wgpu::BindGroupLayout {
        &self.layout
    }

    pub(crate) fn bind_group(&self) -> &wgpu::BindGroup {
        &self.bind_group
    }

    /// Writes `blocks` from offset 0, growing the buffer when needed.
    pub(crate) fn write<T: Pod>(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, blocks: &[T]) {
        let count = blocks.len() as u64;
        if count > self.capacity {
            self.capacity = count.next_power_of_two();
            (self.buffer, self.bind_group) = uniform_buffer(
                device,
                &self.layout,
                self.label,
                self.block,
                self.stride * self.capacity,
            );
        }
        for (index, block) in blocks.iter().enumerate() {
            queue.write_buffer(&self.buffer, index as u64 * self.stride, bytemuck::bytes_of(block));
        }
    }

    #[expect(clippy::cast_possible_truncation, reason = "offsets stay far below 4 GiB")]
    pub(crate) fn offset(&self, index: usize) -> u32 {
        (index as u64 * self.stride) as u32
    }
}

/// Uniform block of `quad.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct PictureUniform {
    row0: [f32; 4],
    row1: [f32; 4],
    size: [f32; 4],
    content: [f32; 4],
    uv: [f32; 4],
    mode: [u32; 4],
}

/// One draw in list order.
enum Draw<'a> {
    Shape {
        blend: usize,
        index: usize,
    },
    Picture {
        blend: usize,
        index: usize,
        texture: &'a Asset,
    },
    Text {
        blend: usize,
        index: usize,
        element: &'a ElementId,
    },
    Live {
        blend: usize,
        index: usize,
        source: &'a SourceId,
    },
    /// The frame so far, blurred under the box of the element drawn next.
    Backdrop {
        index: usize,
    },
    /// The layer of an element with effects.
    Layer {
        blend: usize,
        index: usize,
        element: &'a ElementId,
        mask: Option<&'a Asset>,
    },
}

/// The draw that fills the layer of an element with effects.
struct LayerJob<'a> {
    element: &'a ElementId,
    content: Draw<'a>,
    mask: Option<&'a Asset>,
    lut: Option<&'a Asset>,
}

/// The draws of one frame and their uniform blocks.
#[derive(Default)]
struct Plan<'a> {
    /// The frame pass, in list order.
    draws: Vec<Draw<'a>>,
    /// Layers, drawn before the frame pass.
    layers: Vec<LayerJob<'a>>,
    shapes: Vec<ShapeUniform>,
    pictures: Vec<PictureUniform>,
    composites: Vec<CompositeUniform>,
}

/// What an element draws, before it has a place on a target.
enum Content<'a> {
    Shape(&'a ShapeSettings),
    Picture { texture: &'a Asset, smoothing: bool },
    Live { source: &'a SourceId, mirror: bool },
    Text(Placement),
}

/// The part of the output a target shows: the whole frame, or a layer's rectangle.
#[derive(Debug, Clone, Copy)]
struct Mapping {
    origin: (f64, f64),
    size: Size,
}

impl Mapping {
    const fn frame(logical: Size) -> Self {
        Self {
            origin: (0.0, 0.0),
            size: logical,
        }
    }

    fn layer(rect: IRect) -> Self {
        Self {
            origin: (f64::from(rect.x), f64::from(rect.y)),
            size: Size::new(f64::from(rect.width), f64::from(rect.height)),
        }
    }
}

/// Draws a [`DrawList`] into an off-screen target and reads it back.
#[derive(Debug)]
pub struct Compositor {
    gpu: Gpu,
    target: Target,
    shapes: Uniforms,
    pictures: Uniforms,
    shape_pipelines: [wgpu::RenderPipeline; 4],
    picture_pipelines: [wgpu::RenderPipeline; 4],
    texture_layout: TextureLayout,
    textures: Textures,
    live: Box<LiveTextures>,
    /// Where the video decoders read the time of the newest tick.
    tick_hint: Option<Arc<TickHint>>,
    /// Whether browser sources can open pages. Off until a browser engine is wired in.
    browser_engine: BrowserEngineSlot,
    /// When the tick being drawn was due, and the time between ticks: what the hint gets.
    tick_plan: Option<(u64, u64)>,
    /// Media clock time of the last `update_live`, which the next `submit` stamps on its frame.
    drawn_ns: u64,
    text: TextLayer,
    effects: Box<EffectLayers>,
    backdrops: Box<Backdrops>,
    scale: Box<ScalePipeline>,
    /// The picture a fade starts from.
    fade: Box<FadeLayer>,
    /// Preview copy in flight, if a monitor asked for one.
    preview: Option<PreviewCopy>,
    /// Width of the preview to record on the next submit. `0` records nothing.
    preview_width: u32,
    /// The second target of the scene preview, made on its first draw.
    scene: Option<Box<ScenePreview>>,
    /// Width of the scene preview. `0` draws none.
    scene_width: u32,
}

/// The target the scene preview draws into, in the size of Program's, and its small copy.
#[derive(Debug)]
struct ScenePreview {
    size: (u32, u32),
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    copy: Option<PreviewCopy>,
}

const BLENDS: [BlendMode; 4] = [
    BlendMode::Normal,
    BlendMode::Add,
    BlendMode::Multiply,
    BlendMode::Screen,
];

impl Compositor {
    /// A compositor for frames of the output profile `logical` size.
    pub fn new(gpu: Gpu, logical: Size) -> Self {
        let device = &gpu.device;
        let target = Target::new(device, logical);

        let shapes = Uniforms::new(device, "shape", size_of::<ShapeUniform>());
        let shader = device.create_shader_module(wgpu::include_wgsl!("shape.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shape"),
            bind_group_layouts: &[Some(&shapes.layout)],
            immediate_size: 0,
        });
        let shape_pipelines = BLENDS.map(|blend| pipeline(device, &layout, &shader, blend, "shape"));

        let pictures = Uniforms::new(device, "picture", size_of::<PictureUniform>());
        let texture_layout = TextureLayout::new(device);
        let shader = device.create_shader_module(wgpu::include_wgsl!("quad.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("picture"),
            bind_group_layouts: &[Some(&pictures.layout), Some(&texture_layout.bind_layout)],
            immediate_size: 0,
        });
        let picture_pipelines = BLENDS.map(|blend| pipeline(device, &layout, &shader, blend, "picture"));
        let max_side = device.limits().max_texture_dimension_2d;
        let textures = Textures::new(max_side);
        let text = TextLayer::new(device, &gpu.queue, &texture_layout, max_side);
        let effects = Box::new(EffectLayers::new(device, &gpu.queue, &texture_layout, BLENDS, max_side));
        let backdrops = Box::new(Backdrops::new(device, &texture_layout));
        let scale = Box::new(ScalePipeline::new(device));
        let fade = Box::new(FadeLayer::new(device));

        Self {
            gpu,
            target,
            shapes,
            pictures,
            shape_pipelines,
            picture_pipelines,
            texture_layout,
            textures,
            live: Box::default(),
            tick_hint: None,
            browser_engine: BrowserEngineSlot::default(),
            tick_plan: None,
            drawn_ns: 0,
            text,
            effects,
            backdrops,
            scale,
            fade,
            preview: None,
            preview_width: 0,
            scene: None,
            scene_width: 0,
        }
    }

    /// Whether the device still works.
    pub fn health(&self) -> &DeviceHealth {
        &self.gpu.health
    }

    /// Loses the device on purpose, for tests.
    pub fn loss_trigger(&self) -> DeviceLossTrigger {
        self.gpu.loss_trigger()
    }

    /// Why the device cannot be used any more, or `None`: lost as wgpu says, or removed as
    /// Direct3D 12 says. The removal check catches a driver reset before wgpu notices it.
    pub(crate) fn device_problem(&self) -> Option<String> {
        self.gpu
            .health
            .lost()
            .or_else(|| crate::shared_texture::removed_reason(&self.gpu.device))
    }

    /// Gives up this compositor after its device was lost. Frees the shared texture slots without
    /// waiting on the dead device and returns the live subscriptions, so the sessions keep their
    /// consumers until a new compositor takes over (D6, D12).
    pub(crate) fn abandon(mut self) -> Vec<bridge_platform::Subscription> {
        self.live.abandon()
    }

    /// The preview recorded on the next [`submit`](Self::submit), in output pixels of width.
    /// `0` records none. Height keeps the frame's aspect.
    pub fn request_preview(&mut self, width: u32) {
        self.preview_width = width;
    }

    /// The preview copy that has come back, if it was ready. Does not wait.
    pub fn take_preview(&mut self) -> Option<Frame> {
        self.preview.as_mut()?.take()
    }

    /// The width of the scene preview drawn by [`Self::draw_scene_preview`], in output pixels.
    /// `0` draws none and frees its target.
    pub fn request_scene_preview(&mut self, width: u32) {
        self.scene_width = width;
        if width == 0 {
            self.scene = None;
        }
    }

    /// Whether the last scene preview is still on its way back from the GPU.
    pub(crate) fn scene_preview_busy(&self) -> bool {
        self.scene
            .as_deref()
            .and_then(|scene| scene.copy.as_ref())
            .and_then(|copy| copy.pending.as_ref())
            .is_some_and(|pending| pending.mapped.get().is_none())
    }

    /// Draws `list` as frame `seq` of the scene preview, in a submission of its own, and starts
    /// its readback without waiting. `false` when none was asked for, or the one before has not
    /// been taken yet.
    ///
    /// Call it after [`Self::submit_mixed`] of the same tick: the uniform blocks written here go
    /// to the next submission, which must not be Program's.
    pub fn draw_scene_preview(&mut self, list: &DrawList<'_>, seq: u64) -> bool {
        if self.scene_width == 0 {
            return false;
        }
        let waiting = self
            .scene
            .as_deref()
            .and_then(|scene| scene.copy.as_ref())
            .is_some_and(|copy| copy.pending.is_some());
        if waiting {
            return false;
        }
        let size = (self.target.width, self.target.height);
        let mut scene = match self.scene.take() {
            Some(scene) if scene.size == size => scene,
            _ => Box::new(ScenePreview::new(&self.gpu.device, size)),
        };
        let (width, height) = preview_size(size.0, size.1, self.scene_width);
        ensure_copy(
            &mut scene.copy,
            &self.gpu.device,
            &self.scale,
            &scene.texture,
            size,
            (width, height),
        );

        let mut encoder = self.draw_into(list, &scene.texture, &scene.view);
        if let Some(copy) = &scene.copy {
            copy.record(&self.scale, &mut encoder);
        }
        self.gpu.queue.submit([encoder.finish()]);
        // Program gave the shared textures back after its own submission; so does this one.
        self.live.finish_preview(
            list.items
                .iter()
                .filter(|item| item.live)
                .filter_map(|item| item.element.source_id()),
        );
        if let Some(copy) = &mut scene.copy {
            copy.map(seq, self.drawn_ns);
        }
        self.scene = Some(scene);
        true
    }

    /// The scene preview that has come back, if it was ready. Does not wait.
    pub fn take_scene_preview(&mut self) -> Option<Frame> {
        self.scene.as_deref_mut()?.copy.as_mut()?.take()
    }

    /// The adapter in use.
    pub fn info(&self) -> &RendererInfo {
        self.gpu.info()
    }

    /// Pixel size of every frame.
    pub fn size(&self) -> (u32, u32) {
        (self.target.width, self.target.height)
    }

    /// The output profile size the compositor draws for.
    pub fn logical(&self) -> Size {
        self.target.logical
    }

    /// Draws for a new output profile size. Frames in flight are dropped.
    pub fn resize(&mut self, logical: Size) {
        if logical != self.target.logical {
            self.target = Target::new(&self.gpu.device, logical);
            self.fade.clear();
            self.scene = None;
        }
    }

    /// Reads pictures from `assets`.
    pub fn set_assets(&mut self, assets: AssetDir) {
        self.textures.set_assets(assets);
    }

    /// Uploads decoded pictures and drops ones unused since `revision - 2`. Once per frame.
    pub fn update_textures(&mut self, revision: u64) {
        self.textures
            .update(&self.gpu.device, &self.gpu.queue, &self.texture_layout, revision);
        self.text.begin_frame(revision);
        self.effects.begin_frame(revision);
        self.backdrops.begin_frame(revision);
    }

    /// What capture needs to keep frames on the GPU. `None` when this renderer is not on
    /// Direct3D 12, or the sharing could not be set up.
    pub fn gpu_share(&mut self) -> Option<Arc<bridge_platform::GpuShare>> {
        self.live.enable_gpu(&self.gpu.device, &self.gpu.queue)
    }

    /// Tells the renderer where to read whether a browser engine exists. Until there is one, browser
    /// sources are reported as unsupported and open no session. A renderer rebuilt after a GPU loss must
    /// be told again.
    pub fn set_browser_engine(&mut self, engine: BrowserEngineSlot) {
        self.browser_engine = engine;
    }

    /// Draws screens from the sessions `manager` shares.
    pub fn set_sources(&mut self, manager: Arc<bridge_platform::SourceManager>) {
        self.live.set_manager(manager);
    }

    /// Follows the live sources of `scene`: subscribes to new ones, releases the ones that left,
    /// and uploads each one's newest frame. Once per frame, before the layout.
    pub fn update_live(&mut self, project: &Project, scene: Option<&Scene>) {
        self.update_live_with_preview(project, scene, None, false);
    }

    /// [`Self::update_live`] that also follows the sources only the scene preview shows. They are
    /// subscribed all the time, and uploaded only when `upload_preview` says that the preview
    /// draws in this tick.
    pub fn update_live_with_preview(
        &mut self,
        project: &Project,
        scene: Option<&Scene>,
        preview: Option<&Scene>,
        upload_preview: bool,
    ) {
        let (wanted, preview_only) =
            live::wanted_with_preview(project, scene, preview, self.browser_engine.get().copied());
        self.live.update(
            &self.gpu.device,
            &self.gpu.queue,
            &self.texture_layout,
            &wanted,
            &preview_only,
            upload_preview,
        );
        self.drawn_ns = MediaClock::now_ns();
        if let Some(hint) = &self.tick_hint {
            // Without a plan the draw time is all there is, and no period.
            let (planned, period) = self.tick_plan.take().unwrap_or((self.drawn_ns, 0));
            hint.publish(planned.max(1), period);
        }
    }

    /// Lets go of the live sources `scene` no longer shows, like [`Compositor::update_live`] but
    /// without subscribing to anything or uploading. A sleeping renderer calls it so the sessions
    /// of an old document can close.
    pub fn prune_live(&mut self, project: &Project, scene: Option<&Scene>) {
        self.prune_live_with_preview(project, scene, None);
    }

    /// [`Self::prune_live`] that keeps what the scene preview shows.
    pub(crate) fn prune_live_with_preview(
        &mut self,
        project: &Project,
        scene: Option<&Scene>,
        preview: Option<&Scene>,
    ) {
        let (wanted, _) = live::wanted_with_preview(project, scene, preview, self.browser_engine.get().copied());
        self.live.retain_wanted(&wanted);
    }

    /// Says when the tick drawn next was due and how long a tick is. The next `update_live` hands it
    /// to the video decoders instead of the time the draw began, so a slow draw does not move their
    /// phase.
    pub fn plan_tick(&mut self, planned_ns: u64, period_ns: u64) {
        self.tick_plan = Some((planned_ns, period_ns));
    }

    /// Writes the media clock time of every tick into `hint`, so video decoders publish their
    /// frames between two ticks.
    pub fn set_tick_hint(&mut self, hint: Arc<TickHint>) {
        self.tick_hint = Some(hint);
    }

    /// The live sources the Program scene shows, with their sessions.
    pub fn live_sources(&self) -> Vec<(SourceId, bridge_platform::LiveSource)> {
        self.live.live_sources()
    }

    /// What the live source `source` is doing.
    pub(crate) fn live_report(&self, source: &SourceId) -> Option<LiveReport> {
        self.live.report(source)
    }

    /// The state of `asset`'s picture. Starts decoding it when it is new.
    pub fn texture_status(&mut self, asset: &Asset) -> TextureStatus {
        self.textures.status(asset)
    }

    /// Whether `asset`'s picture is uploaded.
    pub(crate) fn texture_status_ready(&mut self, asset: Option<&Asset>) -> bool {
        asset.is_some_and(|asset| self.textures.status(asset) == TextureStatus::Ready)
    }

    /// The state of `asset` as the `.cube` table of a `lut`. Starts reading it when it is new.
    pub fn lut_status(&mut self, asset: &Asset) -> TextureStatus {
        self.textures.lut_status(asset)
    }

    /// Whether a picture or a table is still loading.
    pub fn textures_loading(&self) -> bool {
        self.textures.loading()
    }

    /// Sizes for [`layout`](crate::layout()): decoded pictures first, then the document's metadata.
    pub fn media_sizes(&self) -> impl MediaSizes + '_ {
        TextureSizes {
            textures: &self.textures,
            live: &self.live,
        }
    }

    /// Draws `list` and waits for its pixels.
    pub fn render(&mut self, list: &DrawList<'_>) -> Result<Frame, RenderError> {
        let submitted = self.submit(list, 0)?.pop();
        self.flush()?
            .or(submitted)
            .ok_or_else(|| RenderError::Readback("no frame came back".to_owned()))
    }

    /// Draws `list` as frame `seq` and starts its readback without waiting for it.
    ///
    /// Returns every frame that has come back meanwhile, oldest first: on a fast GPU often none
    /// in one call and two in the next. Waits only when all [`RING`] buffers are still in flight.
    pub fn submit(&mut self, list: &DrawList<'_>, seq: u64) -> Result<Vec<Frame>, RenderError> {
        self.submit_mixed(list, seq, Mix::None)
    }

    /// [`Self::submit`] with the held picture of a fade mixed into the frame. The preview shows
    /// the mix too. A [`Mix::Held`] without a held picture of this size draws a plain frame.
    pub fn submit_mixed(&mut self, list: &DrawList<'_>, seq: u64, mix: Mix) -> Result<Vec<Frame>, RenderError> {
        let index = self.target.next;
        self.target.next = (index + 1) % RING;
        let mut frames = Vec::new();
        if let Some(pending) = &self.target.slots[index].pending {
            self.wait(&pending.submission)?;
            frames = self.collect()?;
        }

        if let Mix::Capture { .. } = mix {
            // The target still holds the frame before this one.
            self.fade.capture(
                &self.gpu.device,
                &self.gpu.queue,
                &self.target.texture,
                self.target.width,
                self.target.height,
            );
        }
        let mut encoder = self.draw(list);
        if let Mix::Capture { held } | Mix::Held { held } = mix {
            self.fade.mix(
                &mut encoder,
                &self.target.view,
                self.target.width,
                self.target.height,
                held,
            );
        }
        let preview_seq = self.record_preview(&mut encoder, seq);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.target.slots[index].buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.target.padded_row),
                    rows_per_image: Some(self.target.height),
                },
            },
            wgpu::Extent3d {
                width: self.target.width,
                height: self.target.height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self.gpu.queue.submit([encoder.finish()]);
        self.live.finish_tick();
        let mapped = Arc::new(OnceLock::new());
        let done = Arc::clone(&mapped);
        self.target.slots[index]
            .buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = done.set(result);
            });
        self.target.slots[index].pending = Some(Pending {
            seq,
            drawn_ns: self.drawn_ns,
            submission,
            mapped,
        });

        self.map_preview(preview_seq, self.drawn_ns);
        self.gpu
            .device
            .poll(wgpu::PollType::Poll)
            .map_err(|error| RenderError::Readback(error.to_string()))?;
        frames.extend(self.collect()?);
        frames.sort_by_key(|frame| (frame.drawn_ns, frame.seq));
        Ok(frames)
    }

    /// Scales the frame into the preview target when one was requested and none is in flight.
    /// Returns the sequence to map after submit.
    fn record_preview(&mut self, encoder: &mut wgpu::CommandEncoder, seq: u64) -> Option<u64> {
        let wanted = self.preview_width;
        if wanted == 0 || self.preview.as_ref().is_some_and(|preview| preview.pending.is_some()) {
            return None;
        }
        let source_size = (self.target.width, self.target.height);
        ensure_copy(
            &mut self.preview,
            &self.gpu.device,
            &self.scale,
            &self.target.texture,
            source_size,
            preview_size(source_size.0, source_size.1, wanted),
        );
        self.preview.as_ref()?.record(&self.scale, encoder);
        Some(seq)
    }

    fn map_preview(&mut self, seq: Option<u64>, drawn_ns: u64) {
        if let (Some(seq), Some(preview)) = (seq, self.preview.as_mut()) {
            preview.map(seq, drawn_ns);
        }
    }

    /// Waits for every frame in flight and returns the newest.
    pub fn flush(&mut self) -> Result<Option<Frame>, RenderError> {
        self.gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| RenderError::Readback(error.to_string()))?;
        Ok(self.collect()?.pop())
    }

    fn wait(&self, submission: &wgpu::SubmissionIndex) -> Result<(), RenderError> {
        self.gpu
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission.clone()),
                timeout: None,
            })
            .map(|_| ())
            .map_err(|error| RenderError::Readback(error.to_string()))
    }

    /// Takes every slot whose map finished, oldest frame first.
    fn collect(&mut self) -> Result<Vec<Frame>, RenderError> {
        let mut ready: Vec<(u64, u64, usize)> = self
            .target
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let pending = slot.pending.as_ref()?;
                pending
                    .mapped
                    .get()
                    .is_some()
                    .then_some((pending.drawn_ns, pending.seq, index))
            })
            .collect();
        ready_order(&mut ready);
        ready.into_iter().map(|(_, _, index)| self.target.take(index)).collect()
    }

    /// Records the draw of `list` into the target.
    fn draw(&mut self, list: &DrawList<'_>) -> wgpu::CommandEncoder {
        let (texture, view) = (self.target.texture.clone(), self.target.view.clone());
        self.draw_into(list, &texture, &view)
    }

    /// Records the draw of `list` into `target`, a frame of the size of the target, and `view`,
    /// its view.
    fn draw_into(
        &mut self,
        list: &DrawList<'_>,
        target: &wgpu::Texture,
        view: &wgpu::TextureView,
    ) -> wgpu::CommandEncoder {
        self.effects.clear();
        self.backdrops.clear();
        let plan = self.plan(list);
        self.shapes.write(&self.gpu.device, &self.gpu.queue, &plan.shapes);
        self.pictures.write(&self.gpu.device, &self.gpu.queue, &plan.pictures);
        self.effects.upload(&self.gpu.device, &self.gpu.queue, &plan.composites);
        self.backdrops.upload(&self.gpu.device, &self.gpu.queue);
        self.encode(list, &plan, target, view)
    }

    /// The draws of `list` in order, with their uniform blocks. Pictures not ready are skipped.
    fn plan<'a>(&mut self, list: &DrawList<'a>) -> Plan<'a> {
        let logical = self.target.logical;
        let mut plan = Plan::default();

        if let Background::Image {
            asset: Some(asset),
            rect: Some(rect),
            ..
        } = &list.background
            && self.textures.get(asset).is_some()
        {
            let frame = Rect::from_size(logical);
            plan.draws.push(Draw::Picture {
                blend: 0,
                index: plan.pictures.len(),
                texture: asset,
            });
            plan.pictures.push(picture_uniform(
                Affine::IDENTITY,
                frame,
                *rect,
                Rect::new(0.0, 0.0, 1.0, 1.0),
                0.0,
                1.0,
                true,
                Mapping::frame(logical),
            ));
        }
        for item in &list.items {
            self.plan_item(item, &mut plan);
        }
        plan
    }

    /// Adds the draws of one element: straight into the frame, or through a layer when it has
    /// effects.
    fn plan_item<'a>(&mut self, item: &DrawItem<'a>, plan: &mut Plan<'a>) {
        let logical = self.target.logical;
        self.effects.warn_skipped(item.element);
        // A mask that is missing or still decoding hides the element: what it covers must not go
        // on air. Studio's preview draws the element unmasked meanwhile.
        let mask = match item.effects.mask {
            Some(mask) => {
                let ready = self.texture_status_ready(mask.asset);
                let (true, Some(asset)) = (ready, mask.asset) else {
                    return;
                };
                Some(asset)
            }
            None => None,
        };
        // A table that is missing, still loading or not a table leaves the element as it is
        // without the effect.
        let mut effects = item.effects;
        let lut = effects.lut.and_then(|lut| self.table(&item.element.id, lut.asset));
        if lut.is_none() {
            effects.lut = None;
        }
        // A box squeezed to nothing has no inside for a vignette, a feather or a mask.
        let place = if effects.needs_box() {
            let Some(inverse) = item.transform.inverse() else {
                return;
            };
            Some((inverse, item.size))
        } else {
            None
        };
        let frame = Mapping::frame(logical);
        let blend = blend_index(item.blend);
        // The frame under the box, whether the element has something to draw on it or not.
        if let Some(radius) = effects.backdrop_blur {
            let glass = Glass {
                transform: item.transform,
                size: item.size,
                corner_radius: item.corner_radius,
                opacity: item.opacity,
                radius,
            };
            let size = (self.target.width, self.target.height);
            if let Some(index) = self
                .backdrops
                .prepare(&self.gpu.device, &self.texture_layout, &glass, logical, size)
            {
                plan.draws.push(Draw::Backdrop { index });
            }
        }
        let Some((content, bounds)) = self.content(item) else {
            return;
        };
        if !effects.needs_layer() {
            if let Some(draw) = Self::emit(item, &content, blend, frame, plan) {
                plan.draws.push(draw);
            }
            return;
        }

        let corners = bounds.corners().map(|point| item.transform.apply(point));
        let Some(rect) = effects::layer_rect(corners, effects.edge_reach(), effects.padding(), logical) else {
            return;
        };
        let placed = layers::Placed {
            rect,
            frame: logical,
            place,
            effects: &effects,
            table: lut.map(|(_, table)| table),
            opacity: item.opacity,
        };
        let Some(composite) = self.effects.prepare(
            &self.gpu.device,
            &self.texture_layout,
            &item.element.id,
            &placed,
            &mut plan.composites,
        ) else {
            // Too large for the GPU: the effects go, but a masked element stays hidden.
            if mask.is_none()
                && let Some(draw) = Self::emit(item, &content, blend, frame, plan)
            {
                plan.draws.push(draw);
            }
            return;
        };
        // Inside the layer the element draws normally and opaque; its opacity and blend mode
        // apply to the whole layer at the end.
        let mut opaque = item.clone();
        opaque.opacity = 1.0;
        let Some(draw) = Self::emit(&opaque, &content, 0, Mapping::layer(rect), plan) else {
            return;
        };
        plan.layers.push(LayerJob {
            element: &item.element.id,
            content: draw,
            mask,
            lut: lut.map(|(asset, _)| asset),
        });
        plan.draws.push(Draw::Layer {
            blend,
            index: composite,
            element: &item.element.id,
            mask,
        });
    }

    /// The loaded table of a `lut` effect. Starts reading it when it is new, and says once per
    /// element why there is none, unless it is only still loading.
    fn table<'a>(&mut self, element: &ElementId, asset: Option<&'a Asset>) -> Option<(&'a Asset, LutTable)> {
        let Some(asset) = asset else {
            self.effects.warn_lut(element, "the project has no such asset");
            return None;
        };
        let why = match self.textures.lut_status(asset) {
            TextureStatus::Ready => return Some((asset, self.textures.lut(asset)?.table)),
            TextureStatus::Loading => return None,
            TextureStatus::Missing => "the file is not in the Bridge cache".to_owned(),
            TextureStatus::Unsupported => "the asset is not a stored file".to_owned(),
            TextureStatus::Failed(error) => format!("not a 3D LUT: {error}"),
        };
        self.effects.warn_lut(element, &why);
        None
    }

    /// What `item` draws and the box-local rectangle it covers. `None` when it draws nothing yet.
    fn content<'a>(&mut self, item: &DrawItem<'a>) -> Option<(Content<'a>, Rect)> {
        let element: &'a bridge_project::SceneElement = item.element;
        // The part of the fitted content inside the box.
        let fitted = || {
            let content = item.content?;
            let left = content.rect.x.max(0.0);
            let top = content.rect.y.max(0.0);
            let right = (content.rect.x + content.rect.width).min(item.size.width);
            let bottom = (content.rect.y + content.rect.height).min(item.size.height);
            (right > left && bottom > top).then(|| Rect::new(left, top, right - left, bottom - top))
        };
        match &element.kind {
            ElementKind::Shape(shape) => {
                let half = if shape.settings.stroke_color.is_some() {
                    shape.settings.stroke_width.max(0.0) / 2.0
                } else {
                    0.0
                };
                let bounds = Rect::new(
                    -half,
                    -half,
                    item.size.width + 2.0 * half,
                    item.size.height + 2.0 * half,
                );
                Some((Content::Shape(&shape.settings), bounds))
            }
            ElementKind::Image(image) => self.picture(item, image.settings.smoothing, fitted()?),
            ElementKind::Animation(animation) if item.live => self.live_content(&animation.source_id, false, fitted()?),
            // Not a video: the first frame, smoothed, as Studio's `drawStill`.
            ElementKind::Animation(_) => self.picture(item, true, fitted()?),
            ElementKind::Screen(screen) => self.live_content(&screen.source_id, false, fitted()?),
            ElementKind::Camera(camera) => self.live_content(&camera.source_id, camera.settings.mirror, fitted()?),
            ElementKind::Video(video) => self.live_content(&video.source_id, false, fitted()?),
            ElementKind::Browser(browser) => self.live_content(&browser.source_id, false, fitted()?),
            ElementKind::Text(text) => {
                let placed = self.text.place(
                    &self.gpu.device,
                    &self.gpu.queue,
                    &self.texture_layout,
                    &element.id,
                    &text.settings,
                    item.size,
                )?;
                let bounds = Rect::new(placed.origin.0, placed.origin.1, placed.size.0, placed.size.1);
                Some((Content::Text(placed), bounds))
            }
            _ => None,
        }
    }

    /// The decoded picture of `item`'s asset, when it is uploaded.
    fn picture<'a>(&mut self, item: &DrawItem<'a>, smoothing: bool, bounds: Rect) -> Option<(Content<'a>, Rect)> {
        let texture = item.asset?;
        self.textures.get(texture)?;
        Some((Content::Picture { texture, smoothing }, bounds))
    }

    /// The newest frame of a live source, when it has one.
    fn live_content<'a>(&self, source: &'a SourceId, mirror: bool, bounds: Rect) -> Option<(Content<'a>, Rect)> {
        self.live.bind_group(source)?;
        Some((Content::Live { source, mirror }, bounds))
    }

    /// The draw of `content` on a target showing `mapping`, with its uniform block.
    fn emit<'a>(
        item: &DrawItem<'a>,
        content: &Content<'a>,
        blend: usize,
        mapping: Mapping,
        plan: &mut Plan<'a>,
    ) -> Option<Draw<'a>> {
        match content {
            Content::Shape(settings) => {
                let uniform = shape_uniform(item, settings, mapping)?;
                plan.shapes.push(uniform);
                Some(Draw::Shape {
                    blend,
                    index: plan.shapes.len() - 1,
                })
            }
            Content::Picture { texture, smoothing } => {
                let fit = item.content?;
                plan.pictures.push(picture_uniform(
                    item.transform,
                    Rect::from_size(item.size),
                    fit.rect,
                    fit.uv,
                    item.corner_radius,
                    item.opacity,
                    *smoothing,
                    mapping,
                ));
                Some(Draw::Picture {
                    blend,
                    index: plan.pictures.len() - 1,
                    texture,
                })
            }
            Content::Live { source, mirror } => {
                let fit = item.content?;
                plan.pictures.push(picture_uniform(
                    item.transform,
                    Rect::from_size(item.size),
                    fit.rect,
                    // A mirrored picture reads its columns from right to left.
                    if *mirror {
                        Rect::new(fit.uv.x + fit.uv.width, fit.uv.y, -fit.uv.width, fit.uv.height)
                    } else {
                        fit.uv
                    },
                    item.corner_radius,
                    item.opacity,
                    true,
                    mapping,
                ));
                Some(Draw::Live {
                    blend,
                    index: plan.pictures.len() - 1,
                    source,
                })
            }
            Content::Text(placed) => {
                let area = Rect::new(0.0, 0.0, placed.size.0, placed.size.1);
                plan.pictures.push(picture_uniform(
                    item.transform
                        .then_after(Affine::translate(placed.origin.0, placed.origin.1)),
                    area,
                    area,
                    Rect::new(0.0, 0.0, 1.0, 1.0),
                    0.0,
                    item.opacity,
                    true,
                    mapping,
                ));
                Some(Draw::Text {
                    blend,
                    index: plan.pictures.len() - 1,
                    element: &item.element.id,
                })
            }
        }
    }

    /// Records the passes of `plan`, the frame's into `target`.
    fn encode(
        &mut self,
        list: &DrawList<'_>,
        plan: &Plan<'_>,
        target: &wgpu::Texture,
        view: &wgpu::TextureView,
    ) -> wgpu::CommandEncoder {
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("program") });
        for layer in &plan.layers {
            let Some(view) = self.effects.content_view(layer.element).cloned() else {
                continue;
            };
            {
                let mut pass = effects::begin_pass(&mut encoder, &view, "layer");
                self.encode_draw(&mut pass, &layer.content);
            }
            let mask = layer.mask.and_then(|asset| self.textures.get(asset));
            let mask = mask.map(|texture| texture.bind_group.clone());
            let lut = layer.lut.and_then(|asset| self.textures.lut(asset));
            self.effects.record(
                &mut encoder,
                layer.element,
                mask.as_ref(),
                lut.map(|lut| &lut.bind_group),
            );
        }
        // One pass over the frame, unless a backdrop has to read what is there so far: it ends
        // the pass, and the next one starts with the blurred copy.
        let mut draws = plan.draws.iter();
        let mut load = wgpu::LoadOp::Clear(clear_color(&list.background));
        let mut blurred = None;
        loop {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("program"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(index) = blurred {
                self.backdrops.draw(&mut pass, index);
            }
            let next = draws.by_ref().find_map(|draw| match draw {
                Draw::Backdrop { index } => Some(*index),
                draw => {
                    self.encode_draw(&mut pass, draw);
                    None
                }
            });
            drop(pass);
            let Some(index) = next else {
                break;
            };
            self.backdrops.record_blur(&mut encoder, index, target);
            blurred = Some(index);
            load = wgpu::LoadOp::Load;
        }
        encoder
    }

    fn encode_draw(&mut self, pass: &mut wgpu::RenderPass<'_>, draw: &Draw<'_>) {
        match draw {
            // Not a draw of its own: `encode` splits the frame pass there.
            Draw::Backdrop { .. } => return,
            Draw::Shape { blend, index } => {
                pass.set_pipeline(&self.shape_pipelines[*blend]);
                pass.set_bind_group(0, &self.shapes.bind_group, &[self.shapes.offset(*index)]);
            }
            Draw::Picture { blend, index, texture } => {
                let Some(texture) = self.textures.get(texture) else {
                    return;
                };
                pass.set_pipeline(&self.picture_pipelines[*blend]);
                pass.set_bind_group(0, &self.pictures.bind_group, &[self.pictures.offset(*index)]);
                pass.set_bind_group(1, &texture.bind_group, &[]);
            }
            Draw::Live { blend, index, source } => {
                let Some(bind_group) = self.live.bind_group(source) else {
                    return;
                };
                pass.set_pipeline(&self.picture_pipelines[*blend]);
                pass.set_bind_group(0, &self.pictures.bind_group, &[self.pictures.offset(*index)]);
                pass.set_bind_group(1, bind_group, &[]);
            }
            Draw::Text { blend, index, element } => {
                let Some(texture) = self.text.bind_group(element) else {
                    return;
                };
                pass.set_pipeline(&self.picture_pipelines[*blend]);
                pass.set_bind_group(0, &self.pictures.bind_group, &[self.pictures.offset(*index)]);
                pass.set_bind_group(1, texture, &[]);
            }
            Draw::Layer {
                blend,
                index,
                element,
                mask,
            } => {
                let mask = match mask {
                    Some(asset) => match self.textures.get(asset) {
                        Some(texture) => Some(&texture.bind_group),
                        // Never unmasked.
                        None => return,
                    },
                    None => None,
                };
                if !self.effects.bind_composite(pass, element, *blend, *index, mask) {
                    return;
                }
            }
        }
        pass.draw(0..6, 0..1);
    }
}

/// Picture sizes from the decoded textures, else from the document.
struct TextureSizes<'t> {
    textures: &'t Textures,
    live: &'t LiveTextures,
}

impl MediaSizes for TextureSizes<'_> {
    fn element(&self, project: &Project, element: &SceneElement) -> Option<Size> {
        if shows_live(project, element) {
            // The size of the newest frame. Until the first one arrives the element is empty.
            return self.live.size(element.source_id()?);
        }
        let asset = element_asset(project, element)?;
        self.textures
            .size(asset)
            .or_else(|| MetadataSizes.asset(project, &asset.id))
    }

    fn asset(&self, project: &Project, asset: &AssetId) -> Option<Size> {
        project
            .asset(asset)
            .and_then(|entry| self.textures.size(entry))
            .or_else(|| MetadataSizes.asset(project, asset))
    }
}

/// Box pixels to clip space of a target showing `mapping`, for `transform`, as `row0` and `row1`.
#[expect(clippy::cast_possible_truncation, reason = "GPU math is f32")]
fn clip_rows(t: Affine, mapping: Mapping) -> ([f32; 4], [f32; 4]) {
    let (sx, sy) = (2.0 / mapping.size.width, 2.0 / mapping.size.height);
    let (tx, ty) = (t.tx - mapping.origin.0, t.ty - mapping.origin.1);
    (
        [(t.a * sx) as f32, (t.c * sx) as f32, (tx * sx - 1.0) as f32, 0.0],
        [(-t.b * sy) as f32, (-t.d * sy) as f32, (1.0 - ty * sy) as f32, 0.0],
    )
}

#[expect(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    reason = "one GPU block"
)]
fn picture_uniform(
    transform: Affine,
    frame: Rect,
    content: Rect,
    uv: Rect,
    corner_radius: f64,
    opacity: f64,
    smoothing: bool,
    mapping: Mapping,
) -> PictureUniform {
    let (row0, row1) = clip_rows(transform, mapping);
    PictureUniform {
        row0,
        row1,
        size: [
            frame.width as f32,
            frame.height as f32,
            corner_radius.max(0.0) as f32,
            opacity.clamp(0.0, 1.0) as f32,
        ],
        content: [
            content.x as f32,
            content.y as f32,
            content.width as f32,
            content.height as f32,
        ],
        uv: [uv.x as f32, uv.y as f32, uv.width as f32, uv.height as f32],
        mode: [u32::from(smoothing), 0, 0, 0],
    }
}

fn uniform_buffer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    label: &str,
    block: u64,
    size: u64,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(block),
            }),
        }],
    });
    (buffer, bind_group)
}

/// Fixed-function blending on premultiplied colors, one pipeline per mode (ADR-011).
fn blend_state(blend: BlendMode) -> wgpu::BlendState {
    use wgpu::{BlendComponent, BlendFactor as F, BlendOperation};
    let component = |src_factor, dst_factor| BlendComponent {
        src_factor,
        dst_factor,
        operation: BlendOperation::Add,
    };
    let alpha = component(F::One, F::OneMinusSrcAlpha);
    let color = match blend {
        BlendMode::Normal | BlendMode::Unknown => component(F::One, F::OneMinusSrcAlpha),
        BlendMode::Add => component(F::One, F::One),
        BlendMode::Multiply => component(F::Dst, F::OneMinusSrcAlpha),
        BlendMode::Screen => component(F::One, F::OneMinusSrc),
    };
    wgpu::BlendState { color, alpha }
}

fn blend_index(blend: BlendMode) -> usize {
    match blend {
        BlendMode::Normal | BlendMode::Unknown => 0,
        BlendMode::Add => 1,
        BlendMode::Multiply => 2,
        BlendMode::Screen => 3,
    }
}

pub(crate) fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    blend: BlendMode,
    label: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: FORMAT,
                blend: Some(blend_state(blend)),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// What is under every element, over black: Program is always opaque.
fn clear_color(background: &Background<'_>) -> wgpu::Color {
    let color = match background {
        Background::Color(css) => color::parse(css).unwrap_or_else(|| {
            tracing::warn!(color = css, "background color does not parse, drawing black");
            Rgba::BLACK
        }),
        Background::None | Background::Image { .. } => Rgba::BLACK,
    };
    // Premultiplied color over opaque black: the color channels stay, alpha becomes 1.
    wgpu::Color {
        r: f64::from(color.r),
        g: f64::from(color.g),
        b: f64::from(color.b),
        a: 1.0,
    }
}

#[expect(clippy::cast_possible_truncation, reason = "GPU math is f32")]
fn shape_uniform(item: &DrawItem<'_>, settings: &ShapeSettings, mapping: Mapping) -> Option<ShapeUniform> {
    let opacity = item.opacity.clamp(0.0, 1.0) as f32;
    let fill_alpha = (settings.fill_opacity.clamp(0.0, 1.0) as f32) * opacity;
    let mut stop_colors = [[0.0; 4]; MAX_STOPS];
    let mut stop_offsets = [[0.0; 4]; 2];
    let mut stop_count = 0;
    let mut gradient = [0.0; 4];

    let fill_mode = match &settings.gradient {
        Some(fill) if !fill.stops.is_empty() => {
            let mut stops: Vec<_> = fill.stops.iter().collect();
            stops.sort_by(|left, right| left.offset.total_cmp(&right.offset));
            if stops.len() > MAX_STOPS {
                tracing::warn!(element = %item.element.id, stops = stops.len(), "gradient has more stops than Program Output draws");
                stops.truncate(MAX_STOPS);
            }
            for (index, stop) in stops.iter().enumerate() {
                stop_colors[index] = color::parse(&stop.color).unwrap_or(Rgba::TRANSPARENT).to_array();
                stop_offsets[index / 4][index % 4] = stop.offset.clamp(0.0, 1.0) as f32;
            }
            stop_count = stops.len() as u32;
            if fill.kind == GradientKind::Radial {
                3
            } else {
                // Studio's `linearGradientPoints`: 0° runs left to right, angles grow clockwise.
                let (sin, cos) = fill.angle.to_radians().sin_cos();
                let (width, height) = (item.size.width, item.size.height);
                gradient = [
                    ((0.5 - cos / 2.0) * width) as f32,
                    ((0.5 - sin / 2.0) * height) as f32,
                    ((0.5 + cos / 2.0) * width) as f32,
                    ((0.5 + sin / 2.0) * height) as f32,
                ];
                2
            }
        }
        _ => u32::from(settings.fill_color.is_some()),
    };
    let fill = settings
        .fill_color
        .as_deref()
        .and_then(color::parse)
        .unwrap_or(Rgba::TRANSPARENT)
        .with_opacity(fill_alpha);
    let stroke_width = if settings.stroke_color.is_some() {
        settings.stroke_width.max(0.0)
    } else {
        0.0
    };
    let stroke = settings
        .stroke_color
        .as_deref()
        .and_then(color::parse)
        .unwrap_or(Rgba::TRANSPARENT)
        .with_opacity(opacity);
    if fill_mode == 0 && stroke_width <= 0.0 {
        return None;
    }

    let kind = match settings.shape_type {
        ShapeType::Ellipse => 1,
        ShapeType::Triangle => 2,
        ShapeType::Rectangle | ShapeType::Unknown => 0,
    };
    let (row0, row1) = clip_rows(item.transform, mapping);
    Some(ShapeUniform {
        row0,
        row1,
        size: [
            item.size.width as f32,
            item.size.height as f32,
            settings.corner_radius.max(0.0) as f32,
            stroke_width as f32,
        ],
        mode: [kind, fill_mode, stop_count, 0],
        fill: fill.to_array(),
        stroke: stroke.to_array(),
        gradient,
        alpha: [fill_alpha, opacity, 0.0, 0.0],
        stop_colors,
        stop_offsets,
    })
}

#[derive(Debug)]
struct ScalePipeline {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

impl ScalePipeline {
    fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("preview"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("preview"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("scale.wgsl"));
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("preview"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("preview"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            layout,
            pipeline,
            sampler,
        }
    }
}

#[derive(Debug)]
struct PreviewCopy {
    width: u32,
    height: u32,
    source_size: (u32, u32),
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    source: wgpu::BindGroup,
    buffer: wgpu::Buffer,
    padded_row: u32,
    pending: Option<PreviewPending>,
}

#[derive(Debug)]
struct PreviewPending {
    seq: u64,
    drawn_ns: u64,
    mapped: Arc<OnceLock<Result<(), wgpu::BufferAsyncError>>>,
}

impl ScenePreview {
    fn new(device: &wgpu::Device, size: (u32, u32)) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene-preview-target"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            size,
            texture,
            view,
            copy: None,
        }
    }
}

/// Makes `copy` a scaled copy of `source` in `size`, keeping the one that is there when it fits.
fn ensure_copy(
    copy: &mut Option<PreviewCopy>,
    device: &wgpu::Device,
    scale: &ScalePipeline,
    source: &wgpu::Texture,
    source_size: (u32, u32),
    (width, height): (u32, u32),
) {
    let fits = copy
        .as_ref()
        .is_some_and(|copy| copy.source_size == source_size && (copy.width, copy.height) == (width, height));
    if fits {
        return;
    }
    if let Some(copy) = copy
        && let Some(pending) = copy.pending.take()
        && pending.mapped.get().is_some()
    {
        copy.buffer.unmap();
    }
    *copy = Some(PreviewCopy::new(device, scale, source, source_size, (width, height)));
}

impl PreviewCopy {
    fn new(
        device: &wgpu::Device,
        scale: &ScalePipeline,
        source_texture: &wgpu::Texture,
        source_size: (u32, u32),
        (width, height): (u32, u32),
    ) -> Self {
        let padded_row = (width * BYTES_PER_PIXEL).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("preview"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let source_view = source_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let source = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("preview-source"),
            layout: &scale.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&scale.sampler),
                },
            ],
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("preview-readback"),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            width,
            height,
            source_size,
            texture,
            view,
            source,
            buffer,
            padded_row,
            pending: None,
        }
    }

    /// Scales the source into the small texture and copies that into the buffer.
    fn record(&self, scale: &ScalePipeline, encoder: &mut wgpu::CommandEncoder) {
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("preview"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&scale.pipeline);
            pass.set_bind_group(0, &self.source, &[]);
            pass.draw(0..6, 0..1);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Starts mapping the buffer, after the submission that wrote it.
    fn map(&mut self, seq: u64, drawn_ns: u64) {
        let mapped = Arc::new(OnceLock::new());
        let done = Arc::clone(&mapped);
        self.buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let _ = done.set(result);
        });
        self.pending = Some(PreviewPending { seq, drawn_ns, mapped });
    }

    /// The copy that has come back, if it was ready. Does not wait.
    fn take(&mut self) -> Option<Frame> {
        self.pending.as_ref()?.mapped.get()?;
        let pending = self.pending.take()?;
        if !matches!(pending.mapped.get(), Some(Ok(()))) {
            return None;
        }
        let row = (self.width * BYTES_PER_PIXEL) as usize;
        let mut data = Vec::with_capacity(row * self.height as usize);
        {
            let mapped = self.buffer.slice(..).get_mapped_range().ok()?;
            for line in mapped.chunks(self.padded_row as usize) {
                data.extend_from_slice(&line[..row]);
            }
        }
        self.buffer.unmap();
        Some(Frame {
            seq: pending.seq,
            width: self.width,
            height: self.height,
            drawn_ns: pending.drawn_ns,
            data,
        })
    }
}

/// Preview pixel size: `width` across, the frame's aspect down, never larger than the frame.
fn preview_size(source_width: u32, source_height: u32, width: u32) -> (u32, u32) {
    let source_width = source_width.max(1);
    let width = width.clamp(1, source_width);
    let height = u32::try_from((u64::from(width) * u64::from(source_height)) / u64::from(source_width)).unwrap_or(1);
    (width, height.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_sides_are_even() {
        assert_eq!(frame_size(Size::new(1920.0, 1080.0)), (1920, 1080));
        assert_eq!(frame_size(Size::new(1081.0, 1349.6)), (1080, 1350));
        assert_eq!(frame_size(Size::new(0.0, 1.0)), (2, 2));
    }

    #[test]
    fn finished_frames_go_in_the_order_they_were_drawn() {
        // Frame 100 of the old clock is older than frame 0 of the new one.
        let mut ready = [(9, 0, 1), (5, 100, 0)];
        ready_order(&mut ready);
        assert_eq!(ready, [(5, 100, 0), (9, 0, 1)]);
        // Without a draw time the number decides.
        let mut ready = [(0, 8, 0), (0, 7, 2), (0, 9, 1)];
        ready_order(&mut ready);
        assert_eq!(ready, [(0, 7, 2), (0, 8, 0), (0, 9, 1)]);
    }

    #[test]
    fn uniform_matches_the_wgsl_block() {
        // 8 vec4 + 8 stop colors + 2 offset vec4.
        assert_eq!(size_of::<ShapeUniform>(), 18 * 16);
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;

    fn info(name: &str) -> (String, String) {
        (name.to_owned(), "dx12".to_owned())
    }

    #[test]
    fn an_adapter_is_picked_by_index_or_by_part_of_its_name() {
        let adapters = [info("NVIDIA GeForce RTX 3060"), info("Intel(R) UHD Graphics 770")];
        assert_eq!(pick_adapter(&adapters, "1"), Ok(1));
        assert_eq!(pick_adapter(&adapters, "intel"), Ok(1));
        assert_eq!(pick_adapter(&adapters, " RTX "), Ok(0));
    }

    #[test]
    fn an_unknown_adapter_lists_the_available_ones() {
        let adapters = [info("NVIDIA GeForce RTX 3060")];
        let error = pick_adapter(&adapters, "radeon").expect_err("no match");
        assert!(error.contains("0: NVIDIA GeForce RTX 3060"), "{error}");
        // An index past the end is not an index: it is looked up as a name.
        assert!(pick_adapter(&adapters, "7").is_err());
    }
}
