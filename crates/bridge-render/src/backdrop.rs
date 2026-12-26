//! `backdrop-blur` (`docs/element-effects.md`): the frame drawn so far, blurred under the box of
//! an element before the element is composited.
//!
//! Only the bounding rectangle of the box, grown by the reach of the blur, is copied out of the
//! frame and blurred. A tap beyond that copy reads its edge: where the copy ends at the frame,
//! that repeats the frame's edge pixel, and elsewhere the copy is wide enough that no pixel
//! under the box sees its edge. The textures are kept by size, and elements of one size share
//! them: each is done with them before the next one starts.

use std::collections::HashMap;

use bridge_project::BlendMode;
use bytemuck::{Pod, Zeroable};

use crate::effects::{BlurKernel, BlurPipeline, IRect, Surface};
use crate::geometry::{Affine, Rect, Size};
use crate::gpu::{Uniforms, pipeline};
use crate::textures::{KEEP_REVISIONS, TextureLayout};

/// Uniform block of `backdrop.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct BackdropUniform {
    row0: [f32; 4],
    row1: [f32; 4],
    /// Box width and height, corner radius, opacity.
    size: [f32; 4],
    /// The top left corner of the blurred copy in frame pixels.
    origin: [f32; 4],
}

/// The box of the element whose backdrop is blurred.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Glass {
    /// Box pixels to output pixels.
    pub(crate) transform: Affine,
    /// Box size before the transform.
    pub(crate) size: Size,
    pub(crate) corner_radius: f64,
    /// Element opacity times its group's.
    pub(crate) opacity: f64,
    /// Standard deviation of the blur in output pixels, above zero.
    pub(crate) radius: f32,
}

/// The work of one element in this frame.
#[derive(Debug, Clone, Copy)]
struct Job {
    /// The copied part of the frame, in its pixels.
    region: IRect,
    /// Where the blur's blocks start.
    blur: usize,
}

/// The textures one blur passes through.
#[derive(Debug)]
struct Pair {
    /// The part of the frame, and in the end its blurred copy.
    copy: Surface,
    via: Surface,
    last_used: u64,
}

#[derive(Debug)]
pub(crate) struct Backdrops {
    pipeline: wgpu::RenderPipeline,
    uniforms: Uniforms,
    blur: BlurPipeline,
    blocks: Vec<BackdropUniform>,
    jobs: Vec<Job>,
    surfaces: HashMap<(u32, u32), Pair>,
    revision: u64,
    /// Counts revision changes; see `Textures`.
    generation: u64,
}

impl Backdrops {
    pub(crate) fn new(device: &wgpu::Device, textures: &TextureLayout) -> Self {
        let uniforms = Uniforms::new(device, "backdrop", size_of::<BackdropUniform>());
        let shader = device.create_shader_module(wgpu::include_wgsl!("backdrop.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop"),
            bind_group_layouts: &[Some(uniforms.layout()), Some(&textures.bind_layout)],
            immediate_size: 0,
        });
        Self {
            pipeline: pipeline(device, &layout, &shader, BlendMode::Normal, "backdrop"),
            uniforms,
            blur: BlurPipeline::new(device, textures),
            blocks: Vec::new(),
            jobs: Vec::new(),
            surfaces: HashMap::new(),
            revision: 0,
            generation: 0,
        }
    }

    /// Drops textures nobody has used for [`KEEP_REVISIONS`] document revisions.
    pub(crate) fn begin_frame(&mut self, revision: u64) {
        if revision == self.revision {
            return;
        }
        self.revision = revision;
        self.generation += 1;
        let generation = self.generation;
        self.surfaces
            .retain(|_, pair| generation - pair.last_used < KEEP_REVISIONS);
    }

    /// Forgets the work of the last frame.
    pub(crate) fn clear(&mut self) {
        self.blocks.clear();
        self.jobs.clear();
        self.blur.clear();
    }

    /// Plans the backdrop of `glass` on a frame of `frame` pixels that shows `logical` output
    /// pixels. Returns its number, or `None` when the box is nowhere in the frame.
    #[expect(clippy::cast_possible_truncation, reason = "GPU math is f32")]
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        textures: &TextureLayout,
        glass: &Glass,
        logical: Size,
        frame: (u32, u32),
    ) -> Option<usize> {
        let opacity = glass.opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 || !glass.size.is_valid() || glass.transform.inverse().is_none() {
            return None;
        }
        let kernel = BlurKernel::gaussian(glass.radius.into());
        let stretch = (f64::from(frame.0) / logical.width, f64::from(frame.1) / logical.height);
        let corners = Rect::from_size(glass.size).corners().map(|point| {
            let (x, y) = glass.transform.apply(point);
            (x * stretch.0, y * stretch.1)
        });
        let region = region(corners, kernel.reach(), frame)?;
        let size = (region.width, region.height);
        let pair = self.surfaces.entry(size).or_insert_with(|| Pair {
            copy: Surface::new(device, textures, size),
            via: Surface::new(device, textures, size),
            last_used: 0,
        });
        pair.last_used = self.generation;
        let blur = self.blur.prepare(&kernel, size);
        // Box pixels to clip space of the frame.
        let t = glass.transform;
        let (sx, sy) = (2.0 / logical.width, 2.0 / logical.height);
        #[expect(clippy::cast_precision_loss, reason = "inside the frame")]
        self.blocks.push(BackdropUniform {
            row0: [(t.a * sx) as f32, (t.c * sx) as f32, (t.tx * sx - 1.0) as f32, 0.0],
            row1: [(-t.b * sy) as f32, (-t.d * sy) as f32, (1.0 - t.ty * sy) as f32, 0.0],
            size: [
                glass.size.width as f32,
                glass.size.height as f32,
                glass.corner_radius.max(0.0) as f32,
                opacity as f32,
            ],
            origin: [region.x as f32, region.y as f32, 0.0, 0.0],
        });
        self.jobs.push(Job { region, blur });
        Some(self.jobs.len() - 1)
    }

    /// Writes this frame's blocks.
    pub(crate) fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.blur.upload(device, queue);
        self.uniforms.write(device, queue, &self.blocks);
    }

    /// Copies the part of `frame` that number `index` needs and blurs it. No pass may be open.
    pub(crate) fn record_blur(&self, encoder: &mut wgpu::CommandEncoder, index: usize, frame: &wgpu::Texture) {
        let Some((job, pair)) = self.job(index) else {
            return;
        };
        let IRect { x, y, width, height } = job.region;
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                origin: wgpu::Origin3d {
                    x: x.unsigned_abs(),
                    y: y.unsigned_abs(),
                    z: 0,
                },
                ..frame.as_image_copy()
            },
            pair.copy.texture.as_image_copy(),
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.blur
            .record(encoder, job.blur, &pair.copy.bind_group, [&pair.via, &pair.copy]);
    }

    /// Draws the blurred copy of number `index` under its box, in a pass over the frame.
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, index: usize) {
        let Some((_, pair)) = self.job(index) else {
            return;
        };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, self.uniforms.bind_group(), &[self.uniforms.offset(index)]);
        pass.set_bind_group(1, &pair.copy.bind_group, &[]);
        pass.draw(0..6, 0..1);
    }

    fn job(&self, index: usize) -> Option<(Job, &Pair)> {
        let job = *self.jobs.get(index)?;
        let pair = self.surfaces.get(&(job.region.width, job.region.height))?;
        Some((job, pair))
    }
}

/// The part of a `frame` to blur for a box with these corners, in frame pixels: its bounds,
/// with a pixel for the antialiasing, grown by `reach`, cut to the frame. `None` when the box
/// is nowhere in the frame.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "clamped to the frame"
)]
fn region(corners: [(f64, f64); 4], reach: u32, (width, height): (u32, u32)) -> Option<IRect> {
    let mut low = (f64::INFINITY, f64::INFINITY);
    let mut high = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (x, y) in corners {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        low = (low.0.min(x), low.1.min(y));
        high = (high.0.max(x), high.1.max(y));
    }
    let frame = (f64::from(width), f64::from(height));
    if high.0 <= 0.0 || high.1 <= 0.0 || low.0 >= frame.0 || low.1 >= frame.1 {
        return None;
    }
    let grow = f64::from(reach) + 1.0;
    let left = (low.0.floor() - grow).clamp(0.0, frame.0) as u32;
    let top = (low.1.floor() - grow).clamp(0.0, frame.1) as u32;
    let right = (high.0.ceil() + grow).clamp(0.0, frame.0) as u32;
    let bottom = (high.1.ceil() + grow).clamp(0.0, frame.1) as u32;
    (right > left && bottom > top).then(|| IRect {
        x: left as i32,
        y: top as i32,
        width: right - left,
        height: bottom - top,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corners(x: f64, y: f64, width: f64, height: f64) -> [(f64, f64); 4] {
        [(x, y), (x + width, y), (x + width, y + height), (x, y + height)]
    }

    #[test]
    fn the_copy_is_the_box_grown_by_the_reach_of_the_blur() {
        assert_eq!(
            region(corners(100.5, 40.0, 20.0, 10.0), 8, (640, 360)),
            Some(IRect {
                x: 91,
                y: 31,
                width: 39,
                height: 28
            })
        );
    }

    #[test]
    fn the_copy_ends_at_the_frame() {
        assert_eq!(
            region(corners(-10.0, 350.0, 30.0, 30.0), 50, (640, 360)),
            Some(IRect {
                x: 0,
                y: 299,
                width: 71,
                height: 61
            })
        );
        for outside in [
            corners(640.0, 0.0, 10.0, 10.0),
            corners(0.0, -10.0, 10.0, 10.0),
            corners(f64::NAN, 0.0, 10.0, 10.0),
        ] {
            assert_eq!(region(outside, 50, (640, 360)), None);
        }
    }
}
