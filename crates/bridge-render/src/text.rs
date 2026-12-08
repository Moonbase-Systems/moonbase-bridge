//! Text elements, shaped with `cosmic-text` and drawn with `glyphon` (D10).
//!
//! The glyphs are rasterized once per change of settings or box size, into a texture of the box
//! (or larger, when `overflow` is `visible`). The compositor then draws that texture like a
//! picture, so rotation, opacity, and blend mode stay on the existing quad. Stroke and shadow
//! are left out until stage 8.
//!
//! Line breaks and kerning follow `cosmic-text`, which does not match the browser. The block is
//! placed with the same rules as Studio's `alignTextBlock`.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use bridge_project::{ElementId, FontStyle, FontWeight, TextAlign, TextOverflow, TextSettings, VerticalAlign};
use glyphon::cosmic_text::Align;
use glyphon::{
    Attrs, Buffer, Cache, ColorMode, Family, FontSystem, Metrics, Resolution, Shaping, Style, SwashCache, TextArea,
    TextAtlas, TextBounds, TextRenderer, Viewport, Weight, Wrap,
};

use crate::color::{self, Rgba};
use crate::geometry::Size;
use crate::gpu::FORMAT;
use crate::textures::{KEEP_REVISIONS, TextureLayout};

const INTER: &[u8] = include_bytes!("../assets/fonts/inter.ttf");
const INTER_ITALIC: &[u8] = include_bytes!("../assets/fonts/inter-italic.ttf");
const INTER_BOLD: &[u8] = include_bytes!("../assets/fonts/inter-bold.ttf");
const INTER_BOLD_ITALIC: &[u8] = include_bytes!("../assets/fonts/inter-bold-italic.ttf");
const ROBOTO: &[u8] = include_bytes!("../assets/fonts/roboto.ttf");
const ROBOTO_ITALIC: &[u8] = include_bytes!("../assets/fonts/roboto-italic.ttf");
const ROBOTO_BOLD: &[u8] = include_bytes!("../assets/fonts/roboto-bold.ttf");
const ROBOTO_BOLD_ITALIC: &[u8] = include_bytes!("../assets/fonts/roboto-bold-italic.ttf");
const ARIMO: &[u8] = include_bytes!("../assets/fonts/arimo.ttf");
const ARIMO_ITALIC: &[u8] = include_bytes!("../assets/fonts/arimo-italic.ttf");
const ARIMO_BOLD: &[u8] = include_bytes!("../assets/fonts/arimo-bold.ttf");
const ARIMO_BOLD_ITALIC: &[u8] = include_bytes!("../assets/fonts/arimo-bold-italic.ttf");

/// Extra pixels around the ink so italic and antialiasing are not cut off.
const INK_PAD: f64 = 8.0;

/// Where a text block sits in its box. Studio's `alignTextBlock`.
pub(crate) fn align_text_block(
    align: TextAlign,
    vertical: VerticalAlign,
    box_size: Size,
    block: Size,
    padding: f64,
) -> (f64, f64) {
    let x = match align {
        TextAlign::Center => (box_size.width - block.width) / 2.0,
        TextAlign::Right => box_size.width - padding - block.width,
        TextAlign::Left | TextAlign::Unknown => padding,
    };
    let y = match vertical {
        VerticalAlign::Middle => (box_size.height - block.height) / 2.0,
        VerticalAlign::Bottom => box_size.height - padding - block.height,
        VerticalAlign::Top | VerticalAlign::Unknown => padding,
    };
    (x, y)
}

/// A shaped block: its place in the box, the lines that were kept, and the buffer glyphon draws.
pub(crate) struct LaidText {
    /// Top-left of the block in box pixels.
    pub origin: (f64, f64),
    /// Width of the longest line and `lines * fontSize * lineHeight`.
    pub block: Size,
    /// Visual lines after wrap, `maxLines`, and ellipsis.
    #[cfg_attr(not(test), expect(dead_code, reason = "unit tests check the kept lines"))]
    pub lines: Vec<String>,
    buffer: Buffer,
}

/// Embedded faces plus the system, shared by every compositor in the process.
struct FontBook {
    system: FontSystem,
    unknown: HashSet<String>,
}

impl FontBook {
    fn new() -> Self {
        Self {
            system: FontSystem::new_with_locale_and_db("en-US".to_owned(), shared_database().clone()),
            unknown: HashSet::new(),
        }
    }

    /// Shapes `settings` into `box_size`. `None` when the font size is not a positive number.
    fn layout(&mut self, settings: &TextSettings, box_size: Size) -> Option<LaidText> {
        let font_size = finite_positive(settings.font_size)?;
        let line_height = if settings.line_height.is_finite() && settings.line_height > 0.0 {
            font_size * settings.line_height
        } else {
            font_size
        };
        let attrs = self.attrs(settings);
        let inner_width = (box_size.width - settings.padding * 2.0).max(1.0);
        let mut buffer = Buffer::new(
            &mut self.system,
            Metrics::new(f32_from(font_size), f32_from(line_height)),
        );
        buffer.set_wrap(if settings.wrap { Wrap::WordOrGlyph } else { Wrap::None });
        buffer.set_size(settings.wrap.then(|| f32_from(inner_width)), None);
        buffer.set_text(&settings.text, &attrs, Shaping::Advanced, Some(Align::Left));
        buffer.shape_until_scroll(&mut self.system, false);

        let mut lines: Vec<String> = buffer.layout_runs().map(|run| line_string(&run)).collect();
        let limit = line_limit(settings, box_size.height, line_height);
        if lines.len() > limit {
            lines.truncate(limit);
            if settings.overflow == TextOverflow::Ellipsis
                && let Some(last) = lines.last_mut()
            {
                *last = format!("{}…", last.trim_end());
            }
        }

        let joined = lines.join("\n");
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, None);
        buffer.set_text(
            &joined,
            &attrs,
            Shaping::Advanced,
            Some(text_align(settings.text_align)),
        );
        buffer.shape_until_scroll(&mut self.system, false);

        let block_width = buffer
            .layout_runs()
            .map(|run| f64::from(run.line_w))
            .fold(0.0, f64::max);
        let block = Size::new(block_width, count_as_f64(lines.len()) * line_height);
        let origin = align_text_block(
            settings.text_align,
            settings.vertical_align,
            box_size,
            block,
            settings.padding,
        );
        Some(LaidText {
            origin,
            block,
            lines,
            buffer,
        })
    }

    fn attrs(&mut self, settings: &TextSettings) -> Attrs<'static> {
        let mut attrs = Attrs::new()
            .family(Family::Name(self.family(&settings.font_family)))
            .weight(font_weight(&settings.font_weight))
            .style(font_style(settings.font_style));
        // cosmic-text tracks in em. Studio's `letterSpacing` is pixels.
        if settings.letter_spacing.is_finite() && settings.letter_spacing != 0.0 && settings.font_size > 0.0 {
            attrs = attrs.letter_spacing(f32_from(settings.letter_spacing / settings.font_size));
        }
        attrs
    }

    /// `Inter` and `Roboto` are the embedded files. `Arial` is the system face, else Arimo.
    /// Anything else is Roboto, with one warning per name.
    fn family(&mut self, requested: &str) -> &'static str {
        match requested.trim().to_ascii_lowercase().as_str() {
            "inter" => "Inter",
            "roboto" => "Roboto",
            "arial" => {
                if has_family(self.system.db(), "Arial") {
                    "Arial"
                } else {
                    "Arimo"
                }
            }
            _ => {
                if self.unknown.insert(requested.to_owned()) {
                    tracing::warn!(family = requested, "unknown font family, using Roboto");
                }
                "Roboto"
            }
        }
    }
}

fn shared_database() -> &'static glyphon::fontdb::Database {
    static DATABASE: OnceLock<glyphon::fontdb::Database> = OnceLock::new();
    DATABASE.get_or_init(|| {
        let mut database = glyphon::fontdb::Database::new();
        for bytes in [
            INTER,
            INTER_ITALIC,
            INTER_BOLD,
            INTER_BOLD_ITALIC,
            ROBOTO,
            ROBOTO_ITALIC,
            ROBOTO_BOLD,
            ROBOTO_BOLD_ITALIC,
            ARIMO,
            ARIMO_ITALIC,
            ARIMO_BOLD,
            ARIMO_BOLD_ITALIC,
        ] {
            database.load_font_data(bytes.to_vec());
        }
        database.load_system_fonts();
        let duplicates: Vec<_> = database
            .faces()
            .filter(|face| {
                let embedded = face
                    .families
                    .iter()
                    .any(|(name, _)| matches!(name.as_str(), "Inter" | "Roboto" | "Arimo"));
                embedded && !matches!(face.source, glyphon::fontdb::Source::Binary(_))
            })
            .map(|face| face.id)
            .collect();
        for id in duplicates {
            database.remove_face(id);
        }
        database
    })
}

fn has_family(database: &glyphon::fontdb::Database, name: &str) -> bool {
    database
        .faces()
        .any(|face| face.families.iter().any(|(family, _)| family == name))
}

fn font_style(style: FontStyle) -> Style {
    match style {
        FontStyle::Italic => Style::Italic,
        FontStyle::Normal | FontStyle::Unknown => Style::Normal,
    }
}

fn text_align(align: TextAlign) -> Align {
    match align {
        TextAlign::Center => Align::Center,
        TextAlign::Right => Align::Right,
        TextAlign::Left | TextAlign::Unknown => Align::Left,
    }
}

/// Nearest hundred from 100 to 900. `bold` is 700, any other word is 400. Studio's `toFontWeight`.
fn font_weight(weight: &FontWeight) -> Weight {
    let number = match weight {
        FontWeight::Number(value) if value.is_finite() => *value,
        FontWeight::Named(name) => match name.trim().to_ascii_lowercase().as_str() {
            "bold" => 700.0,
            "normal" => 400.0,
            other => other.parse::<f64>().unwrap_or(400.0),
        },
        FontWeight::Number(_) => 400.0,
    };
    let steps = if number.is_finite() {
        (number / 100.0).round().clamp(1.0, 9.0)
    } else {
        4.0
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 100..=900"
    )]
    Weight((steps * 100.0) as u16)
}

fn line_limit(settings: &TextSettings, box_height: f64, line_height: f64) -> usize {
    let by_height = match settings.overflow {
        TextOverflow::Visible => usize::MAX,
        TextOverflow::Clip | TextOverflow::Ellipsis | TextOverflow::Unknown => {
            let inner = (box_height - settings.padding * 2.0).max(0.0);
            let fitting = if line_height > 0.0 {
                (inner / line_height).floor()
            } else {
                1.0
            };
            usize_from(fitting).max(1)
        }
    };
    by_height.min(settings.max_lines.map_or(usize::MAX, |lines| lines as usize))
}

fn line_string(run: &glyphon::LayoutRun<'_>) -> String {
    let Some(start) = run.glyphs.iter().map(|glyph| glyph.start).min() else {
        return String::new();
    };
    let end = run.glyphs.iter().map(|glyph| glyph.end).max().unwrap_or(start);
    run.text.get(start..end).unwrap_or("").to_owned()
}

/// Underline and strikethrough in buffer pixels, matching Studio's placement.
fn decorations(laid: &LaidText, font_size: f64, settings: &TextSettings) -> Vec<[f32; 4]> {
    if !settings.underline && !settings.strikethrough {
        return Vec::new();
    }
    let thickness = f32_from((font_size / 15.0).max(1.0));
    let mut rects = Vec::new();
    for run in laid.buffer.layout_runs() {
        if run.glyphs.is_empty() || run.line_w <= 0.0 {
            continue;
        }
        let left = run.glyphs.iter().map(|glyph| glyph.x).fold(f32::INFINITY, f32::min);
        let ascent = (run.line_y - run.line_top).max(0.0);
        if settings.underline {
            rects.push([left, run.line_top + ascent + thickness, run.line_w, thickness]);
        }
        if settings.strikethrough {
            rects.push([left, run.line_top + ascent * 0.65, run.line_w, thickness]);
        }
    }
    rects
}

fn paints(settings: &TextSettings) -> bool {
    let background = settings.background_color.is_some() && settings.background_opacity > 0.0;
    background || !settings.text.is_empty()
}

fn finite_positive(value: f64) -> Option<f64> {
    (value.is_finite() && value > 0.0).then_some(value)
}

fn count_as_f64(value: usize) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "a line count")]
    {
        value as f64
    }
}

fn f32_from(value: f64) -> f32 {
    #[expect(clippy::cast_possible_truncation, reason = "text metrics are f32")]
    {
        value as f32
    }
}

fn usize_from(value: f64) -> usize {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a line count")]
    {
        value.min(1_000_000.0) as usize
    }
}

/// Where the texture's top-left sits in the box, and its pixel size.
pub(crate) struct Placement {
    pub(crate) origin: (f64, f64),
    pub(crate) size: (f64, f64),
}

struct Entry {
    key: u64,
    bind_group: wgpu::BindGroup,
    placement: Placement,
    last_used: u64,
}

/// One glyph atlas and the text textures of one compositor.
pub(crate) struct TextLayer {
    fonts: FontBook,
    swash: SwashCache,
    atlas: TextAtlas,
    renderer: TextRenderer,
    viewport: Viewport,
    fill: FillPipeline,
    entries: HashMap<ElementId, Entry>,
    warned: HashSet<(ElementId, &'static str)>,
    revision: u64,
    /// Counts revision changes; see `Textures`.
    generation: u64,
    max_side: u32,
}

impl std::fmt::Debug for TextLayer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TextLayer")
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl TextLayer {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, max_side: u32) -> Self {
        let glyph_cache = Cache::new(device);
        let viewport = Viewport::new(device, &glyph_cache);
        let mut atlas = TextAtlas::with_color_mode(device, queue, &glyph_cache, FORMAT, ColorMode::Web);
        let renderer = TextRenderer::new(&mut atlas, device, wgpu::MultisampleState::default(), None);
        Self {
            fonts: FontBook::new(),
            swash: SwashCache::new(),
            atlas,
            renderer,
            viewport,
            fill: FillPipeline::new(device),
            entries: HashMap::new(),
            warned: HashSet::new(),
            revision: 0,
            generation: 0,
            max_side,
        }
    }

    /// Drops textures nobody has drawn for [`KEEP_REVISIONS`] document revisions.
    pub(crate) fn begin_frame(&mut self, revision: u64) {
        if revision == self.revision {
            return;
        }
        self.revision = revision;
        self.generation += 1;
        let generation = self.generation;
        self.entries
            .retain(|_, entry| generation - entry.last_used < KEEP_REVISIONS);
    }

    /// Stroke and shadow are skipped. The warning is once per element, not once per frame.
    pub(crate) fn warn_skipped(&mut self, id: &ElementId, settings: &TextSettings) {
        if settings.stroke_color.is_some() && settings.stroke_width > 0.0 {
            self.warn_once(
                id,
                "stroke",
                "text stroke is not drawn yet; it arrives with blur in stage 8",
            );
        }
        if settings.shadow.is_some() {
            self.warn_once(
                id,
                "shadow",
                "text shadow is not drawn yet; it arrives with blur in stage 8",
            );
        }
    }

    /// The texture for this element, rebuilt when the settings or the box change.
    pub(crate) fn place(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &TextureLayout,
        id: &ElementId,
        settings: &TextSettings,
        box_size: Size,
    ) -> Option<Placement> {
        if !paints(settings) || !box_size.is_valid() || finite_positive(settings.font_size).is_none() {
            self.entries.remove(id);
            return None;
        }
        let key = cache_key(settings, box_size);
        if let Some(entry) = self.entries.get_mut(id)
            && entry.key == key
        {
            entry.last_used = self.generation;
            return Some(Placement {
                origin: entry.placement.origin,
                size: entry.placement.size,
            });
        }
        let entry = self.rasterize(device, queue, textures, id, settings, box_size)?;
        let placement = Placement {
            origin: entry.placement.origin,
            size: entry.placement.size,
        };
        self.entries.insert(id.clone(), entry);
        Some(placement)
    }

    pub(crate) fn bind_group(&self, id: &ElementId) -> Option<&wgpu::BindGroup> {
        self.entries.get(id).map(|entry| &entry.bind_group)
    }

    fn warn_once(&mut self, id: &ElementId, kind: &'static str, message: &'static str) {
        if self.warned.insert((id.clone(), kind)) {
            tracing::warn!(element = %id, "{message}");
        }
    }

    fn rasterize(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &TextureLayout,
        id: &ElementId,
        settings: &TextSettings,
        box_size: Size,
    ) -> Option<Entry> {
        let laid = self.fonts.layout(settings, box_size)?;
        let sheet = self.sheet(id, settings, box_size, &laid);
        self.paint(device, queue, textures, cache_key(settings, box_size), &laid, &sheet)
    }

    fn sheet(&mut self, id: &ElementId, settings: &TextSettings, box_size: Size, laid: &LaidText) -> Sheet {
        let bars = decorations(laid, settings.font_size, settings);
        let (origin, width, height) = texture_size(laid, &bars, settings, box_size, self.max_side);
        let base_x = f32_from(laid.origin.0 - origin.0);
        let base_y = f32_from(laid.origin.1 - origin.1);
        let mut under = Vec::new();
        if let Some(color) = background_color(settings) {
            under.push(FillRect {
                rect: [
                    f32_from(-origin.0),
                    f32_from(-origin.1),
                    f32_from(box_size.width),
                    f32_from(box_size.height),
                ],
                color,
            });
        } else if settings.background_color.is_some() && settings.background_opacity > 0.0 {
            self.warn_once(id, "background", "text background color does not parse, drawing none");
        }
        let text_color = text_color(settings).unwrap_or_else(|| {
            self.warn_once(id, "color", "text color does not parse, drawing nothing");
            Rgba::TRANSPARENT.to_array()
        });
        let over = bars
            .into_iter()
            .map(|rect| FillRect {
                rect: [base_x + rect[0], base_y + rect[1], rect[2], rect[3]],
                color: text_color,
            })
            .collect();
        Sheet {
            origin,
            width,
            height,
            base_x,
            base_y,
            under,
            over,
            text_color,
        }
    }

    fn paint(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &TextureLayout,
        key: u64,
        laid: &LaidText,
        sheet: &Sheet,
    ) -> Option<Entry> {
        let (width, height) = (sheet.width, sheet.height);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("text"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.viewport.update(queue, Resolution { width, height });
        let area = [TextArea {
            buffer: &laid.buffer,
            left: sheet.base_x,
            top: sheet.base_y,
            scale: 1.0,
            bounds: TextBounds {
                left: 0,
                top: 0,
                right: i32_from(width),
                bottom: i32_from(height),
            },
            default_color: glyphon_color(sheet.text_color),
            custom_glyphs: &[],
        }];
        if let Err(error) = self.prepare(device, queue, &area) {
            tracing::warn!(%error, "text glyphs were not prepared");
            return None;
        }
        let under_fill = self.fill.upload(device, queue, &sheet.under, width, height);
        let over_fill = self.fill.upload(device, queue, &sheet.over, width, height);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("text") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("text"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
            });
            if let Some(fill) = &under_fill {
                self.fill.paint(&mut pass, fill);
            }
            if let Err(error) = self.renderer.render(&self.atlas, &self.viewport, &mut pass) {
                tracing::warn!(%error, "text glyphs were not drawn");
                return None;
            }
            if let Some(fill) = &over_fill {
                self.fill.paint(&mut pass, fill);
            }
        }
        queue.submit([encoder.finish()]);
        Some(Entry {
            key,
            bind_group: textures.bind(device, &view, "text"),
            placement: Placement {
                origin: sheet.origin,
                size: (f64::from(width), f64::from(height)),
            },
            last_used: self.generation,
        })
    }

    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        areas: &[TextArea<'_>],
    ) -> Result<(), glyphon::PrepareError> {
        let prepare = |layer: &mut Self| {
            layer.renderer.prepare(
                device,
                queue,
                &mut layer.fonts.system,
                &mut layer.atlas,
                &layer.viewport,
                areas.iter().cloned(),
                &mut layer.swash,
            )
        };
        match prepare(self) {
            Err(glyphon::PrepareError::AtlasFull) => {
                self.atlas.trim();
                prepare(self)
            }
            other => other,
        }
    }
}

/// The texture covers the box. `visible` also covers ink that sticks out of it.
fn texture_size(
    laid: &LaidText,
    bars: &[[f32; 4]],
    settings: &TextSettings,
    box_size: Size,
    limit: u32,
) -> ((f64, f64), u32, u32) {
    if settings.overflow != TextOverflow::Visible {
        return (
            (0.0, 0.0),
            side_pixels(box_size.width, limit),
            side_pixels(box_size.height, limit),
        );
    }
    let mut min_x = 0.0_f64.min(laid.origin.0 - INK_PAD);
    let mut min_y = 0.0_f64.min(laid.origin.1 - INK_PAD);
    let mut max_x = box_size.width.max(laid.origin.0 + laid.block.width + INK_PAD);
    let mut max_y = box_size.height.max(laid.origin.1 + laid.block.height + INK_PAD);
    for rect in bars {
        let x = laid.origin.0 + f64::from(rect[0]);
        let y = laid.origin.1 + f64::from(rect[1]);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + f64::from(rect[2]));
        max_y = max_y.max(y + f64::from(rect[3]));
    }
    let (origin_x, width) = window(min_x, max_x, limit);
    let (origin_y, height) = window(min_y, max_y, limit);
    ((origin_x, origin_y), width, height)
}

fn window(min: f64, max: f64, limit: u32) -> (f64, u32) {
    let start = min.floor();
    let end = max.ceil().max(start + 1.0);
    (start, side_pixels(end - start, limit))
}

fn side_pixels(value: f64, limit: u32) -> u32 {
    let side = value.ceil().clamp(1.0, f64::from(limit.max(1)));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to the texture limit"
    )]
    {
        side as u32
    }
}

fn i32_from(value: u32) -> i32 {
    #[expect(clippy::cast_possible_wrap, reason = "texture sides stay far below 2^31")]
    {
        value as i32
    }
}

fn background_color(settings: &TextSettings) -> Option<[f32; 4]> {
    let css = settings.background_color.as_deref()?;
    if settings.background_opacity <= 0.0 {
        return None;
    }
    color::parse(css).map(|color| color.with_opacity(f32_from(settings.background_opacity)).to_array())
}

fn text_color(settings: &TextSettings) -> Option<[f32; 4]> {
    color::parse(&settings.color).map(Rgba::to_array)
}

fn glyphon_color(color: [f32; 4]) -> glyphon::Color {
    // Glyphon blends straight alpha. The channels here are premultiplied, so recover the
    // straight color. Opaque black stays black.
    let alpha = color[3];
    if alpha <= f32::EPSILON {
        return glyphon::Color::rgba(0, 0, 0, 0);
    }
    let straight = |channel: f32| (channel / alpha).clamp(0.0, 1.0);
    glyphon::Color::rgba(
        byte(straight(color[0])),
        byte(straight(color[1])),
        byte(straight(color[2])),
        byte(alpha),
    )
}

fn byte(channel: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to a byte"
    )]
    {
        (channel.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}

fn cache_key(settings: &TextSettings, box_size: Size) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    settings.text.hash(&mut hasher);
    settings.font_family.hash(&mut hasher);
    settings.font_size.to_bits().hash(&mut hasher);
    match &settings.font_weight {
        FontWeight::Number(value) => (0u8, value.to_bits()).hash(&mut hasher),
        FontWeight::Named(name) => (1u8, name).hash(&mut hasher),
    }
    style_tag(settings.font_style).hash(&mut hasher);
    align_tag(settings.text_align).hash(&mut hasher);
    vertical_tag(settings.vertical_align).hash(&mut hasher);
    settings.line_height.to_bits().hash(&mut hasher);
    settings.letter_spacing.to_bits().hash(&mut hasher);
    settings.wrap.hash(&mut hasher);
    overflow_tag(settings.overflow).hash(&mut hasher);
    settings.max_lines.hash(&mut hasher);
    settings.background_color.hash(&mut hasher);
    settings.background_opacity.to_bits().hash(&mut hasher);
    settings.padding.to_bits().hash(&mut hasher);
    settings.underline.hash(&mut hasher);
    settings.strikethrough.hash(&mut hasher);
    box_size.width.to_bits().hash(&mut hasher);
    box_size.height.to_bits().hash(&mut hasher);
    hasher.finish()
}

fn style_tag(style: FontStyle) -> u8 {
    match style {
        FontStyle::Normal => 0,
        FontStyle::Italic => 1,
        FontStyle::Unknown => 2,
    }
}

fn align_tag(align: TextAlign) -> u8 {
    match align {
        TextAlign::Left => 0,
        TextAlign::Center => 1,
        TextAlign::Right => 2,
        TextAlign::Unknown => 3,
    }
}

fn vertical_tag(align: VerticalAlign) -> u8 {
    match align {
        VerticalAlign::Top => 0,
        VerticalAlign::Middle => 1,
        VerticalAlign::Bottom => 2,
        VerticalAlign::Unknown => 3,
    }
}

fn overflow_tag(overflow: TextOverflow) -> u8 {
    match overflow {
        TextOverflow::Clip => 0,
        TextOverflow::Ellipsis => 1,
        TextOverflow::Visible => 2,
        TextOverflow::Unknown => 3,
    }
}

struct Sheet {
    origin: (f64, f64),
    width: u32,
    height: u32,
    base_x: f32,
    base_y: f32,
    under: Vec<FillRect>,
    over: Vec<FillRect>,
    text_color: [f32; 4],
}

struct FillRect {
    rect: [f32; 4],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FillUniform {
    rect: [f32; 4],
    color: [f32; 4],
    size: [f32; 4],
}

struct FillPipeline {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    stride: u64,
}

impl FillPipeline {
    fn new(device: &wgpu::Device) -> Self {
        let block = size_of::<FillUniform>() as u64;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("text-fill"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: std::num::NonZeroU64::new(block),
                },
                count: None,
            }],
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("fill.wgsl"));
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("text-fill"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("text-fill"),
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
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let stride = block.next_multiple_of(u64::from(device.limits().min_uniform_buffer_offset_alignment));
        Self {
            layout,
            pipeline,
            stride,
        }
    }

    /// Uploads `rects` before a render pass records them.
    fn upload(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        rects: &[FillRect],
        width: u32,
        height: u32,
    ) -> Option<PreparedFill> {
        if rects.is_empty() {
            return None;
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("text-fill"),
            size: self.stride * u64::try_from(rects.len()).unwrap_or(0),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let size = [f32_from(f64::from(width)), f32_from(f64::from(height)), 0.0, 0.0];
        for (index, rect) in rects.iter().enumerate() {
            let uniform = FillUniform {
                rect: rect.rect,
                color: rect.color,
                size,
            };
            let offset = u64::try_from(index).unwrap_or(0) * self.stride;
            queue.write_buffer(&buffer, offset, bytemuck::bytes_of(&uniform));
        }
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("text-fill"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: std::num::NonZeroU64::new(size_of::<FillUniform>() as u64),
                }),
            }],
        });
        Some(PreparedFill {
            bind,
            count: rects.len(),
        })
    }

    fn paint(&self, pass: &mut wgpu::RenderPass<'_>, prepared: &PreparedFill) {
        pass.set_pipeline(&self.pipeline);
        for index in 0..prepared.count {
            let offset = u64::try_from(index).unwrap_or(0) * self.stride;
            #[expect(clippy::cast_possible_truncation, reason = "a handful of rectangles")]
            pass.set_bind_group(0, &prepared.bind, &[offset as u32]);
            pass.draw(0..6, 0..1);
        }
    }
}

struct PreparedFill {
    bind: wgpu::BindGroup,
    count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    use bridge_project::{TextOverflow, TextSizing};

    fn sample(text: &str, family: &str) -> TextSettings {
        TextSettings {
            text: text.to_owned(),
            font_family: family.to_owned(),
            font_size: 32.0,
            font_weight: FontWeight::Number(400.0),
            font_style: FontStyle::Normal,
            color: "#ffffff".to_owned(),
            text_align: TextAlign::Left,
            vertical_align: VerticalAlign::Top,
            line_height: 1.2,
            letter_spacing: 0.0,
            wrap: true,
            overflow: TextOverflow::Clip,
            max_lines: None,
            background_color: None,
            background_opacity: 0.0,
            padding: 0.0,
            stroke_color: None,
            stroke_width: 0.0,
            shadow: None,
            underline: false,
            strikethrough: false,
            sizing: TextSizing::Fixed,
        }
    }

    #[test]
    fn align_text_block_matches_studio() {
        let box_size = Size::new(300.0, 100.0);
        let block = Size::new(100.0, 40.0);
        let cases = [
            (TextAlign::Left, VerticalAlign::Top, (8.0, 8.0)),
            (TextAlign::Center, VerticalAlign::Top, (100.0, 8.0)),
            (TextAlign::Right, VerticalAlign::Top, (192.0, 8.0)),
            (TextAlign::Left, VerticalAlign::Middle, (8.0, 30.0)),
            (TextAlign::Center, VerticalAlign::Middle, (100.0, 30.0)),
            (TextAlign::Right, VerticalAlign::Middle, (192.0, 30.0)),
            (TextAlign::Left, VerticalAlign::Bottom, (8.0, 52.0)),
            (TextAlign::Center, VerticalAlign::Bottom, (100.0, 52.0)),
            (TextAlign::Right, VerticalAlign::Bottom, (192.0, 52.0)),
        ];
        for (align, vertical, want) in cases {
            assert_eq!(align_text_block(align, vertical, box_size, block, 8.0), want);
        }
    }

    #[test]
    fn weight_rounds_like_studio() {
        assert_eq!(font_weight(&FontWeight::Number(400.0)), Weight(400));
        assert_eq!(font_weight(&FontWeight::Number(650.0)), Weight(700));
        assert_eq!(font_weight(&FontWeight::Named("bold".to_owned())), Weight(700));
        assert_eq!(font_weight(&FontWeight::Named("heavy".to_owned())), Weight(400));
        assert_eq!(font_weight(&FontWeight::Named("650".to_owned())), Weight(700));
    }

    #[test]
    fn wraps_limits_lines_and_ellipsis() {
        let mut fonts = FontBook::new();
        let wide = Size::new(800.0, 400.0);
        let mut three = sample("alpha\nbeta\ngamma", "Roboto");
        three.max_lines = Some(2);
        let clipped = fonts.layout(&three, wide).expect("layout");
        assert_eq!(clipped.lines, ["alpha", "beta"]);

        three.overflow = TextOverflow::Ellipsis;
        let ellipsis = fonts.layout(&three, wide).expect("layout");
        assert_eq!(ellipsis.lines, ["alpha", "beta…"]);

        three.overflow = TextOverflow::Visible;
        three.max_lines = None;
        three.line_height = 1.0;
        let short = Size::new(800.0, 10.0);
        let visible = fonts.layout(&three, short).expect("layout");
        assert_eq!(visible.lines.len(), 3, "visible ignores the box height");

        let mut word = sample("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "Roboto");
        word.font_size = 40.0;
        word.wrap = true;
        let wrapped = fonts.layout(&word, Size::new(50.0, 400.0)).expect("layout");
        assert!(wrapped.lines.len() > 1, "a long word breaks: {:?}", wrapped.lines);

        word.wrap = false;
        word.overflow = TextOverflow::Visible;
        let unwrapped = fonts.layout(&word, Size::new(50.0, 40.0)).expect("layout");
        assert_eq!(unwrapped.lines.len(), 1);
    }

    #[test]
    fn letter_spacing_is_pixels_not_em() {
        let mut fonts = FontBook::new();
        let mut tight = sample("II", "Roboto");
        tight.font_size = 40.0;
        tight.wrap = false;
        let plain = fonts.layout(&tight, Size::new(400.0, 80.0)).expect("layout");
        tight.letter_spacing = 20.0;
        let spaced = fonts.layout(&tight, Size::new(400.0, 80.0)).expect("layout");
        let extra = spaced.block.width - plain.block.width;
        assert!(
            (15.0..80.0).contains(&extra),
            "spacing of 20px changed the width by {extra}, plain {} spaced {}",
            plain.block.width,
            spaced.block.width
        );
    }

    #[test]
    fn unknown_family_is_roboto_and_arial_falls_back_without_a_system_face() {
        let mut fonts = FontBook::new();
        let unknown = fonts
            .layout(&sample("A", "Comic Sans"), Size::new(200.0, 80.0))
            .expect("layout");
        assert_eq!(family_of(&fonts, &unknown), "Roboto");
        let again = fonts
            .layout(&sample("A", "Comic Sans"), Size::new(200.0, 80.0))
            .expect("layout");
        assert_eq!(family_of(&fonts, &again), "Roboto");

        let arial = fonts
            .layout(&sample("A", "Arial"), Size::new(200.0, 80.0))
            .expect("layout");
        let family = family_of(&fonts, &arial);
        assert!(family == "Arial" || family == "Arimo", "{family}");

        let inter = fonts
            .layout(&sample("A", "Inter"), Size::new(200.0, 80.0))
            .expect("layout");
        assert_eq!(family_of(&fonts, &inter), "Inter");

        let mut heavy = sample("A", "Roboto");
        heavy.font_weight = FontWeight::Number(700.0);
        let bold = fonts.layout(&heavy, Size::new(200.0, 80.0)).expect("layout");
        assert_eq!(weight_of(&fonts, &bold), 700);
    }

    fn weight_of(fonts: &FontBook, laid: &LaidText) -> u16 {
        let id = laid
            .buffer
            .layout_runs()
            .next()
            .and_then(|run| run.glyphs.first())
            .expect("glyph")
            .font_id;
        fonts.system.db().face(id).expect("face").weight.0
    }

    fn family_of(fonts: &FontBook, laid: &LaidText) -> String {
        let id = laid
            .buffer
            .layout_runs()
            .next()
            .and_then(|run| run.glyphs.first())
            .expect("glyph")
            .font_id;
        fonts
            .system
            .db()
            .face(id)
            .and_then(|face| face.families.first().map(|(name, _)| name.clone()))
            .expect("family")
    }
}
