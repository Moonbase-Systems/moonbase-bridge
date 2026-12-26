//! Pictures and lookup tables on the GPU, by the SHA-256 of their file (ADR-010).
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
use crate::lut::{Cube, MAX_CUBE_BYTES, parse_cube};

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

/// The 3D table of a `.cube` file on the GPU.
#[derive(Debug)]
pub(crate) struct LutTexture {
    pub(crate) table: LutTable,
    pub(crate) bind_group: wgpu::BindGroup,
    last_used: u64,
}

/// What a shader needs to know to read a [`LutTexture`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LutTable {
    /// Lattice points per axis.
    pub(crate) size: u32,
    pub(crate) domain_min: [f32; 3],
    pub(crate) domain_max: [f32; 3],
}

#[derive(Debug)]
enum Entry<T> {
    Loading,
    Ready(T),
    Missing,
    Failed(String),
}

impl<T> Entry<T> {
    fn status(&self) -> TextureStatus {
        match self {
            Self::Loading => TextureStatus::Loading,
            Self::Ready(_) => TextureStatus::Ready,
            Self::Missing => TextureStatus::Missing,
            Self::Failed(error) => TextureStatus::Failed(error.clone()),
        }
    }
}

/// What the worker thread makes of a file.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Picture,
    Lut,
}

/// A decoded, premultiplied picture.
struct Decoded {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

enum DecodeResult {
    Picture(String, Result<Decoded, String>),
    Lut(String, Result<Cube, String>),
}

/// The picture cache of one compositor.
#[derive(Debug)]
pub(crate) struct Textures {
    assets: Option<AssetDir>,
    entries: HashMap<String, Entry<Texture>>,
    /// Apart from the pictures: one file is read as what the document asks for.
    luts: HashMap<String, Entry<LutTexture>>,
    jobs: mpsc::Sender<(Kind, String, PathBuf)>,
    results: mpsc::Receiver<DecodeResult>,
    revision: u64,
    /// Counts revision changes. Revisions are Studio timestamps, so their difference says
    /// nothing about how many edits passed.
    generation: u64,
}

impl Textures {
    pub(crate) fn new(max_side: u32) -> Self {
        let (jobs, job_rx) = mpsc::channel::<(Kind, String, PathBuf)>();
        let (result_tx, results) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("picture-decoder".to_owned())
            .spawn(move || {
                for (kind, sha256, path) in job_rx {
                    let result = match kind {
                        Kind::Picture => DecodeResult::Picture(sha256, decode(&path, max_side)),
                        Kind::Lut => DecodeResult::Lut(sha256, read_cube(&path)),
                    };
                    if result_tx.send(result).is_err() {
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
            luts: HashMap::new(),
            jobs,
            results,
            revision: 0,
            generation: 0,
        }
    }

    pub(crate) fn set_assets(&mut self, assets: AssetDir) {
        self.assets = Some(assets);
        self.forget_missing();
    }

    fn forget_missing(&mut self) {
        self.entries.retain(|_, entry| !matches!(entry, Entry::Missing));
        self.luts.retain(|_, entry| !matches!(entry, Entry::Missing));
    }

    /// Uploads finished decodes, forgets missing files when new ones arrived, and frees pictures
    /// and tables unused for [`KEEP_REVISIONS`] revisions.
    pub(crate) fn update(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, layout: &TextureLayout, revision: u64) {
        while let Ok(result) = self.results.try_recv() {
            match result {
                DecodeResult::Picture(sha256, result) => {
                    let entry = match result {
                        Ok(decoded) => Entry::Ready(upload(device, queue, layout, &decoded, self.generation)),
                        Err(error) => {
                            tracing::warn!(%sha256, %error, "picture does not decode");
                            Entry::Failed(error)
                        }
                    };
                    self.entries.insert(sha256, entry);
                }
                DecodeResult::Lut(sha256, result) => {
                    // The element that asks for the table says why it is not one.
                    let entry = match result {
                        Ok(cube) => Entry::Ready(upload_cube(device, queue, layout, &cube, self.generation)),
                        Err(error) => Entry::Failed(error),
                    };
                    self.luts.insert(sha256, entry);
                }
            }
        }
        if let Some(assets) = &mut self.assets
            && assets.arrivals.has_changed().unwrap_or(false)
        {
            assets.arrivals.mark_unchanged();
            self.forget_missing();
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
            self.luts.retain(|_, entry| match entry {
                Entry::Ready(lut) => generation - lut.last_used < KEEP_REVISIONS,
                Entry::Failed(_) => false,
                Entry::Loading | Entry::Missing => true,
            });
        }
    }

    /// The status of `asset`'s picture, starting its decode when it is not known yet.
    pub(crate) fn status(&mut self, asset: &Asset) -> TextureStatus {
        status(
            &mut self.entries,
            self.assets.as_ref(),
            &self.jobs,
            Kind::Picture,
            asset,
        )
    }

    /// The status of `asset` as a `.cube` table, starting to read it when it is not known yet.
    pub(crate) fn lut_status(&mut self, asset: &Asset) -> TextureStatus {
        status(&mut self.luts, self.assets.as_ref(), &self.jobs, Kind::Lut, asset)
    }

    /// The uploaded table of `asset`, marked as drawn in this revision.
    pub(crate) fn lut(&mut self, asset: &Asset) -> Option<&LutTexture> {
        let generation = self.generation;
        match self.luts.get_mut(asset.sha256()?)? {
            Entry::Ready(lut) => {
                lut.last_used = generation;
                Some(lut)
            }
            _ => None,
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

    /// Whether any picture or table is still loading. Tests wait on it.
    pub(crate) fn loading(&self) -> bool {
        self.entries.values().any(|entry| matches!(entry, Entry::Loading))
            || self.luts.values().any(|entry| matches!(entry, Entry::Loading))
    }
}

/// The status of `asset` in `entries`, asking the worker for a file seen for the first time.
fn status<T>(
    entries: &mut HashMap<String, Entry<T>>,
    assets: Option<&AssetDir>,
    jobs: &mpsc::Sender<(Kind, String, PathBuf)>,
    kind: Kind,
    asset: &Asset,
) -> TextureStatus {
    if !matches!(asset.location, AssetLocation::StorageKey(_)) {
        return TextureStatus::Unsupported;
    }
    let Some(sha256) = asset.sha256() else {
        return TextureStatus::Missing;
    };
    if let Some(entry) = entries.get(sha256) {
        return entry.status();
    }
    let entry = match assets.map(|assets| assets.dir.join(sha256)) {
        Some(path) if path.is_file() => {
            touch(&path);
            if jobs.send((kind, sha256.to_owned(), path)).is_ok() {
                Entry::Loading
            } else {
                Entry::Failed("the picture decoder is not running".to_owned())
            }
        }
        _ => Entry::Missing,
    };
    let status = entry.status();
    entries.insert(sha256.to_owned(), entry);
    status
}

/// Bind group layout and samplers every picture shares.
#[derive(Debug)]
pub(crate) struct TextureLayout {
    pub(crate) bind_layout: wgpu::BindGroupLayout,
    /// A 3D table, read texel by texel.
    pub(crate) lut_layout: wgpu::BindGroupLayout,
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
        let lut_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lut"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D3,
                    multisampled: false,
                },
                count: None,
            }],
        });
        Self {
            bind_layout,
            lut_layout,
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

/// A table of `size`³ RGBA texels, red along x, green along y, blue along z, and its bind group.
/// The values are floats: the file's may leave 0..1 and are clamped after interpolation.
pub(crate) fn lut_bind_group(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &TextureLayout,
    size: u32,
    table: &[f32],
) -> wgpu::BindGroup {
    let extent = wgpu::Extent3d {
        width: size,
        height: size,
        depth_or_array_layers: size,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lut"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(table),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size * 16),
            rows_per_image: Some(size),
        },
        extent,
    );
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("lut"),
        layout: &layout.lut_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&texture.create_view(&wgpu::TextureViewDescriptor::default())),
        }],
    })
}

fn upload_cube(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &TextureLayout,
    cube: &Cube,
    generation: u64,
) -> LutTexture {
    LutTexture {
        table: LutTable {
            size: cube.size,
            domain_min: cube.domain_min,
            domain_max: cube.domain_max,
        },
        bind_group: lut_bind_group(device, queue, layout, cube.size, &cube.table),
        last_used: generation,
    }
}

/// Reads and parses the `.cube` file at `path`.
fn read_cube(path: &std::path::Path) -> Result<Cube, String> {
    let length = std::fs::metadata(path).map_err(|error| error.to_string())?.len();
    if length > MAX_CUBE_BYTES {
        return Err("the file is too large for a .cube table".to_owned());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    // A title in another encoding does not spoil the table.
    parse_cube(&String::from_utf8_lossy(&bytes))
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
