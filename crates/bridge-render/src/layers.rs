//! The off-screen layers of elements with effects, and the passes that run over them.
//!
//! The content of the element is drawn into the first surface of its layer, without the element's
//! opacity. Each step reads one surface and writes another. The frame pass then composites the
//! result as one quad: vignette, feather and mask by where each pixel is in the element box, then
//! the opacity, with the element's blend mode.

use std::collections::{HashMap, HashSet};

use bridge_project::{BlendMode, ElementId, SceneElement};
use bytemuck::{Pod, Zeroable};

use crate::effects::{BlurKernel, BlurPipeline, IRect, LiveEffects, MaskRef, Surface, begin_pass, skipped};
use crate::geometry::{Affine, Size};
use crate::gpu::{FORMAT, Uniforms, pipeline};
use crate::textures::{KEEP_REVISIONS, TextureLayout};

/// Which channel of the mask counts: Pixi's default, red times alpha. `true` would take alpha.
const MASK_ALPHA_CHANNEL: bool = false;

/// Surfaces a layer can have: the content and the other side of the chain.
const SURFACES: usize = 2;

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
    /// Box width and height, mask inverted, element opacity.
    boxed: [f32; 4],
    /// Vignette strength, size and softness; feather amount.
    shade: [f32; 4],
}

/// The composite block of a layer at `rect` on a frame of `frame` size. `place` is the inverse of
/// the element's transform and its box size; it is needed when `effects` has a vignette, a feather
/// or a mask.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "GPU math is f32"
)]
pub(crate) fn composite_uniform(
    rect: IRect,
    frame: Size,
    place: Option<(Affine, Size)>,
    effects: &LiveEffects<'_>,
    opacity: f64,
) -> CompositeUniform {
    let (inverse, size) = place.unwrap_or((Affine::IDENTITY, Size::new(1.0, 1.0)));
    let mask: Option<MaskRef<'_>> = effects.mask;
    let [strength, vignette_size, softness] = effects.vignette.map_or([0.0; 3], |vignette| {
        [vignette.strength, vignette.size, vignette.softness]
    });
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
        boxed: [
            size.width as f32,
            size.height as f32,
            f32::from(u8::from(mask.is_some_and(|mask| mask.inverted))),
            opacity.clamp(0.0, 1.0) as f32,
        ],
        shade: [strength, vignette_size, softness, effects.feather.unwrap_or(0.0)],
    }
}

/// Uniform block of `grade.wgsl`: the keys and the color correction.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
struct GradeUniform {
    /// Chroma key (0 off, 1 `chroma`, 2 `color`), luma key (0 off, 1 on, 2 inverted), color
    /// correction on.
    mode: [f32; 4],
    /// The key color and the similarity.
    key: [f32; 4],
    /// Chroma smoothness and spill, luma threshold and smoothness.
    edges: [f32; 4],
    /// Brightness, contrast, saturation, temperature.
    adjust: [f32; 4],
    /// The rows of the hue matrix; the last value of the third is the gamma.
    hue: [[f32; 4]; 3],
}

fn grade_uniform(effects: &LiveEffects<'_>) -> Option<GradeUniform> {
    if effects.chroma_key.is_none() && effects.luma_key.is_none() && effects.color.is_none() {
        return None;
    }
    let mut uniform = GradeUniform::default();
    if let Some(chroma) = effects.chroma_key {
        uniform.mode[0] = if chroma.by_color { 2.0 } else { 1.0 };
        let [r, g, b] = chroma.key;
        uniform.key = [r, g, b, chroma.similarity];
        uniform.edges[0] = chroma.smoothness;
        uniform.edges[1] = chroma.spill;
    }
    if let Some(luma) = effects.luma_key {
        uniform.mode[1] = if luma.inverted { 2.0 } else { 1.0 };
        uniform.edges[2] = luma.threshold;
        uniform.edges[3] = luma.smoothness;
    }
    if let Some(color) = effects.color {
        uniform.mode[2] = 1.0;
        uniform.adjust = [color.brightness, color.contrast, color.saturation, color.temperature];
        // The turn around the gray axis.
        let (sin, cos) = color.hue.to_radians().sin_cos();
        let third = (1.0 - cos) / 3.0;
        let s = (1.0_f32 / 3.0).sqrt() * sin;
        uniform.hue = [
            [cos + third, third - s, third + s, 0.0],
            [third + s, cos + third, third - s, 0.0],
            [third - s, third + s, cos + third, color.gamma],
        ];
    }
    Some(uniform)
}

/// Uniform block of `filter.wgsl`: sharpen and pixelate.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct FilterUniform {
    /// Sharpen strength, pixelate block side.
    amount: [f32; 4],
    /// The layer's top left corner in output pixels.
    origin: [f32; 4],
}

/// A pass over a whole surface: a shader, its uniform blocks of this frame, and its pipeline.
#[derive(Debug)]
struct Filter<T> {
    uniforms: Uniforms,
    pipeline: wgpu::RenderPipeline,
    blocks: Vec<T>,
}

impl<T: Pod> Filter<T> {
    fn new(
        device: &wgpu::Device,
        textures: &TextureLayout,
        label: &'static str,
        shader: &wgpu::ShaderModule,
        entry: &str,
    ) -> Self {
        let uniforms = Uniforms::new(device, label, size_of::<T>());
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &[Some(uniforms.layout()), Some(&textures.bind_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&layout),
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
                entry_point: Some(entry),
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

    fn push(&mut self, block: T) -> usize {
        self.blocks.push(block);
        self.blocks.len() - 1
    }

    fn record(&self, encoder: &mut wgpu::CommandEncoder, block: usize, source: &Surface, target: &Surface) {
        let mut pass = begin_pass(encoder, &target.view, "effect");
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, self.uniforms.bind_group(), &[self.uniforms.offset(block)]);
        pass.set_bind_group(1, &source.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// One pass, or set of passes, over the surfaces of a layer. The numbers name surfaces.
#[derive(Debug, Clone, Copy)]
enum Step {
    Sharpen {
        block: usize,
        from: usize,
        to: usize,
    },
    Pixelate {
        block: usize,
        from: usize,
        to: usize,
    },
    Grade {
        block: usize,
        from: usize,
        to: usize,
    },
    /// Blurs `from` in place, through `spare`.
    Blur {
        start: usize,
        from: usize,
        spare: usize,
    },
}

/// The textures of one element's layer, and what this frame does with them.
#[derive(Debug)]
struct Layer {
    size: (u32, u32),
    /// Made when a step needs them. The first one holds the content.
    surfaces: [Option<Surface>; SURFACES],
    steps: Vec<Step>,
    /// The surface the composite reads.
    result: usize,
    last_used: u64,
}

impl Layer {
    fn surface(&self, index: usize) -> Option<&Surface> {
        self.surfaces.get(index).and_then(Option::as_ref)
    }

    /// Records `filter` from one surface into another.
    fn filter<T: Pod>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        filter: &Filter<T>,
        block: usize,
        from: usize,
        to: usize,
    ) {
        if let (Some(source), Some(target)) = (self.surface(from), self.surface(to)) {
            filter.record(encoder, block, source, target);
        }
    }
}

#[expect(clippy::cast_precision_loss, reason = "GPU math is f32")]
fn origin(rect: IRect) -> [f32; 4] {
    [rect.x as f32, rect.y as f32, 0.0, 0.0]
}

/// The layers of one compositor, and the pipelines that draw them.
#[derive(Debug)]
pub(crate) struct EffectLayers {
    blur: BlurPipeline,
    grade: Filter<GradeUniform>,
    sharpen: Filter<FilterUniform>,
    pixelate: Filter<FilterUniform>,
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
        let grade = device.create_shader_module(wgpu::include_wgsl!("grade.wgsl"));
        let filter = device.create_shader_module(wgpu::include_wgsl!("filter.wgsl"));
        Self {
            blur: BlurPipeline::new(device, textures),
            grade: Filter::new(device, textures, "grade", &grade, "fs_main"),
            sharpen: Filter::new(device, textures, "sharpen", &filter, "fs_sharpen"),
            pixelate: Filter::new(device, textures, "pixelate", &filter, "fs_pixelate"),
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
        self.grade.blocks.clear();
        self.sharpen.blocks.clear();
        self.pixelate.blocks.clear();
    }

    /// Says once that `element` has effects Program Output does not draw.
    pub(crate) fn warn_skipped(&mut self, element: &SceneElement) {
        for kind in skipped(element) {
            if self.warned.insert((element.id.clone(), kind.to_owned())) {
                tracing::warn!(element = %element.id, effect = kind, "Program Output does not draw this effect");
            }
        }
    }

    /// Plans the passes of `element`'s layer for this frame and makes its textures. `false` when
    /// the GPU cannot hold a texture of that size.
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        textures: &TextureLayout,
        element: &ElementId,
        rect: IRect,
        effects: &LiveEffects<'_>,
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
                    surfaces: Default::default(),
                    steps: Vec::new(),
                    result: 0,
                    last_used: self.generation,
                },
            );
        }
        let Some(layer) = self.layers.get_mut(element) else {
            return false;
        };
        layer.last_used = self.generation;
        layer.steps.clear();

        // Where the newest picture of the chain is, and the free surface beside it.
        let mut current = 0;
        let mut used = [true, false];
        if let Some(uniform) = grade_uniform(effects) {
            let block = self.grade.push(uniform);
            layer.steps.push(Step::Grade {
                block,
                from: current,
                to: 1 - current,
            });
            current = 1 - current;
            used[current] = true;
        }
        let origin = origin(rect);
        if let Some(strength) = effects.sharpen {
            let block = self.sharpen.push(FilterUniform {
                amount: [strength, 0.0, 0.0, 0.0],
                origin,
            });
            layer.steps.push(Step::Sharpen {
                block,
                from: current,
                to: 1 - current,
            });
            current = 1 - current;
            used[current] = true;
        }
        if let Some(side) = effects.pixelate {
            #[expect(clippy::cast_precision_loss, reason = "2 to 256")]
            let block = self.pixelate.push(FilterUniform {
                amount: [0.0, side as f32, 0.0, 0.0],
                origin,
            });
            layer.steps.push(Step::Pixelate {
                block,
                from: current,
                to: 1 - current,
            });
            current = 1 - current;
            used[current] = true;
        }
        if let Some(radius) = effects.blur {
            let start = self.blur.prepare(&BlurKernel::pixi(radius), size);
            layer.steps.push(Step::Blur {
                start,
                from: current,
                spare: 1 - current,
            });
            used = [true, true];
        }
        layer.result = current;

        for (surface, used) in layer.surfaces.iter_mut().zip(used) {
            if used && surface.is_none() {
                *surface = Some(Surface::new(device, textures, size));
            }
        }
        true
    }

    /// Writes this frame's blocks.
    pub(crate) fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, composites: &[CompositeUniform]) {
        self.blur.upload(device, queue);
        self.grade.uniforms.write(device, queue, &self.grade.blocks);
        self.sharpen.uniforms.write(device, queue, &self.sharpen.blocks);
        self.pixelate.uniforms.write(device, queue, &self.pixelate.blocks);
        self.composite.write(device, queue, composites);
    }

    /// Where the content of `element`'s layer is drawn.
    pub(crate) fn content_view(&self, element: &ElementId) -> Option<&wgpu::TextureView> {
        let layer = self.layers.get(element)?;
        layer.surface(0).map(|surface| &surface.view)
    }

    /// Records the passes over the content of `element`'s layer.
    pub(crate) fn record(&self, encoder: &mut wgpu::CommandEncoder, element: &ElementId) {
        let Some(layer) = self.layers.get(element) else {
            return;
        };
        for step in &layer.steps {
            match *step {
                Step::Grade { block, from, to } => layer.filter(encoder, &self.grade, block, from, to),
                Step::Sharpen { block, from, to } => layer.filter(encoder, &self.sharpen, block, from, to),
                Step::Pixelate { block, from, to } => layer.filter(encoder, &self.pixelate, block, from, to),
                Step::Blur { start, from, spare } => {
                    if let (Some(source), Some(spare)) = (layer.surface(from), layer.surface(spare)) {
                        // Eight passes end where they began.
                        self.blur.record(encoder, start, &source.bind_group, [spare, source]);
                    }
                }
            }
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
        let Some(result) = self.layers.get(element).and_then(|layer| layer.surface(layer.result)) else {
            return false;
        };
        pass.set_pipeline(&self.composite_pipelines[blend]);
        pass.set_bind_group(0, self.composite.bind_group(), &[self.composite.offset(index)]);
        pass.set_bind_group(1, &result.bind_group, &[]);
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
