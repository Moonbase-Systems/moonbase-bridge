//! Pictures on the GPU, by the SHA-256 of their file (ADR-010).
//!
//! Files come from the asset directory `bridge-server` fills. Decoding runs on a worker thread,
//! never in a frame tick. A finished picture is premultiplied, uploaded, and kept until it has
//! not been drawn for [`KEEP_REVISIONS`] document revisions.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::SystemTime;

use bridge_project::{Asset, AssetLocation};
use tokio::sync::watch;

use crate::geometry::Size;

/// A picture nobody drew for this many revisions is freed.
pub const KEEP_REVISIONS: u64 = 2;

/// Where pictures come from: the asset directory and its arrival counter.
#[derive(Debug, Clone)]
pub struct AssetDir {
    /// `{dir}/{sha256}` holds each file.
    pub dir: PathBuf,
    /// Changes when a file arrives, so missing pictures are looked up again.
    pub arrivals: watch::Receiver<u64>,
}

/// What a picture is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureStatus {
    /// Uploaded and ready to draw.
    Ready,
    /// Decoding.
    Loading,
    /// No digest in the document, or the file is not in the asset directory.
    Missing,
    /// The asset is not a file Bridge can read (`remoteUrl`).
    Unsupported,
    /// The file is there but does not decode.
    Failed(String),
}

/// A picture on the GPU.
#[derive(Debug)]
pub(crate) struct Texture {
    pub(crate) size: Size,
    pub(crate) bind_group: wgpu::BindGroup,
    last_used: u64,
}

#[derive(Debug)]
enum Entry {
    Loading,
    Ready(Texture),
    Missing,
    Failed(String),
}

/// A decoded, premultiplied picture.
struct Decoded {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

type DecodeResult = (String, Result<Decoded, String>);

/// The picture cache of one compositor.
#[derive(Debug)]
pub(crate) struct Textures {
    assets: Option<AssetDir>,
    entries: HashMap<String, Entry>,
    jobs: mpsc::Sender<(String, PathBuf)>,
    results: mpsc::Receiver<DecodeResult>,
    revision: u64,
    /// Counts revision changes. Revisions are Studio timestamps, so their difference says
    /// nothing about how many edits passed.
    generation: u64,
}

impl Textures {
    pub(crate) fn new(max_side: u32) -> Self {
        let (jobs, job_rx) = mpsc::channel::<(String, PathBuf)>();
        let (result_tx, results) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("picture-decoder".to_owned())
            .spawn(move || {
                for (sha256, path) in job_rx {
                    let decoded = decode(&path, max_side);
                    if result_tx.send((sha256, decoded)).is_err() {
                        return;
                    }
                }
            });
        if let Err(error) = spawned {
            tracing::error!(%error, "cannot start the picture decoder; pictures stay empty");
        }
        Self {
            assets: None,
            entries: HashMap::new(),
            jobs,
            results,
            revision: 0,
            generation: 0,
        }
    }

    pub(crate) fn set_assets(&mut self, assets: AssetDir) {
        self.assets = Some(assets);
        self.entries.retain(|_, entry| !matches!(entry, Entry::Missing));
    }

    /// Uploads finished decodes, forgets missing files when new ones arrived, and frees pictures
    /// unused for [`KEEP_REVISIONS`] revisions.
    pub(crate) fn update(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, layout: &TextureLayout, revision: u64) {
        while let Ok((sha256, result)) = self.results.try_recv() {
            let entry = match result {
                Ok(decoded) => Entry::Ready(upload(device, queue, layout, &decoded, self.generation)),
                Err(error) => {
                    tracing::warn!(%sha256, %error, "picture does not decode");
                    Entry::Failed(error)
                }
            };
            self.entries.insert(sha256, entry);
        }
        if let Some(assets) = &mut self.assets
            && assets.arrivals.has_changed().unwrap_or(false)
        {
            assets.arrivals.mark_unchanged();
            self.entries.retain(|_, entry| !matches!(entry, Entry::Missing));
        }
        if revision != self.revision {
            self.revision = revision;
            self.generation += 1;
            let generation = self.generation;
            self.entries.retain(|_, entry| match entry {
                Entry::Ready(texture) => generation - texture.last_used < KEEP_REVISIONS,
                Entry::Failed(_) => false,
                Entry::Loading | Entry::Missing => true,
            });
        }
    }

    /// The status of `asset`'s picture, starting its decode when it is not known yet.
    pub(crate) fn status(&mut self, asset: &Asset) -> TextureStatus {
        if !matches!(asset.location, AssetLocation::StorageKey(_)) {
            return TextureStatus::Unsupported;
        }
        let Some(sha256) = asset.sha256() else {
            return TextureStatus::Missing;
        };
        if !self.entries.contains_key(sha256) {
            let entry = match self.assets.as_ref().map(|assets| assets.dir.join(sha256)) {
                Some(path) if path.is_file() => {
                    touch(&path);
                    if self.jobs.send((sha256.to_owned(), path)).is_ok() {
                        Entry::Loading
                    } else {
                        Entry::Failed("the picture decoder is not running".to_owned())
                    }
                }
                _ => Entry::Missing,
            };
            self.entries.insert(sha256.to_owned(), entry);
        }
        match &self.entries[sha256] {
            Entry::Loading => TextureStatus::Loading,
            Entry::Ready(_) => TextureStatus::Ready,
            Entry::Missing => TextureStatus::Missing,
            Entry::Failed(error) => TextureStatus::Failed(error.clone()),
        }
    }

    /// The uploaded picture of `asset`, marked as drawn in this revision.
    pub(crate) fn get(&mut self, asset: &Asset) -> Option<&Texture> {
        let generation = self.generation;
        match self.entries.get_mut(asset.sha256()?)? {
            Entry::Ready(texture) => {
                texture.last_used = generation;
                Some(texture)
            }
            _ => None,
        }
    }

    /// Decoded size of `asset`'s picture, once it is ready.
    pub(crate) fn size(&self, asset: &Asset) -> Option<Size> {
        match self.entries.get(asset.sha256()?)? {
            Entry::Ready(texture) => Some(texture.size),
            _ => None,
        }
    }

    /// Whether any picture is still decoding. Tests wait on it.
    pub(crate) fn loading(&self) -> bool {
        self.entries.values().any(|entry| matches!(entry, Entry::Loading))
    }
}

/// Bind group layout and samplers every picture shares.
#[derive(Debug)]
pub(crate) struct TextureLayout {
    pub(crate) bind_layout: wgpu::BindGroupLayout,
    linear: wgpu::Sampler,
    nearest: wgpu::Sampler,
}

impl TextureLayout {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("picture"),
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
                texture_entry(1),
                texture_entry(2),
            ],
        });
        let sampler = |filter, label| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: filter,
                min_filter: filter,
                ..wgpu::SamplerDescriptor::default()
            })
        };
        Self {
            bind_layout,
            linear: sampler(wgpu::FilterMode::Linear, "picture-linear"),
            nearest: sampler(wgpu::FilterMode::Nearest, "picture-nearest"),
        }
    }

    /// A bind group for `view` on this layout. Pictures and text textures share it.
    pub(crate) fn bind(&self, device: &wgpu::Device, view: &wgpu::TextureView, label: &'static str) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.nearest),
                },
            ],
        })
    }
}

fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &TextureLayout,
    decoded: &Decoded,
    generation: u64,
) -> Texture {
    let extent = wgpu::Extent3d {
        width: decoded.width,
        height: decoded.height,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("picture"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &decoded.pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(decoded.width * 4),
            rows_per_image: Some(decoded.height),
        },
        extent,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = layout.bind(device, &view, "picture");
    Texture {
        size: Size::new(f64::from(decoded.width), f64::from(decoded.height)),
        bind_group,
        last_used: generation,
    }
}

/// Decodes `path` to premultiplied RGBA, shrunk to fit `max_side` on the GPU.
fn decode(path: &std::path::Path, max_side: u32) -> Result<Decoded, String> {
    let image = image::ImageReader::open(path)
        .map_err(|error| error.to_string())?
        .with_guessed_format()
        .map_err(|error| error.to_string())?
        .decode()
        .map_err(|error| error.to_string())?;
    let image = if image.width() > max_side || image.height() > max_side {
        tracing::warn!(
            width = image.width(),
            height = image.height(),
            max_side,
            "picture is larger than the GPU allows, shrinking it"
        );
        image.resize(max_side, max_side, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut pixels = rgba.into_raw();
    premultiply(&mut pixels);
    Ok(Decoded { width, height, pixels })
}

/// Pixi uploads pictures premultiplied; blending expects that.
fn premultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha < 255 {
            for channel in &mut pixel[..3] {
                #[expect(clippy::cast_possible_truncation, reason = "the product over 255 fits a byte")]
                {
                    *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
                }
            }
        }
    }
}

/// Marks a file as used, so the asset sweep keeps it.
fn touch(path: &std::path::Path) {
    let touched = std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(SystemTime::now()));
    if let Err(error) = touched {
        tracing::debug!(%error, path = %path.display(), "cannot mark asset as used");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gif_decodes_to_its_first_frame() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("two-frames");
        let mut file = std::fs::File::create(&path).expect("file");
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut file);
            for color in [[255, 0, 0, 255], [0, 255, 0, 255]] {
                let frame = image::RgbaImage::from_pixel(2, 1, image::Rgba(color));
                encoder.encode_frame(image::Frame::new(frame)).expect("frame");
            }
        }
        drop(file);
        let decoded = decode(&path, 4096).expect("decoded");
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.pixels, [255, 0, 0, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn premultiplies_translucent_pixels_only() {
        let mut pixels = vec![200, 100, 50, 255, 200, 100, 50, 128, 255, 255, 255, 0];
        premultiply(&mut pixels);
        assert_eq!(pixels, [200, 100, 50, 255, 100, 50, 25, 128, 0, 0, 0, 0]);
    }
}
