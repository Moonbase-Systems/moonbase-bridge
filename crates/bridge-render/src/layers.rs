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
use crate::textures::{KEEP_REVISIONS, LutTable, TextureLayout, lut_bind_group};

/// Which channel of the mask counts: Pixi's default, red times alpha. `true` would take alpha.
const MASK_ALPHA_CHANNEL: bool = false;

/// Surfaces a layer can have: the content and the other side of the chain, then the one the blurs
/// of the edge effects pass through, and the blurred shadow and glow.
const SURFACES: usize = 5;
/// The surface the blurs of the edge effects pass through.
const VIA: usize = 2;
const SHADOW: usize = 3;
const GLOW: usize = 4;

/// Uniform block of `composite.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct CompositeUniform {
    /// The layer in output pixels: x, y, width, height.
    rect: [f32; 4],
    /// What is drawn into, in output pixels: x, y, width, height.
    target: [f32; 4],
    /// Mask on, mask channel is alpha.
    flags: [f32; 4],
    /// Output pixels to box pixels.
    row0: [f32; 4],
    row1: [f32; 4],
    /// Box width and height, mask inverted, element opacity.
    boxed: [f32; 4],
    /// Vignette strength, size and softness; feather amount.
    shade: [f32; 4],
}

/// The composite block of a layer at `rect`, drawn into `target` (output pixels). `place` is the
/// inverse of the element's transform and its box size; it is needed when `effects` has a
/// vignette, a feather or a mask.
#[expect(clippy::cast_possible_truncation, reason = "GPU math is f32")]
fn composite_uniform(
    rect: IRect,
    target: [f32; 4],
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
        rect: rect_array(rect),
        target,
        flags: [
            f32::from(u8::from(mask.is_some())),
            f32::from(u8::from(MASK_ALPHA_CHANNEL)),
            0.0,
            0.0,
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

/// Uniform block of `grade.wgsl`: the keys and the color steps.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
struct GradeUniform {
    /// Chroma key (0 off, 1 `chroma`, 2 `color`), luma key (0 off, 1 on, 2 inverted), color
    /// correction on, duotone on.
    mode: [f32; 4],
    /// The key color and the similarity.
    key: [f32; 4],
    /// Chroma smoothness and spill, luma threshold and smoothness.
    edges: [f32; 4],
    /// Brightness, contrast, saturation, temperature.
    adjust: [f32; 4],
    /// The rows of the hue matrix; the last value of the third is the gamma.
    hue: [[f32; 4]; 3],
    /// The duotone's color of black and its amount, then its color of white.
    duotone: [[f32; 4]; 2],
    /// The `lut`'s intensity (0 off) and lattice points per axis.
    lut: [f32; 4],
    /// Where the table starts, and one over its length, per channel.
    domain_min: [f32; 4],
    domain_scale: [f32; 4],
}

/// `table` is that of the `lut` effect, when it is loaded.
fn grade_uniform(effects: &LiveEffects<'_>, table: Option<LutTable>) -> Option<GradeUniform> {
    let lut = effects.lut.zip(table);
    if effects.chroma_key.is_none()
        && effects.luma_key.is_none()
        && effects.color.is_none()
        && effects.duotone.is_none()
        && lut.is_none()
    {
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
    if let Some(duotone) = effects.duotone {
        uniform.mode[3] = 1.0;
        let [r, g, b] = duotone.shadow;
        uniform.duotone[0] = [r, g, b, duotone.amount];
        let [r, g, b] = duotone.highlight;
        uniform.duotone[1] = [r, g, b, 0.0];
    }
    if let Some((lut, table)) = lut {
        #[expect(clippy::cast_precision_loss, reason = "2 to 65")]
        let size = table.size as f32;
        uniform.lut = [lut.intensity, size, 0.0, 0.0];
        for (channel, (&min, &max)) in table.domain_min.iter().zip(&table.domain_max).enumerate() {
            uniform.domain_min[channel] = min;
            uniform.domain_scale[channel] = 1.0 / (max - min);
        }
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
        sources: usize,
        extra: Option<&wgpu::BindGroupLayout>,
    ) -> Self {
        let uniforms = Uniforms::new(device, label, size_of::<T>());
        let mut groups = vec![Some(uniforms.layout())];
        groups.resize(1 + sources, Some(&textures.bind_layout));
        groups.extend(extra.map(Some));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &groups,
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

    fn record<const N: usize>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        block: usize,
        sources: [&Surface; N],
        extra: Option<&wgpu::BindGroup>,
        target: &Surface,
    ) {
        let mut pass = begin_pass(encoder, &target.view, "effect");
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, self.uniforms.bind_group(), &[self.uniforms.offset(block)]);
        for (group, source) in (1..).zip(sources) {
            pass.set_bind_group(group, &source.bind_group, &[]);
        }
        if let Some(extra) = extra {
            #[expect(clippy::cast_possible_truncation, reason = "a few groups")]
            pass.set_bind_group(1 + N as u32, extra, &[]);
        }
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
    /// Blurs `from` into `to`, which may be `from`, through `via`.
    Blur {
        start: usize,
        from: usize,
        via: usize,
        to: usize,
    },
    /// Draws the vignette, the feather and the mask of `from` into `to`, before the edge effects.
    Shape {
        block: usize,
        from: usize,
        to: usize,
    },
    Edges {
        block: usize,
        from: usize,
        shadow: usize,
        glow: usize,
        to: usize,
    },
}

/// The steps planned for one layer so far.
#[derive(Debug)]
struct Chain {
    steps: Vec<Step>,
    /// The surface with the newest picture.
    current: usize,
    /// The surfaces the steps touch.
    used: [bool; SURFACES],
}

impl Chain {
    /// Starts with the content, in the first surface.
    fn new(mut steps: Vec<Step>) -> Self {
        steps.clear();
        let mut used = [false; SURFACES];
        used[0] = true;
        Self {
            steps,
            current: 0,
            used,
        }
    }

    /// Adds a step that reads the newest picture and writes the other surface of the chain.
    fn advance(&mut self, step: impl FnOnce(usize, usize) -> Step) {
        let (from, to) = (self.current, 1 - self.current);
        self.steps.push(step(from, to));
        self.current = to;
        self.used[to] = true;
    }
}

/// The pipelines of the steps, and their blocks of this frame.
#[derive(Debug)]
struct Passes {
    blur: BlurPipeline,
    grade: Filter<GradeUniform>,
    sharpen: Filter<FilterUniform>,
    pixelate: Filter<FilterUniform>,
    edges: Filter<EdgesUniform>,
}

impl Passes {
    fn new(device: &wgpu::Device, textures: &TextureLayout) -> Self {
        let grade = device.create_shader_module(wgpu::include_wgsl!("grade.wgsl"));
        let filter = device.create_shader_module(wgpu::include_wgsl!("filter.wgsl"));
        let edges = device.create_shader_module(wgpu::include_wgsl!("edges.wgsl"));
        Self {
            blur: BlurPipeline::new(device, textures),
            grade: Filter::new(
                device,
                textures,
                "grade",
                &grade,
                "fs_main",
                1,
                Some(&textures.lut_layout),
            ),
            sharpen: Filter::new(device, textures, "sharpen", &filter, "fs_sharpen", 1, None),
            pixelate: Filter::new(device, textures, "pixelate", &filter, "fs_pixelate", 1, None),
            edges: Filter::new(device, textures, "edges", &edges, "fs_main", 3, None),
        }
    }

    fn clear(&mut self) {
        self.blur.clear();
        self.grade.blocks.clear();
        self.sharpen.blocks.clear();
        self.pixelate.blocks.clear();
        self.edges.blocks.clear();
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.blur.upload(device, queue);
        self.grade.uniforms.write(device, queue, &self.grade.blocks);
        self.sharpen.uniforms.write(device, queue, &self.sharpen.blocks);
        self.pixelate.uniforms.write(device, queue, &self.pixelate.blocks);
        self.edges.uniforms.write(device, queue, &self.edges.blocks);
    }

    /// The keys, the color steps, sharpen, pixelate and blur, in this order.
    fn picture(&mut self, chain: &mut Chain, effects: &LiveEffects<'_>, table: Option<LutTable>, rect: IRect) {
        if let Some(uniform) = grade_uniform(effects, table) {
            let block = self.grade.push(uniform);
            chain.advance(|from, to| Step::Grade { block, from, to });
        }
        let [x, y, ..] = rect_array(rect);
        let origin = [x, y, 0.0, 0.0];
        if let Some(strength) = effects.sharpen {
            let block = self.sharpen.push(FilterUniform {
                amount: [strength, 0.0, 0.0, 0.0],
                origin,
            });
            chain.advance(|from, to| Step::Sharpen { block, from, to });
        }
        if let Some(side) = effects.pixelate {
            #[expect(clippy::cast_precision_loss, reason = "2 to 256")]
            let block = self.pixelate.push(FilterUniform {
                amount: [0.0, side as f32, 0.0, 0.0],
                origin,
            });
            chain.advance(|from, to| Step::Pixelate { block, from, to });
        }
        if let Some(radius) = effects.blur {
            let start = self.blur.prepare(&BlurKernel::pixi(radius), (rect.width, rect.height));
            let from = chain.current;
            chain.steps.push(Step::Blur {
                start,
                from,
                via: 1 - from,
                to: from,
            });
            chain.used[1 - from] = true;
        }
    }

    /// Shadow, glow and outline, drawn from the alpha of the newest picture, under it.
    fn edges(&mut self, chain: &mut Chain, effects: &LiveEffects<'_>, size: (u32, u32)) {
        let from = chain.current;
        // The alpha the shadow or the glow reads: the picture itself, or a blurred copy of it.
        let mut blurred = |sigma: f32, to: usize| {
            if sigma <= 0.0 {
                return from;
            }
            let start = self.blur.prepare(&BlurKernel::gaussian(sigma.into()), size);
            chain.steps.push(Step::Blur {
                start,
                from,
                via: VIA,
                to,
            });
            chain.used[VIA] = true;
            chain.used[to] = true;
            to
        };
        let shadow = effects.shadow.map_or(from, |shadow| blurred(shadow.blur, SHADOW));
        let glow = effects.glow.map_or(from, |glow| blurred(glow.blur, GLOW));
        let block = self.edges.push(edges_uniform(effects));
        chain.advance(|from, to| Step::Edges {
            block,
            from,
            shadow,
            glow,
            to,
        });
    }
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
        extra: Option<&wgpu::BindGroup>,
        from: usize,
        to: usize,
    ) {
        if let (Some(source), Some(target)) = (self.surface(from), self.surface(to)) {
            filter.record(encoder, block, [source], extra, target);
        }
    }
}

#[expect(clippy::cast_precision_loss, reason = "GPU math is f32")]
fn rect_array(rect: IRect) -> [f32; 4] {
    [rect.x as f32, rect.y as f32, rect.width as f32, rect.height as f32]
}

/// Uniform block of `edges.wgsl`. A color's alpha is the opacity of its effect.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
struct EdgesUniform {
    shadow: [f32; 4],
    glow: [f32; 4],
    outline: [f32; 4],
    /// Shadow offset, glow strength, outline width.
    amount: [f32; 4],
}

fn edges_uniform(effects: &LiveEffects<'_>) -> EdgesUniform {
    let with_alpha = |[r, g, b]: [f32; 3], a: f32| [r, g, b, a];
    let mut uniform = EdgesUniform::default();
    if let Some(shadow) = effects.shadow {
        uniform.shadow = with_alpha(shadow.color, shadow.opacity);
        [uniform.amount[0], uniform.amount[1]] = shadow.offset;
    }
    if let Some(glow) = effects.glow {
        uniform.glow = with_alpha(glow.color, glow.opacity);
        uniform.amount[2] = glow.strength;
    }
    if let Some(outline) = effects.outline {
        uniform.outline = with_alpha(outline.color, outline.opacity);
        uniform.amount[3] = outline.width;
    }
    uniform
}

/// Where the layer of an element goes in the frame, and what happens to it.
pub(crate) struct Placed<'e, 'a> {
    /// The layer in output pixels.
    pub(crate) rect: IRect,
    /// The size of the output.
    pub(crate) frame: Size,
    /// The inverse of the element's transform and its box size, when an effect needs the box.
    pub(crate) place: Option<(Affine, Size)>,
    /// What runs over the layer.
    pub(crate) effects: &'e LiveEffects<'a>,
    /// The table of its `lut`, which is loaded when `effects` has one.
    pub(crate) table: Option<LutTable>,
    /// The element's opacity.
    pub(crate) opacity: f64,
}

/// The layers of one compositor, and the pipelines that draw them.
#[derive(Debug)]
pub(crate) struct EffectLayers {
    passes: Passes,
    composite_pipelines: [wgpu::RenderPipeline; 4],
    composite: Uniforms,
    /// Bound where a layer has no mask.
    white: wgpu::BindGroup,
    /// Bound where a layer has no table: the grade shader does not read it then.
    no_lut: wgpu::BindGroup,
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
            passes: Passes::new(device, textures),
            composite_pipelines,
            composite,
            white: white(device, queue, textures),
            no_lut: lut_bind_group(device, queue, textures, 1, &[0.0; 4]),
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
        self.passes.clear();
    }

    /// Says once that `element` has effects Program Output does not draw.
    pub(crate) fn warn_skipped(&mut self, element: &SceneElement) {
        for kind in skipped(element) {
            if self.warned.insert((element.id.clone(), kind.to_owned())) {
                tracing::warn!(element = %element.id, effect = kind, "Program Output does not draw this effect");
            }
        }
    }

    /// Says once that the `lut` of `element` does nothing, and why.
    pub(crate) fn warn_lut(&mut self, element: &ElementId, why: &str) {
        if self.warned.insert((element.clone(), "lut".to_owned())) {
            tracing::warn!(element = %element, why, "the lut effect does nothing");
        }
    }

    /// Plans the passes of `element`'s layer for this frame and makes its textures. Returns the
    /// index in `composites` of the block that draws it into the frame, or `None` when the GPU
    /// cannot hold a texture of that size.
    #[expect(clippy::cast_possible_truncation, reason = "GPU math is f32")]
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        textures: &TextureLayout,
        element: &ElementId,
        placed: &Placed<'_, '_>,
        composites: &mut Vec<CompositeUniform>,
    ) -> Option<usize> {
        let &Placed {
            rect,
            frame,
            place,
            effects,
            table,
            opacity,
        } = placed;
        let size = (rect.width, rect.height);
        if size.0 > self.max_side || size.1 > self.max_side {
            if self.warned.insert((element.clone(), "layer".to_owned())) {
                tracing::warn!(element = %element, width = size.0, height = size.1, "the layer of the effects is larger than the GPU allows");
            }
            return None;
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
        let layer = self.layers.get_mut(element)?;
        layer.last_used = self.generation;

        let mut chain = Chain::new(std::mem::take(&mut layer.steps));
        self.passes.picture(&mut chain, effects, table, rect);
        // With edge effects the shape of the layer is final before them, and the composite has
        // only the opacity left to apply.
        let mut composed = *effects;
        if effects.has_edges() {
            if effects.needs_box() {
                let block = composites.len();
                composites.push(composite_uniform(rect, rect_array(rect), place, effects, 1.0));
                chain.advance(|from, to| Step::Shape { block, from, to });
            }
            self.passes.edges(&mut chain, effects, size);
            composed = LiveEffects::default();
        }
        layer.result = chain.current;
        layer.steps = chain.steps;

        for (surface, used) in layer.surfaces.iter_mut().zip(chain.used) {
            if used && surface.is_none() {
                *surface = Some(Surface::new(device, textures, size));
            }
        }
        let index = composites.len();
        let target = [0.0, 0.0, frame.width as f32, frame.height as f32];
        composites.push(composite_uniform(rect, target, place, &composed, opacity));
        Some(index)
    }

    /// Writes this frame's blocks.
    pub(crate) fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, composites: &[CompositeUniform]) {
        self.passes.upload(device, queue);
        self.composite.write(device, queue, composites);
    }

    /// Where the content of `element`'s layer is drawn.
    pub(crate) fn content_view(&self, element: &ElementId) -> Option<&wgpu::TextureView> {
        let layer = self.layers.get(element)?;
        layer.surface(0).map(|surface| &surface.view)
    }

    /// Records the passes over the content of `element`'s layer. `mask` is the mask's bind group,
    /// `lut` that of the table.
    pub(crate) fn record(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        element: &ElementId,
        mask: Option<&wgpu::BindGroup>,
        lut: Option<&wgpu::BindGroup>,
    ) {
        let Some(layer) = self.layers.get(element) else {
            return;
        };
        for step in &layer.steps {
            match *step {
                Step::Grade { block, from, to } => {
                    let lut = Some(lut.unwrap_or(&self.no_lut));
                    layer.filter(encoder, &self.passes.grade, block, lut, from, to);
                }
                Step::Sharpen { block, from, to } => {
                    layer.filter(encoder, &self.passes.sharpen, block, None, from, to);
                }
                Step::Pixelate { block, from, to } => {
                    layer.filter(encoder, &self.passes.pixelate, block, None, from, to);
                }
                Step::Blur { start, from, via, to } => {
                    if let (Some(source), Some(via), Some(target)) =
                        (layer.surface(from), layer.surface(via), layer.surface(to))
                    {
                        // Eight passes, the last into the second target.
                        self.passes
                            .blur
                            .record(encoder, start, &source.bind_group, [via, target]);
                    }
                }
                Step::Shape { block, from, to } => {
                    if let (Some(source), Some(target)) = (layer.surface(from), layer.surface(to)) {
                        let mut pass = begin_pass(encoder, &target.view, "shape");
                        self.draw_composite(&mut pass, source, 0, block, mask);
                        pass.draw(0..6, 0..1);
                    }
                }
                Step::Edges {
                    block,
                    from,
                    shadow,
                    glow,
                    to,
                } => {
                    if let (Some(source), Some(shadow), Some(glow), Some(target)) = (
                        layer.surface(from),
                        layer.surface(shadow),
                        layer.surface(glow),
                        layer.surface(to),
                    ) {
                        self.passes
                            .edges
                            .record(encoder, block, [source, shadow, glow], None, target);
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
        self.draw_composite(pass, result, blend, index, mask);
        true
    }

    fn draw_composite(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        source: &Surface,
        blend: usize,
        index: usize,
        mask: Option<&wgpu::BindGroup>,
    ) {
        pass.set_pipeline(&self.composite_pipelines[blend]);
        pass.set_bind_group(0, self.composite.bind_group(), &[self.composite.offset(index)]);
        pass.set_bind_group(1, &source.bind_group, &[]);
        pass.set_bind_group(2, mask.unwrap_or(&self.white), &[]);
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
