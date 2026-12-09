//! NV12 camera frames on the GPU: two textures in, one BGRA texture out.
//!
//! The renderer draws every live source from a BGRA texture. A camera frame is uploaded as its
//! two planes and converted by one small pass into that texture, with the matrix and range the
//! frame carries (D1).

use bridge_platform::{ColorInfo, ColorMatrix, ColorRange, Plane};
use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

/// The format every live source is drawn from.
const OUTPUT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    /// `kr`, `kb`, luma offset, luma scale.
    matrix_and_luma: [f32; 4],
    /// Chroma scale.
    chroma: [f32; 4],
}

/// The numbers of [`ColorInfo`] the shader needs. A frame that is already RGB reads as BT.709.
fn params(color: ColorInfo) -> Params {
    let (kr, kb) = match color.matrix {
        ColorMatrix::Bt601 => (0.299, 0.114),
        ColorMatrix::Bt709 | ColorMatrix::Rgb => (0.2126, 0.0722),
    };
    let (offset, scale, chroma) = match color.range {
        ColorRange::Full => (0.0, 1.0, 1.0),
        ColorRange::Limited => (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0),
    };
    Params {
        matrix_and_luma: [kr, kb, offset, scale],
        chroma: [chroma, 0.0, 0.0, 0.0],
    }
}

/// The pipeline every camera shares.
pub(crate) struct Nv12Converter {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

impl Nv12Converter {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("nv12"),
            source: wgpu::ShaderSource::Wgsl(include_str!("nv12.wgsl").into()),
        });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("nv12"),
            entries: &[
                texture(0),
                texture(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("nv12"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("nv12"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: OUTPUT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, layout }
    }
}

/// The textures of one camera at one size.
pub(crate) struct Nv12Planes {
    luma: wgpu::Texture,
    chroma: wgpu::Texture,
    params: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// What the converter draws into, and the renderer samples.
    pub(crate) output: wgpu::Texture,
    width: u32,
    height: u32,
}

impl Nv12Planes {
    pub(crate) fn new(device: &wgpu::Device, converter: &Nv12Converter, width: u32, height: u32) -> Self {
        let plane = |label, format, width, height| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let luma = plane("camera luma", wgpu::TextureFormat::R8Unorm, width, height);
        let chroma = plane(
            "camera chroma",
            wgpu::TextureFormat::Rg8Unorm,
            width.div_ceil(2),
            height.div_ceil(2),
        );
        let output = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("camera"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("camera color"),
            contents: bytemuck::bytes_of(&self::params(ColorInfo::camera_default(height))),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("camera"),
            layout: &converter.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &luma.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(
                        &chroma.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        Self {
            luma,
            chroma,
            params,
            bind_group,
            output,
            width,
            height,
        }
    }

    pub(crate) const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Uploads the planes of one frame and converts them into [`Self::output`].
    pub(crate) fn convert(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        converter: &Nv12Converter,
        data: &[u8],
        planes: &[Plane],
        color: ColorInfo,
    ) {
        let [luma, chroma] = planes else {
            return;
        };
        let write = |texture: &wgpu::Texture, plane: &Plane, width: u32, height: u32| {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &data[plane.offset..],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: u32::try_from(plane.stride).ok(),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        };
        write(&self.luma, luma, self.width, self.height);
        write(&self.chroma, chroma, self.width.div_ceil(2), self.height.div_ceil(2));
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params(color)));
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("nv12") });
        {
            let view = self.output.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("nv12"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
            pass.set_pipeline(&converter.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shader_numbers_follow_the_color_info() {
        let hd = params(ColorInfo {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        });
        assert!((hd.matrix_and_luma[0] - 0.2126).abs() < 1e-6);
        assert!((hd.matrix_and_luma[2] - 16.0 / 255.0).abs() < 1e-6);
        assert!((hd.chroma[0] - 255.0 / 224.0).abs() < 1e-6);
        let sd_full = params(ColorInfo {
            matrix: ColorMatrix::Bt601,
            range: ColorRange::Full,
        });
        assert!((sd_full.matrix_and_luma[1] - 0.114).abs() < 1e-6);
        assert!((sd_full.matrix_and_luma[3] - 1.0).abs() < 1e-6);
        assert!((sd_full.chroma[0] - 1.0).abs() < 1e-6);
    }
}
