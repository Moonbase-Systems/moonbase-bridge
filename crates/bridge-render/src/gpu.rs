//! The GPU: adapter and device, the off-screen target, pipelines, and frame readback.
//!
//! No window and no surface. The target is `Rgba8Unorm`, not `Rgba8UnormSrgb`: Pixi blends
//! gamma-encoded values, and so does Program Output (ADR-011).

use std::num::NonZeroU64;
use std::sync::{Arc, OnceLock};

use bridge_contract::RendererInfo;
use bridge_project::{BlendMode, ElementKind, GradientKind, ShapeSettings, ShapeType};
use bytemuck::{Pod, Zeroable};

use crate::color::{self, Rgba};
use crate::geometry::Size;
use crate::layout::{Background, DrawItem, DrawList};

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

/// An adapter and its device.
#[derive(Debug)]
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: RendererInfo,
}

impl Gpu {
    /// Opens the preferred adapter: a hardware one, else the software fallback (WARP on
    /// Windows, lavapipe on Linux). `WGPU_BACKEND` overrides the backend, for tests.
    pub fn new() -> Result<Self, RenderError> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::from_env().unwrap_or(default_backends());
        let instance = wgpu::Instance::new(descriptor);

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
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
        .map_err(|error| RenderError::NoAdapter(error.to_string()))?;

        let adapter_info = adapter.get_info();
        let info = RendererInfo {
            adapter: adapter_info.name.clone(),
            backend: adapter_info.backend.to_str().to_owned(),
            software: adapter_info.device_type == wgpu::DeviceType::Cpu,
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
        Ok(Self { device, queue, info })
    }

    /// What `capabilities.renderer` reports.
    pub fn info(&self) -> &RendererInfo {
        &self.info
    }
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
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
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
            data,
        })
    }
}

/// Draws a [`DrawList`] into an off-screen target and reads it back.
#[derive(Debug)]
pub struct Compositor {
    gpu: Gpu,
    target: Target,
    uniforms: wgpu::Buffer,
    uniform_stride: u64,
    uniform_capacity: u64,
    bind_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    shape_pipelines: [wgpu::RenderPipeline; 4],
}

impl Compositor {
    /// A compositor for frames of the output profile `logical` size.
    pub fn new(gpu: Gpu, logical: Size) -> Self {
        let device = &gpu.device;
        let target = Target::new(device, logical);

        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let uniform_stride = (size_of::<ShapeUniform>() as u64).next_multiple_of(alignment);
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shape"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(size_of::<ShapeUniform>() as u64),
                },
                count: None,
            }],
        });
        let (uniforms, bind_group) = uniform_buffer(device, &bind_layout, uniform_stride, 64);

        let shader = device.create_shader_module(wgpu::include_wgsl!("shape.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shape"),
            bind_group_layouts: &[Some(&bind_layout)],
            immediate_size: 0,
        });
        let shape_pipelines = [
            BlendMode::Normal,
            BlendMode::Add,
            BlendMode::Multiply,
            BlendMode::Screen,
        ]
        .map(|blend| pipeline(device, &layout, &shader, blend));

        Self {
            gpu,
            target,
            uniforms,
            uniform_stride,
            uniform_capacity: 64,
            bind_layout,
            bind_group,
            shape_pipelines,
        }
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
        }
    }

    /// Draws `list` and waits for its pixels.
    pub fn render(&mut self, list: &DrawList<'_>) -> Result<Frame, RenderError> {
        let mut newest = self.submit(list, 0)?;
        if let Some(frame) = self.flush()? {
            newest = Some(frame);
        }
        newest.ok_or_else(|| RenderError::Readback("no frame came back".to_owned()))
    }

    /// Draws `list` as frame `seq` and starts its readback without waiting for it.
    ///
    /// Returns the newest frame that has come back meanwhile, if any. Waits only when all
    /// [`RING`] buffers are still in flight.
    pub fn submit(&mut self, list: &DrawList<'_>, seq: u64) -> Result<Option<Frame>, RenderError> {
        let index = self.target.next;
        self.target.next = (index + 1) % RING;
        let mut newest = None;
        if let Some(pending) = &self.target.slots[index].pending {
            self.wait(&pending.submission)?;
            newest = self.collect()?;
        }

        let mut encoder = self.draw(list);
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
            submission,
            mapped,
        });

        self.gpu
            .device
            .poll(wgpu::PollType::Poll)
            .map_err(|error| RenderError::Readback(error.to_string()))?;
        Ok(self.collect()?.or(newest))
    }

    /// Waits for every frame in flight and returns the newest.
    pub fn flush(&mut self) -> Result<Option<Frame>, RenderError> {
        self.gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| RenderError::Readback(error.to_string()))?;
        self.collect()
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

    /// Takes every slot whose map finished; keeps only the newest frame.
    fn collect(&mut self) -> Result<Option<Frame>, RenderError> {
        let mut ready: Vec<(u64, usize)> = self
            .target
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let pending = slot.pending.as_ref()?;
                pending.mapped.get().is_some().then_some((pending.seq, index))
            })
            .collect();
        ready.sort_unstable();
        let mut newest = None;
        for (_, index) in ready {
            newest = Some(self.target.take(index)?);
        }
        Ok(newest)
    }

    /// Records the draw of `list` into the target.
    fn draw(&mut self, list: &DrawList<'_>) -> wgpu::CommandEncoder {
        let logical = self.target.logical;
        let shapes: Vec<(usize, ShapeUniform)> = list
            .items
            .iter()
            .filter_map(|item| {
                let ElementKind::Shape(shape) = &item.element.kind else {
                    return None;
                };
                shape_uniform(item, &shape.settings, logical).map(|uniform| (blend_index(item.blend), uniform))
            })
            .collect();
        self.reserve(shapes.len() as u64);
        for (index, (_, uniform)) in shapes.iter().enumerate() {
            self.gpu.queue.write_buffer(
                &self.uniforms,
                index as u64 * self.uniform_stride,
                bytemuck::bytes_of(uniform),
            );
        }

        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("program") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("program"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color(&list.background)),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            for (index, (blend, _)) in shapes.iter().enumerate() {
                pass.set_pipeline(&self.shape_pipelines[*blend]);
                #[expect(clippy::cast_possible_truncation, reason = "offsets stay far below 4 GiB")]
                pass.set_bind_group(0, &self.bind_group, &[(index as u64 * self.uniform_stride) as u32]);
                pass.draw(0..6, 0..1);
            }
        }
        encoder
    }

    fn reserve(&mut self, count: u64) {
        if count <= self.uniform_capacity {
            return;
        }
        let capacity = count.next_power_of_two();
        let (uniforms, bind_group) = uniform_buffer(&self.gpu.device, &self.bind_layout, self.uniform_stride, capacity);
        self.uniforms = uniforms;
        self.bind_group = bind_group;
        self.uniform_capacity = capacity;
    }
}

fn uniform_buffer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    stride: u64,
    capacity: u64,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("shape-uniforms"),
        size: stride * capacity,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("shape"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<ShapeUniform>() as u64),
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

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    blend: BlendMode,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("shape"),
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
fn shape_uniform(item: &DrawItem<'_>, settings: &ShapeSettings, logical: Size) -> Option<ShapeUniform> {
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
    let t = item.transform;
    let (sx, sy) = (2.0 / logical.width, 2.0 / logical.height);
    Some(ShapeUniform {
        row0: [(t.a * sx) as f32, (t.c * sx) as f32, (t.tx * sx - 1.0) as f32, 0.0],
        row1: [(-t.b * sy) as f32, (-t.d * sy) as f32, (1.0 - t.ty * sy) as f32, 0.0],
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
    fn uniform_matches_the_wgsl_block() {
        // 8 vec4 + 8 stop colors + 2 offset vec4.
        assert_eq!(size_of::<ShapeUniform>(), 18 * 16);
    }
}
