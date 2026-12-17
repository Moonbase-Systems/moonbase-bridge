//! The ink of a text block besides its glyphs: the outline, and the quads that put ink and its
//! shadow into the text texture.
//!
//! The outline is a real stroke of each glyph's path, rasterized on the CPU: centered on the
//! outline, with miter joins up to 10 and butt caps, as the canvas `strokeText` behind Pixi
//! draws it. It goes under the fill.

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use zeno::{Cap, Command, Join, Mask, Stroke, Transform};

use crate::gpu::FORMAT;
use crate::textures::TextureLayout;

/// The canvas miter limit Pixi strokes text with.
const MITER_LIMIT: f32 = 10.0;

/// Adds the stroke of one glyph outline to `coverage`, a `width` x `height` alpha sheet, source
/// over what is there. `outline` is in pixels with y up, around the glyph's origin, which sits
/// at `origin` of the sheet.
pub(crate) fn add_stroke(
    coverage: &mut [u8],
    (width, height): (u32, u32),
    outline: &[Command],
    origin: (f32, f32),
    stroke_width: f32,
) {
    let flip = Transform::new(1.0, 0.0, 0.0, -1.0, origin.0, origin.1);
    let path: Vec<Command> = outline.iter().map(|command| command.transform(&flip)).collect();
    let mut stroke = Stroke::new(stroke_width);
    stroke.join(Join::Miter).miter_limit(MITER_LIMIT).cap(Cap::Butt);
    let (mask, placement) = Mask::new(path.as_slice()).style(stroke).render();
    // The part of the mask inside the sheet.
    let start = |offset: i32| u32::try_from(offset.saturating_neg()).unwrap_or(0);
    for row in start(placement.top)..placement.height {
        let y = i64::from(placement.top) + i64::from(row);
        if y >= i64::from(height) {
            break;
        }
        for column in start(placement.left)..placement.width {
            let x = i64::from(placement.left) + i64::from(column);
            if x >= i64::from(width) {
                break;
            }
            let from = (row * placement.width + column) as usize;
            let (Some(&alpha), Ok(to)) = (mask.get(from), usize::try_from(y * i64::from(width) + x)) else {
                continue;
            };
            if let Some(there) = coverage.get_mut(to) {
                let rest = u32::from(255 - *there) * u32::from(alpha);
                *there = there.saturating_add(u8::try_from((rest + 127) / 255).unwrap_or(u8::MAX));
            }
        }
    }
}

/// `coverage` painted with `color`, premultiplied RGBA from 0 to 1, as texture bytes.
pub(crate) fn paint_coverage(coverage: &[u8], color: [f32; 4]) -> Vec<u8> {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to a byte"
    )]
    let byte = |value: f32| (value.clamp(0.0, 255.0) + 0.5) as u8;
    coverage
        .iter()
        .flat_map(|&alpha| color.map(|channel| byte(channel * f32::from(alpha))))
        .collect()
}

/// Uniform block of `stamp.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct StampUniform {
    /// Where the texture goes in the target: x, y, width, height in pixels.
    rect: [f32; 4],
    /// Premultiplied color of a tinted stamp.
    color: [f32; 4],
    /// Target width and height, tint on.
    target: [f32; 4],
}

/// Draws a texture into a text texture, over what is there: as it is, or only its alpha in one
/// color.
pub(crate) struct StampPipeline {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl StampPipeline {
    pub(crate) fn new(device: &wgpu::Device, textures: &TextureLayout) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("text-stamp"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(size_of::<StampUniform>() as u64),
                },
                count: None,
            }],
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("stamp.wgsl"));
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("text-stamp"),
            bind_group_layouts: &[Some(&layout), Some(&textures.bind_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("text-stamp"),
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
        Self { layout, pipeline }
    }

    /// The block of one stamp of a texture at `rect` into a target of `size`. With `tint`, the
    /// texture's alpha in that color.
    #[expect(clippy::cast_precision_loss, reason = "texture sides are small")]
    pub(crate) fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        rect: [f32; 4],
        size: (u32, u32),
        tint: Option<[f32; 4]>,
    ) -> wgpu::BindGroup {
        let uniform = StampUniform {
            rect,
            color: tint.unwrap_or_default(),
            target: [size.0 as f32, size.1 as f32, f32::from(u8::from(tint.is_some())), 0.0],
        };
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("text-stamp"),
            size: size_of::<StampUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buffer, 0, bytemuck::bytes_of(&uniform));
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("text-stamp"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        })
    }

    pub(crate) fn paint(&self, pass: &mut wgpu::RenderPass<'_>, stamp: &wgpu::BindGroup, texture: &wgpu::BindGroup) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, stamp, &[]);
        pass.set_bind_group(1, texture, &[]);
        pass.draw(0..6, 0..1);
    }
}

/// A texture of `pixels`, premultiplied RGBA of `width` x `height`, ready to stamp.
pub(crate) fn upload_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    textures: &TextureLayout,
    pixels: &[u8],
    (width, height): (u32, u32),
) -> wgpu::BindGroup {
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("text-stroke"),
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
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        extent,
    );
    textures.bind(
        device,
        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
        "text-stroke",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeno::PathBuilder as _;

    #[test]
    fn a_stroke_is_centered_on_the_outline_and_composites_over_what_is_there() {
        // A 10x10 square, y up, with its origin at (10, 20) of a 30x30 sheet: x 10..20, y 10..20.
        let mut square: Vec<Command> = Vec::new();
        square
            .move_to([0.0, 0.0])
            .line_to([10.0, 0.0])
            .line_to([10.0, 10.0])
            .line_to([0.0, 10.0])
            .close();
        let mut sheet = vec![0_u8; 30 * 30];
        add_stroke(&mut sheet, (30, 30), &square, (10.0, 20.0), 4.0);
        let at = |x: usize, y: usize| sheet[y * 30 + x];
        assert_eq!(at(8, 15), 255, "half the width outside");
        assert_eq!(at(11, 15), 255, "half the width inside");
        assert_eq!(at(7, 15), 0);
        assert_eq!(at(12, 15), 0);
        assert_eq!(at(8, 8), 255, "a miter corner");

        // A stroke reaching past the sheet is cut.
        add_stroke(&mut sheet, (30, 30), &square, (-5.0, 5.0), 4.0);
        assert_eq!(sheet[0], 0);
        assert_eq!(sheet[5 * 30 + 6], 255);
    }

    #[test]
    fn coverage_is_painted_premultiplied() {
        assert_eq!(
            paint_coverage(&[0, 255, 128], [0.5, 0.0, 0.25, 0.5]),
            [0, 0, 0, 0, 128, 0, 64, 128, 64, 0, 32, 64]
        );
    }
}
