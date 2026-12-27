//! Element effects (`docs/element-effects.md`): which of them Program Output draws, their
//! parameters, and the blur.
//!
//! An element with a live effect is not drawn straight into the frame. It goes into its own
//! off-screen layer in output pixels, the effects run over that layer (`layers.rs`), and the frame
//! pass composites it as one quad with the element's opacity and blend mode.
//!
//! Blur is Pixi's `BlurFilter` with its defaults: four passes per axis of a 5-tap Gaussian, the
//! step halving each pass. It works on output axes, so the element's scale and rotation do not
//! change it.

use bridge_contract::SourceId;
use bridge_project::{
    Asset, ChromaKey, ChromaKeyMode, ColorCorrection, Duotone, EffectKind, ElementEffect, Glow, LumaKey, Lut, Mask,
    MaskMode, Outline, Project, SceneElement, Shadow, SourceKind, Vignette,
};

use bytemuck::{Pod, Zeroable};

use crate::geometry::Size;
use crate::gpu::{FORMAT, Uniforms};
use crate::textures::TextureLayout;

/// The effect types Program Output draws, as `capabilities.effects` lists them.
pub const DRAWN_EFFECTS: &[&str] = &[
    "chroma-key",
    "luma-key",
    "color-correction",
    "lut",
    "duotone",
    "sharpen",
    "pixelate",
    "blur",
    "vignette",
    "feather",
    "mask",
    "shadow",
    "glow",
    "outline",
    "backdrop-blur",
];

/// Passes per axis (Pixi's `quality`).
const PASSES: usize = 4;
/// Standard deviation of the whole blur per unit of strength: the square root of the kernel's
/// variance, 1.670026.
const SIGMA_PER_STRENGTH: f64 = 1.292_29;

/// The effects of an element that Program Output draws, with their parameters clamped to their
/// ranges. A member is `None` when the effect is absent or would change nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LiveEffects<'a> {
    /// `chroma-key`.
    pub chroma_key: Option<ChromaKeyParams>,
    /// `luma-key`.
    pub luma_key: Option<LumaKeyParams>,
    /// `color-correction`.
    pub color: Option<ColorParams>,
    /// `lut`, with a file picked.
    pub lut: Option<LutRef<'a>>,
    /// `duotone`.
    pub duotone: Option<DuotoneParams>,
    /// Sharpen strength, above zero.
    pub sharpen: Option<f32>,
    /// Side of a `pixelate` block in output pixels, at least 2.
    pub pixelate: Option<u32>,
    /// Blur strength in output pixels, above zero.
    pub blur: Option<f64>,
    /// `vignette`.
    pub vignette: Option<VignetteParams>,
    /// Width of the soft edge in box pixels, above zero.
    pub feather: Option<f32>,
    /// The mask over the element box.
    pub mask: Option<MaskRef<'a>>,
    /// `shadow`.
    pub shadow: Option<ShadowParams>,
    /// `glow`.
    pub glow: Option<GlowParams>,
    /// `outline`.
    pub outline: Option<OutlineParams>,
    /// Standard deviation of `backdrop-blur` in output pixels, above zero. It changes the frame
    /// under the element, not the element.
    pub backdrop_blur: Option<f32>,
}

impl LiveEffects<'_> {
    /// Whether any effect changes the picture.
    pub fn any(&self) -> bool {
        *self != LiveEffects::default()
    }

    /// Whether the element needs a layer of its own.
    pub(crate) fn needs_layer(&self) -> bool {
        LiveEffects {
            backdrop_blur: None,
            ..*self
        }
        .any()
    }

    /// Whether an effect is drawn from the alpha of the finished layer, under it.
    pub(crate) fn has_edges(&self) -> bool {
        self.shadow.is_some() || self.glow.is_some() || self.outline.is_some()
    }

    /// How far the edge effects reach beyond the alpha they are drawn from, in output pixels.
    pub(crate) fn edge_reach(&self) -> u32 {
        let shadow = self.shadow.map_or(0.0, |shadow| {
            let [x, y] = shadow.offset;
            2.0 * shadow.blur + x.abs().max(y.abs())
        });
        let glow = self.glow.map_or(0.0, |glow| 2.0 * glow.blur);
        let outline = self.outline.map_or(0.0, |outline| outline.width);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "parameters are clamped"
        )]
        let reach = shadow.max(glow).max(outline).ceil() as u32;
        reach
    }

    /// How much the layer grows around the content: the blur, and the edge effects it feeds.
    pub(crate) fn padding(&self) -> u32 {
        let blur = self.blur.map_or(0, |radius| BlurKernel::pixi(radius).padding);
        blur + self.edge_reach()
    }

    /// Whether an effect needs to know where the element box is.
    pub(crate) fn needs_box(&self) -> bool {
        self.vignette.is_some() || self.feather.is_some() || self.mask.is_some()
    }
}

/// `chroma-key`, ready for the shader.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromaKeyParams {
    /// The straight key color.
    pub key: [f32; 3],
    /// 0 to 1.
    pub similarity: f32,
    /// 0 to 1.
    pub smoothness: f32,
    /// 0 to 1.
    pub spill: f32,
    /// `mode: color` instead of `chroma`.
    pub by_color: bool,
}

/// `luma-key`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaKeyParams {
    /// 0 to 1.
    pub threshold: f32,
    /// 0 to 1.
    pub smoothness: f32,
    /// Removes the bright pixels.
    pub inverted: bool,
}

/// `color-correction`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorParams {
    /// −1 to 1.
    pub brightness: f32,
    /// −1 to 1.
    pub contrast: f32,
    /// −1 to 1.
    pub saturation: f32,
    /// Degrees, −180 to 180.
    pub hue: f32,
    /// 0.1 to 3.
    pub gamma: f32,
    /// −1 to 1.
    pub temperature: f32,
}

/// `duotone`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DuotoneParams {
    /// The straight color of black.
    pub shadow: [f32; 3],
    /// The straight color of white.
    pub highlight: [f32; 3],
    /// 0 to 1, above zero.
    pub amount: f32,
}

/// `vignette`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VignetteParams {
    /// 0 to 1.
    pub strength: f32,
    /// 0 to 1.
    pub size: f32,
    /// 0 to 1.
    pub softness: f32,
}

/// `shadow`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowParams {
    /// Straight color.
    pub color: [f32; 3],
    /// Offset in output pixels, −500 to 500.
    pub offset: [f32; 2],
    /// Standard deviation in pixels, 0 to 200.
    pub blur: f32,
    /// 0 to 1.
    pub opacity: f32,
}

/// `glow`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlowParams {
    /// Straight color.
    pub color: [f32; 3],
    /// Standard deviation in pixels, 0 to 200.
    pub blur: f32,
    /// 0 to 4.
    pub strength: f32,
    /// 0 to 1.
    pub opacity: f32,
}

/// `outline`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutlineParams {
    /// Straight color.
    pub color: [f32; 3],
    /// Pixels, 0 to 32.
    pub width: f32,
    /// 0 to 1.
    pub opacity: f32,
}

/// The table of a `lut` effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LutRef<'a> {
    /// The `.cube` file. `None` when the document has no such asset.
    pub asset: Option<&'a Asset>,
    /// 0 to 1, above zero.
    pub intensity: f32,
}

/// The picture that masks an element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskRef<'a> {
    /// The mask's source.
    pub source_id: &'a SourceId,
    /// The picture of an image source. `None` when the source is not one, or has no asset.
    pub asset: Option<&'a Asset>,
    /// Keeps what the picture does not cover.
    pub inverted: bool,
}

/// `value` clamped to `[low, high]`; `None` when it is not finite, which turns the effect off.
#[expect(clippy::cast_possible_truncation, reason = "GPU math is f32")]
fn param(value: f64, low: f64, high: f64) -> Option<f32> {
    value.is_finite().then(|| value.clamp(low, high) as f32)
}

/// `#rrggbb` as 0..1, as Studio's `parseHexColor` reads the colors of effects; `None` for anything else.
fn hex(text: &str) -> Option<[f32; 3]> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| Some(f32::from(u8::from_str_radix(&digits[at..at + 2], 16).ok()?) / 255.0);
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// The effects of `element` that change its picture, as Studio's preview applies them: of each
/// type the first enabled one. A mask counts only in `alpha` mode.
pub fn live_effects<'a>(project: &'a Project, element: &'a SceneElement) -> LiveEffects<'a> {
    let mut live = LiveEffects::default();
    let mut seen = Vec::new();
    for effect in element.effects.iter().filter(|effect| counts(effect)) {
        let kind = type_name(&effect.kind);
        if seen.contains(&kind) {
            continue;
        }
        seen.push(kind);
        apply(&mut live, project, &effect.kind);
    }
    live
}

/// Whether `effect` can be the one of its type that is drawn.
fn counts(effect: &ElementEffect) -> bool {
    effect.enabled && !matches!(&effect.kind, EffectKind::Mask(mask) if mask.mode != MaskMode::Alpha)
}

/// Puts `kind` into `live`, unless it changes nothing or has a parameter that is not a number
/// or a color that is not `#rrggbb`.
fn apply<'a>(live: &mut LiveEffects<'a>, project: &'a Project, kind: &'a EffectKind) {
    match kind {
        EffectKind::ChromaKey(key) => live.chroma_key = ChromaKeyParams::live(key),
        EffectKind::LumaKey(key) => live.luma_key = LumaKeyParams::live(key),
        EffectKind::ColorCorrection(color) => live.color = ColorParams::live(color),
        EffectKind::Lut(lut) => live.lut = LutRef::live(project, lut),
        EffectKind::Duotone(duotone) => live.duotone = DuotoneParams::live(duotone),
        EffectKind::Sharpen(sharpen) => {
            live.sharpen = param(sharpen.strength, 0.0, 2.0).filter(|strength| *strength > 0.0);
        }
        EffectKind::Pixelate(pixelate) => live.pixelate = block_side(pixelate.size),
        EffectKind::Blur(blur) => {
            live.blur = (blur.radius.is_finite() && blur.radius > 0.0).then(|| blur.radius.min(200.0));
        }
        EffectKind::Vignette(vignette) => live.vignette = VignetteParams::live(vignette),
        EffectKind::Feather(feather) => {
            live.feather = param(feather.amount, 0.0, 500.0).filter(|amount| *amount > 0.0);
        }
        EffectKind::Mask(mask) => live.mask = Some(MaskRef::live(project, mask)),
        EffectKind::Shadow(shadow) => live.shadow = ShadowParams::live(shadow),
        EffectKind::Glow(glow) => live.glow = GlowParams::live(glow),
        EffectKind::Outline(outline) => live.outline = OutlineParams::live(outline),
        EffectKind::BackdropBlur(backdrop) => {
            live.backdrop_blur = param(backdrop.radius, 0.0, 200.0).filter(|radius| *radius > 0.0);
        }
        EffectKind::Unknown { .. } => {}
    }
}

/// The side of a `pixelate` block in whole pixels, when it is more than the pixel itself.
fn block_side(size: f64) -> Option<u32> {
    let size = param(size, 1.0, 256.0)?.round();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "1 to 256")]
    let size = size as u32;
    (size > 1).then_some(size)
}

impl ChromaKeyParams {
    fn live(key: &ChromaKey) -> Option<Self> {
        Some(Self {
            key: hex(&key.key_color)?,
            similarity: param(key.similarity, 0.0, 1.0)?,
            smoothness: param(key.smoothness, 0.0, 1.0)?,
            spill: param(key.spill, 0.0, 1.0)?,
            by_color: match key.mode {
                ChromaKeyMode::Chroma => false,
                ChromaKeyMode::Color => true,
                ChromaKeyMode::Unknown => return None,
            },
        })
    }
}

impl LumaKeyParams {
    fn live(key: &LumaKey) -> Option<Self> {
        Some(Self {
            threshold: param(key.threshold, 0.0, 1.0)?,
            smoothness: param(key.smoothness, 0.0, 1.0)?,
            inverted: key.inverted,
        })
    }
}

impl ColorParams {
    /// `None` also for the values that change nothing.
    fn live(color: &ColorCorrection) -> Option<Self> {
        let neutral = Self {
            brightness: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            hue: 0.0,
            gamma: 1.0,
            temperature: 0.0,
        };
        let params = Self {
            brightness: param(color.brightness, -1.0, 1.0)?,
            contrast: param(color.contrast, -1.0, 1.0)?,
            saturation: param(color.saturation, -1.0, 1.0)?,
            hue: param(color.hue, -180.0, 180.0)?,
            gamma: param(color.gamma, 0.1, 3.0)?,
            temperature: param(color.temperature, -1.0, 1.0)?,
        };
        (params != neutral).then_some(params)
    }
}

impl DuotoneParams {
    fn live(duotone: &Duotone) -> Option<Self> {
        let params = Self {
            shadow: hex(&duotone.shadow_color)?,
            highlight: hex(&duotone.highlight_color)?,
            amount: param(duotone.amount, 0.0, 1.0)?,
        };
        (params.amount > 0.0).then_some(params)
    }
}

impl VignetteParams {
    fn live(vignette: &Vignette) -> Option<Self> {
        let params = Self {
            strength: param(vignette.strength, 0.0, 1.0)?,
            size: param(vignette.size, 0.0, 1.0)?,
            softness: param(vignette.softness, 0.0, 1.0)?,
        };
        (params.strength > 0.0).then_some(params)
    }
}

impl<'a> LutRef<'a> {
    fn live(project: &'a Project, lut: &'a Lut) -> Option<Self> {
        let asset_id = lut.asset_id.as_ref()?;
        let intensity = param(lut.intensity, 0.0, 1.0).filter(|intensity| *intensity > 0.0)?;
        Some(Self {
            asset: project.asset(asset_id),
            intensity,
        })
    }
}

impl<'a> MaskRef<'a> {
    fn live(project: &'a Project, mask: &'a Mask) -> Self {
        let asset = project.source(&mask.source_id).and_then(|source| match &source.kind {
            SourceKind::Image(image) => project.asset(&image.asset_id),
            _ => None,
        });
        Self {
            source_id: &mask.source_id,
            asset,
            inverted: mask.inverted,
        }
    }
}

impl ShadowParams {
    fn live(shadow: &Shadow) -> Option<Self> {
        let params = Self {
            color: hex(&shadow.color)?,
            offset: [
                param(shadow.offset_x, -500.0, 500.0)?,
                param(shadow.offset_y, -500.0, 500.0)?,
            ],
            blur: param(shadow.blur, 0.0, 200.0)?,
            opacity: param(shadow.opacity, 0.0, 1.0)?,
        };
        (params.opacity > 0.0).then_some(params)
    }
}

impl GlowParams {
    fn live(glow: &Glow) -> Option<Self> {
        let params = Self {
            color: hex(&glow.color)?,
            blur: param(glow.blur, 0.0, 200.0)?,
            strength: param(glow.strength, 0.0, 4.0)?,
            opacity: param(glow.opacity, 0.0, 1.0)?,
        };
        (params.opacity > 0.0 && params.strength > 0.0).then_some(params)
    }
}

impl OutlineParams {
    fn live(outline: &Outline) -> Option<Self> {
        let params = Self {
            color: hex(&outline.color)?,
            width: param(outline.width, 0.0, 32.0)?,
            opacity: param(outline.opacity, 0.0, 1.0)?,
        };
        (params.opacity > 0.0 && params.width > 0.0).then_some(params)
    }
}

/// The enabled effects Program Output does not draw, by type name.
pub(crate) fn skipped(element: &SceneElement) -> impl Iterator<Item = &str> {
    element
        .effects
        .iter()
        .filter(|effect| effect.enabled)
        .filter(|effect| !counts(effect) || !DRAWN_EFFECTS.contains(&type_name(&effect.kind)))
        .map(|effect| type_name(&effect.kind))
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
        EffectKind::Lut(_) => "lut",
        EffectKind::Duotone(_) => "duotone",
        EffectKind::BackdropBlur(_) => "backdrop-blur",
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

    /// How far the passes of one axis read, in pixels: the two outer taps of each, and a
    /// neighbor for the linear filtering.
    pub(crate) fn reach(&self) -> u32 {
        let taps: f64 = self.passes.iter().map(|step| (2.0 * step).ceil() + 1.0).sum();
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped")]
        let reach = taps.min(1_000_000.0) as u32;
        reach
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
/// of the content inside the frame, snapped outward, then grown by `pad`. `reach` is how far
/// outside the frame content still shows in it, through a shadow or an outline. `None` when
/// nothing of the content is within it.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to the frame"
)]
pub(crate) fn layer_rect(corners: [(f64, f64); 4], reach: u32, pad: u32, frame: Size) -> Option<IRect> {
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
    let reach = f64::from(reach.min(1_000_000));
    let left = (low.0.max(-reach) + snap).floor();
    let top = (low.1.max(-reach) + snap).floor();
    let right = (high.0.min(frame.width + reach) - snap).ceil();
    let bottom = (high.1.min(frame.height + reach) - snap).ceil();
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
    pub(crate) texture: wgpu::Texture,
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
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = textures.bind(device, &view, "layer");
        Self {
            texture,
            view,
            bind_group,
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Affine;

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
            layer_rect(square, 0, 3, frame),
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
            layer_rect(corners, 0, 0, Size::new(100.0, 100.0)),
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
            layer_rect(corners, 0, 2, frame),
            Some(IRect {
                x: -2,
                y: -2,
                width: 104,
                height: 54
            })
        );
        let outside = [(200.0, 0.0), (210.0, 0.0), (210.0, 10.0), (200.0, 10.0)];
        assert_eq!(layer_rect(outside, 0, 5, frame), None);
    }
}
