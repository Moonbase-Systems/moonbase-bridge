//! Element effects: blur and alpha mask, as the Studio preview draws them.
//!
//! An element with a live effect is not drawn straight into the frame. It goes into its own
//! off-screen layer in output pixels, the layer is blurred, and the frame pass composites it as
//! one quad, multiplied by the mask, with the element's blend mode. The order is content, blur,
//! mask, as in Pixi.
//!
//! Blur is Pixi's `BlurFilter` with its defaults: four passes per axis of a 5-tap Gaussian, the
//! step halving each pass. It works on output axes, so the element's scale and rotation do not
//! change it. The mask is a picture stretched over the element box, and rotates with it. Pixi
//! reads its red channel times its alpha, and so does Bridge.

use std::collections::{HashMap, HashSet};

use bridge_contract::SourceId;
use bridge_project::{
    Asset, BlendMode, EffectKind, ElementEffect, ElementId, MaskMode, Project, SceneElement, SourceKind,
};
use bytemuck::{Pod, Zeroable};

use crate::geometry::{Affine, Size};
use crate::gpu::{FORMAT, Uniforms, pipeline};
use crate::textures::{KEEP_REVISIONS, TextureLayout};

/// The effect types Program Output draws, as `capabilities.effects` lists them.
pub const DRAWN_EFFECTS: &[&str] = &["blur", "mask"];

/// Passes per axis (Pixi's `quality`).
const PASSES: usize = 4;
/// Standard deviation of the whole blur per unit of strength: the square root of the kernel's
/// variance, 1.670026.
const SIGMA_PER_STRENGTH: f64 = 1.292_29;
/// Which channel of the mask counts: Pixi's default, red times alpha. `true` would take alpha.
const MASK_ALPHA_CHANNEL: bool = false;

/// The effects of an element that Program Output draws.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LiveEffects<'a> {
    /// Blur strength in output pixels, above zero.
    pub blur: Option<f64>,
    /// The mask over the element box.
    pub mask: Option<MaskRef<'a>>,
}

impl LiveEffects<'_> {
    /// Whether the element needs a layer of its own.
    pub fn any(&self) -> bool {
        self.blur.is_some() || self.mask.is_some()
    }
}

/// The picture that masks an element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskRef<'a> {
    /// The mask's source.
    pub source_id: &'a SourceId,
    /// The picture of an image source. `None` when the source is not one, or has no asset.
    pub asset: Option<&'a Asset>,
}

/// The first enabled blur and the first enabled straight alpha mask of `element`, as Studio's
/// preview applies them.
pub fn live_effects<'a>(project: &'a Project, element: &'a SceneElement) -> LiveEffects<'a> {
    let (blur, mask) = live_indices(&element.effects);
    LiveEffects {
        blur: blur.and_then(|index| match &element.effects[index].kind {
            EffectKind::Blur(blur) if blur.radius.is_finite() && blur.radius > 0.0 => Some(blur.radius),
            _ => None,
        }),
        mask: mask.and_then(|index| match &element.effects[index].kind {
            EffectKind::Mask(mask) => {
                let asset = project.source(&mask.source_id).and_then(|source| match &source.kind {
                    SourceKind::Image(image) => project.asset(&image.asset_id),
                    _ => None,
                });
                Some(MaskRef {
                    source_id: &mask.source_id,
                    asset,
                })
            }
            _ => None,
        }),
    }
}

/// Where the blur and the mask that count sit in `effects`.
fn live_indices(effects: &[ElementEffect]) -> (Option<usize>, Option<usize>) {
    let blur = effects
        .iter()
        .position(|effect| effect.enabled && matches!(effect.kind, EffectKind::Blur(_)));
    let mask = effects.iter().position(|effect| {
        effect.enabled
            && matches!(&effect.kind, EffectKind::Mask(mask) if mask.mode == MaskMode::Alpha && !mask.inverted)
    });
    (blur, mask)
}

/// The enabled effects Program Output does not draw, by type name.
fn skipped(element: &SceneElement) -> impl Iterator<Item = &str> {
    let (blur, mask) = live_indices(&element.effects);
    element
        .effects
        .iter()
        .enumerate()
        .filter(move |(index, effect)| effect.enabled && Some(*index) != blur && Some(*index) != mask)
        .map(|(_, effect)| type_name(&effect.kind))
}

/// The `type` string of an effect.
fn type_name(kind: &EffectKind) -> &str {
    match kind {
        EffectKind::ChromaKey(_) => "chroma-key",
        EffectKind::LumaKey(_) => "luma-key",
        EffectKind::ColorCorrection(_) => "color-correction",
        EffectKind::Sharpen(_) => "sharpen",
        EffectKind::Pixelate(_) => "pixelate",
        EffectKind::Blur(_) => "blur",
        EffectKind::Vignette(_) => "vignette",
        EffectKind::Feather(_) => "feather",
        EffectKind::Mask(_) => "mask",
        EffectKind::Shadow(_) => "shadow",
        EffectKind::Glow(_) => "glow",
        EffectKind::Outline(_) => "outline",
        EffectKind::Unknown { kind } => kind,
    }
}

/// The steps of a blur along one axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BlurKernel {
    /// Distance between taps in each pass, in pixels.
    pub(crate) passes: [f64; PASSES],
    /// How far Pixi lets the result spill beyond the content, in pixels.
    pub(crate) padding: u32,
}

impl BlurKernel {
    /// Pixi's `BlurFilter` of this strength. The passes' variances add up to the strength's.
    pub(crate) fn pixi(strength: f64) -> Self {
        let strength = if strength.is_finite() { strength.max(0.0) } else { 0.0 };
        // 1 + 1/4 + 1/16 + 1/64.
        let mut step = strength / 1.328_125_f64.sqrt();
        let passes = std::array::from_fn(|_| {
            let now = step;
            step *= 0.5;
            now
        });
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped")]
        let padding = (strength * 2.0).min(1_000_000.0) as u32;
        Self { passes, padding }
    }

    /// A blur close to a Gaussian of standard deviation `sigma`.
    pub(crate) fn gaussian(sigma: f64) -> Self {
        Self::pixi(sigma / SIGMA_PER_STRENGTH)
    }
}

/// A rectangle of whole output pixels. It may start outside the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// The layer of an element whose content has these corners, as Pixi sizes a filter: the bounds
/// of the content inside the frame, snapped outward, then grown by `pad`. `None` when nothing of
/// the content is inside the frame.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to the frame"
)]
pub(crate) fn layer_rect(corners: [(f64, f64); 4], pad: u32, frame: Size) -> Option<IRect> {
    let mut low = (f64::INFINITY, f64::INFINITY);
    let mut high = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (x, y) in corners {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        low = (low.0.min(x), low.1.min(y));
        high = (high.0.max(x), high.1.max(y));
    }
    // A hair inside, so rounding noise in a rotation does not add a row of pixels.
    let snap = 1e-6;
    let left = (low.0.max(0.0) + snap).floor();
    let top = (low.1.max(0.0) + snap).floor();
    let right = (high.0.min(frame.width) - snap).ceil();
    let bottom = (high.1.min(frame.height) - snap).ceil();
    if right <= left || bottom <= top {
        return None;
    }
    let pad = pad.min(1_000_000);
    Some(IRect {
        x: left as i32 - pad.cast_signed(),
        y: top as i32 - pad.cast_signed(),
        width: (right - left) as u32 + 2 * pad,
        height: (bottom - top) as u32 + 2 * pad,
    })
}

/// A texture to draw into and to read from.
#[derive(Debug)]
pub(crate) struct Surface {
    pub(crate) view: wgpu::TextureView,
    pub(crate) bind_group: wgpu::BindGroup,
}

impl Surface {
    pub(crate) fn new(device: &wgpu::Device, textures: &TextureLayout, (width, height): (u32, u32)) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("layer"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = textures.bind(device, &view, "layer");
        Self { view, bind_group }
    }
}

/// Uniform block of `blur.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct BlurUniform {
    /// Distance between taps, in texture coordinates.
    step: [f32; 4],
    /// Lowest and highest texture coordinate a tap may read.
    clamp: [f32; 4],
}

/// Blurs a texture with passes of `blur.wgsl`. Each pass overwrites its target.
#[derive(Debug)]
pub(crate) struct BlurPipeline {
    uniforms: Uniforms,
    pipeline: wgpu::RenderPipeline,
    /// Blocks of the passes prepared for the next submit.
    blocks: Vec<BlurUniform>,
}

/// Passes of one blur: horizontal, then vertical.
const BLUR_PASSES: usize = 2 * PASSES;

impl BlurPipeline {
    pub(crate) fn new(device: &wgpu::Device, textures: &TextureLayout) -> Self {
        let uniforms = Uniforms::new(device, "blur", size_of::<BlurUniform>());
        let shader = device.create_shader_module(wgpu::include_wgsl!("blur.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blur"),
            bind_group_layouts: &[Some(uniforms.layout()), Some(&textures.bind_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("blur"),
            layout: Some(&layout),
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
            uniforms,
            pipeline,
            blocks: Vec::new(),
        }
    }

    /// Forgets the passes of the last submit.
    pub(crate) fn clear(&mut self) {
        self.blocks.clear();
    }

    /// Adds the passes of `kernel` for textures of `size`. Returns where they start.
    #[expect(clippy::cast_possible_truncation, reason = "GPU math is f32")]
    pub(crate) fn prepare(&mut self, kernel: &BlurKernel, (width, height): (u32, u32)) -> usize {
        let start = self.blocks.len();
        let (texel_x, texel_y) = (1.0 / f64::from(width), 1.0 / f64::from(height));
        let clamp = [
            (texel_x / 2.0) as f32,
            (texel_y / 2.0) as f32,
            (1.0 - texel_x / 2.0) as f32,
            (1.0 - texel_y / 2.0) as f32,
        ];
        for step in kernel.passes {
            self.blocks.push(BlurUniform {
                step: [(step * texel_x) as f32, 0.0, 0.0, 0.0],
                clamp,
            });
        }
        for step in kernel.passes {
            self.blocks.push(BlurUniform {
                step: [0.0, (step * texel_y) as f32, 0.0, 0.0],
                clamp,
            });
        }
        start
    }

    /// Writes the prepared blocks, before the encoder that uses them is submitted.
    pub(crate) fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.uniforms.write(device, queue, &self.blocks);
    }

    /// Records the passes prepared at `start`: the first reads `source`, then they alternate
    /// between `targets`. The result is in `targets[1]`.
    pub(crate) fn record(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        start: usize,
        source: &wgpu::BindGroup,
        targets: [&Surface; 2],
    ) {
        let mut source = source;
        for pass_index in 0..BLUR_PASSES {
            let target = targets[pass_index % 2];
            let mut pass = begin_pass(encoder, &target.view, "blur");
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(
                0,
                self.uniforms.bind_group(),
                &[self.uniforms.offset(start + pass_index)],
            );
            pass.set_bind_group(1, source, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            source = &target.bind_group;
        }
    }
}

/// A render pass into `view`, cleared to transparent.
pub(crate) fn begin_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    label: &str,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

/// Uniform block of `composite.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct CompositeUniform {
    /// The layer in output pixels: x, y, width, height.
    rect: [f32; 4],
    /// Output width and height, mask on, mask channel is alpha.
    frame: [f32; 4],
    /// Output pixels to box pixels.
    row0: [f32; 4],
    row1: [f32; 4],
    /// Box width and height.
    boxed: [f32; 4],
}

/// The composite block of a layer at `rect` on a frame of `frame` size. `mask` maps output
/// pixels to the element box of `size`, when the element has a mask.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "GPU math is f32"
)]
pub(crate) fn composite_uniform(rect: IRect, frame: Size, mask: Option<(Affine, Size)>) -> CompositeUniform {
    let (inverse, size) = mask.unwrap_or((Affine::IDENTITY, Size::new(1.0, 1.0)));
    CompositeUniform {
        rect: [rect.x as f32, rect.y as f32, rect.width as f32, rect.height as f32],
        frame: [
            frame.width as f32,
            frame.height as f32,
            f32::from(u8::from(mask.is_some())),
            f32::from(u8::from(MASK_ALPHA_CHANNEL)),
        ],
        row0: [inverse.a as f32, inverse.c as f32, inverse.tx as f32, 0.0],
        row1: [inverse.b as f32, inverse.d as f32, inverse.ty as f32, 0.0],
        boxed: [size.width as f32, size.height as f32, 0.0, 0.0],
    }
}

/// The textures of one element's layer.
#[derive(Debug)]
struct Layer {
    size: (u32, u32),
    content: Surface,
    /// The other side of the blur's ping-pong, made when the element is blurred.
    spare: Option<Surface>,
    /// Where this frame's blur passes start, when the element is blurred.
    blur: Option<usize>,
    last_used: u64,
}

/// The layers of one compositor, and the pipelines that draw them.
#[derive(Debug)]
pub(crate) struct EffectLayers {
    blur: BlurPipeline,
    composite_pipelines: [wgpu::RenderPipeline; 4],
    composite: Uniforms,
    /// Bound where a layer has no mask.
    white: wgpu::BindGroup,
    layers: HashMap<ElementId, Layer>,
    warned: HashSet<(ElementId, String)>,
    revision: u64,
    /// Counts revision changes; see `Textures`.
    generation: u64,
    max_side: u32,
}

impl EffectLayers {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &TextureLayout,
        blends: [BlendMode; 4],
        max_side: u32,
    ) -> Self {
        let composite = Uniforms::new(device, "composite", size_of::<CompositeUniform>());
        let shader = device.create_shader_module(wgpu::include_wgsl!("composite.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("composite"),
            bind_group_layouts: &[
                Some(composite.layout()),
                Some(&textures.bind_layout),
                Some(&textures.bind_layout),
            ],
            immediate_size: 0,
        });
        let composite_pipelines = blends.map(|blend| pipeline(device, &layout, &shader, blend, "composite"));
        Self {
            blur: BlurPipeline::new(device, textures),
            composite_pipelines,
            composite,
            white: white(device, queue, textures),
            layers: HashMap::new(),
            warned: HashSet::new(),
            revision: 0,
            generation: 0,
            max_side,
        }
    }

    /// Drops layers nobody has drawn for [`KEEP_REVISIONS`] document revisions.
    pub(crate) fn begin_frame(&mut self, revision: u64) {
        if revision == self.revision {
            return;
        }
        self.revision = revision;
        self.generation += 1;
        let generation = self.generation;
        self.layers
            .retain(|_, layer| generation - layer.last_used < KEEP_REVISIONS);
    }

    /// Forgets the passes of the last frame.
    pub(crate) fn clear(&mut self) {
        self.blur.clear();
    }

    /// Says once that `element` has effects Program Output does not draw.
    pub(crate) fn warn_skipped(&mut self, element: &SceneElement) {
        for kind in skipped(element) {
            if self.warned.insert((element.id.clone(), kind.to_owned())) {
                tracing::warn!(element = %element.id, effect = kind, "Program Output does not draw this effect");
            }
        }
    }

    /// Makes the textures of `element`'s layer for this frame. `false` when the GPU cannot hold
    /// a texture of that size.
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        textures: &TextureLayout,
        element: &ElementId,
        rect: IRect,
        kernel: Option<&BlurKernel>,
    ) -> bool {
        let size = (rect.width, rect.height);
        if size.0 > self.max_side || size.1 > self.max_side {
            if self.warned.insert((element.clone(), "layer".to_owned())) {
                tracing::warn!(element = %element, width = size.0, height = size.1, "the layer of the effects is larger than the GPU allows");
            }
            return false;
        }
        if self.layers.get(element).is_none_or(|layer| layer.size != size) {
            self.layers.insert(
                element.clone(),
                Layer {
                    size,
                    content: Surface::new(device, textures, size),
                    spare: None,
                    blur: None,
                    last_used: self.generation,
                },
            );
        }
        let Some(layer) = self.layers.get_mut(element) else {
            return false;
        };
        layer.last_used = self.generation;
        layer.blur = kernel.map(|kernel| self.blur.prepare(kernel, size));
        if layer.blur.is_some() && layer.spare.is_none() {
            layer.spare = Some(Surface::new(device, textures, size));
        }
        true
    }

    /// Writes this frame's blocks.
    pub(crate) fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, composites: &[CompositeUniform]) {
        self.blur.upload(device, queue);
        self.composite.write(device, queue, composites);
    }

    /// Where the content of `element`'s layer is drawn.
    pub(crate) fn content_view(&self, element: &ElementId) -> Option<&wgpu::TextureView> {
        self.layers.get(element).map(|layer| &layer.content.view)
    }

    /// Blurs the content of `element`'s layer in place, when it is blurred.
    pub(crate) fn record_blur(&self, encoder: &mut wgpu::CommandEncoder, element: &ElementId) {
        if let Some(layer) = self.layers.get(element)
            && let Some(start) = layer.blur
            && let Some(spare) = &layer.spare
        {
            // Eight passes end where they began: in the content.
            self.blur
                .record(encoder, start, &layer.content.bind_group, [spare, &layer.content]);
        }
    }

    /// Sets up the composite of `element`'s layer: block `index`, blend pipeline `blend`, and
    /// the mask's bind group. `false` when there is no layer.
    pub(crate) fn bind_composite(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        element: &ElementId,
        blend: usize,
        index: usize,
        mask: Option<&wgpu::BindGroup>,
    ) -> bool {
        let Some(layer) = self.layers.get(element) else {
            return false;
        };
        pass.set_pipeline(&self.composite_pipelines[blend]);
        pass.set_bind_group(0, self.composite.bind_group(), &[self.composite.offset(index)]);
        pass.set_bind_group(1, &layer.content.bind_group, &[]);
        pass.set_bind_group(2, mask.unwrap_or(&self.white), &[]);
        true
    }
}

fn white(device: &wgpu::Device, queue: &wgpu::Queue, textures: &TextureLayout) -> wgpu::BindGroup {
    let extent = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("white"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        &[255; 4],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        extent,
    );
    textures.bind(
        device,
        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
        "white",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Weights of the 5-tap kernel in `blur.wgsl`, from the outer tap to the middle one.
    const WEIGHTS: [f64; 3] = [0.153_388, 0.221_461, 0.250_301];

    /// Variance of the whole blur of one axis: the passes' variances add up.
    fn variance(kernel: &BlurKernel) -> f64 {
        let per_step = 2.0 * (4.0 * WEIGHTS[0] + WEIGHTS[1]);
        kernel.passes.iter().map(|step| per_step * step * step).sum()
    }

    #[test]
    fn the_weights_add_up_to_one() {
        let sum = 2.0 * (WEIGHTS[0] + WEIGHTS[1]) + WEIGHTS[2];
        assert!((sum - 1.0).abs() < 1e-5, "{sum}");
    }

    #[test]
    fn the_passes_of_a_pixi_blur_have_the_strengths_variance() {
        let kernel = BlurKernel::pixi(10.0);
        assert!((variance(&kernel) - 167.0).abs() < 0.1, "{}", variance(&kernel));
        assert!((kernel.passes[0] - 10.0 / 1.152_443).abs() < 1e-4);
        assert!((kernel.passes[3] - kernel.passes[0] / 8.0).abs() < 1e-12);
        assert_eq!(kernel.padding, 20);
    }

    #[test]
    fn a_gaussian_kernel_has_its_sigma() {
        let kernel = BlurKernel::gaussian(3.0);
        assert!((variance(&kernel).sqrt() - 3.0).abs() < 1e-3);
    }

    #[test]
    fn a_layer_covers_the_content_and_its_padding() {
        let frame = Size::new(100.0, 100.0);
        let square = [(10.5, 20.0), (30.0, 20.0), (30.0, 40.25), (10.5, 40.25)];
        assert_eq!(
            layer_rect(square, 3, frame),
            Some(IRect {
                x: 7,
                y: 17,
                width: 26,
                height: 27
            })
        );
    }

    #[test]
    fn a_rotated_box_is_covered_by_its_bounds() {
        let transform = Affine::translate(50.0, 50.0).then_after(Affine::rotate(std::f64::consts::FRAC_PI_4));
        let corners = [(-10.0, -10.0), (10.0, -10.0), (10.0, 10.0), (-10.0, 10.0)].map(|point| transform.apply(point));
        assert_eq!(
            layer_rect(corners, 0, Size::new(100.0, 100.0)),
            Some(IRect {
                x: 35,
                y: 35,
                width: 30,
                height: 30
            })
        );
    }

    #[test]
    fn a_layer_is_cut_to_the_frame_before_the_padding() {
        let frame = Size::new(100.0, 50.0);
        let corners = [(-20.0, -20.0), (120.0, -20.0), (120.0, 70.0), (-20.0, 70.0)];
        assert_eq!(
            layer_rect(corners, 2, frame),
            Some(IRect {
                x: -2,
                y: -2,
                width: 104,
                height: 54
            })
        );
        let outside = [(200.0, 0.0), (210.0, 0.0), (210.0, 10.0), (200.0, 10.0)];
        assert_eq!(layer_rect(outside, 5, frame), None);
    }
}
