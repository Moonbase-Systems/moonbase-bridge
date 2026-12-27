//! One picture from a live source (D1).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

/// Shared textures a session cycles through: one being read, one being written, one spare.
pub const SLOTS: usize = 3;

/// A Windows NT handle to a shared texture or fence, closed when the last owner drops it.
#[derive(Debug)]
pub struct NtHandle(pub isize);

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for NtHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was created for this owner and is closed once.
        let _ =
            unsafe { windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(self.0 as *mut _)) };
    }
}

/// Who may touch each shared texture of a session. Capture writes a slot only when the renderer
/// is not reading it and, on the GPU, after the renderer's last read of it has finished.
#[derive(Debug, Default)]
pub struct SlotGuard {
    /// The renderer holds the slot: it is drawing it or about to.
    pub in_use: [AtomicBool; SLOTS],
    /// Value of the renderer's `read_done` fence after the last draw that read the slot.
    pub release: [AtomicU64; SLOTS],
}

/// A frame that stays on the GPU: a texture shared between Direct3D 11 (capture) and
/// Direct3D 12 (the renderer), and the fence that says when capture finished writing it.
#[derive(Debug, Clone)]
pub struct SharedFrame {
    /// Identifies the texture, so the renderer imports each one once.
    pub texture_id: u64,
    /// NT handle of the texture.
    pub texture: Arc<NtHandle>,
    /// Identifies the fence.
    pub fence_id: u64,
    /// NT handle of the fence capture signals.
    pub fence: Arc<NtHandle>,
    /// The renderer waits for the fence to reach this before it reads the texture.
    pub fence_value: u64,
    /// Which of the session's [`SLOTS`] textures this is.
    pub slot: usize,
    /// Shared with the session.
    pub guard: Arc<SlotGuard>,
}

/// What the renderer gives capture so that frames can stay on the GPU.
#[derive(Debug)]
pub struct GpuShare {
    /// Low part of the LUID of the adapter the renderer runs on.
    pub luid_low: u32,
    /// High part of the LUID.
    pub luid_high: i32,
    /// NT handle of the fence the renderer signals after each draw that read a shared texture.
    pub read_done: Arc<NtHandle>,
    /// Values handed out for `read_done`.
    pub counter: AtomicU64,
}

/// How the bytes of a frame are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Blue, green, red, alpha. One plane. What screen and window capture deliver.
    Bgra8,
    /// Luma plane, then interleaved chroma at half resolution. Cameras.
    Nv12,
    /// Interleaved luma and chroma. Cameras.
    Yuy2,
}

/// Where one plane starts in the frame bytes and how long its rows are.
///
/// Rows are padded: `stride` is at least the pixel width of the row in bytes, and the renderer
/// uploads with it instead of assuming `width * 4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plane {
    /// Byte offset of the first row.
    pub offset: usize,
    /// Bytes from one row to the next.
    pub stride: usize,
}

/// The matrix that turns YUV into RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMatrix {
    /// Already RGB.
    Rgb,
    /// ITU-R BT.601, standard definition.
    Bt601,
    /// ITU-R BT.709, high definition.
    Bt709,
}

/// Whether luma uses the whole byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorRange {
    /// 0 to 255.
    Full,
    /// 16 to 235 (studio swing).
    Limited,
}

/// What the renderer needs to turn a frame into RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorInfo {
    /// Matrix.
    pub matrix: ColorMatrix,
    /// Range.
    pub range: ColorRange,
}

impl ColorInfo {
    /// Screens and windows: RGB over the full range.
    pub const RGB: Self = Self {
        matrix: ColorMatrix::Rgb,
        range: ColorRange::Full,
    };
}

/// Rows of four bytes a pixel (`BGRx`, `BGRA`, and with `swap_rb` `RGBx` or `RGBA`), `stride`
/// bytes apart, as opaque BGRA with tight rows. The last row needs no padding. `None` when a side
/// is zero, `stride` is shorter than a row, or `src` is short.
pub fn xrgb_to_bgra(width: u32, height: u32, stride: usize, src: &[u8], swap_rb: bool) -> Option<Vec<u8>> {
    let row = (width as usize).checked_mul(4)?;
    let rows = height as usize;
    if row == 0 || rows == 0 || stride < row {
        return None;
    }
    let needed = stride.checked_mul(rows - 1)?.checked_add(row)?;
    let src = src.get(..needed)?;
    let mut bgra = Vec::with_capacity(row.checked_mul(rows)?);
    for line in src.chunks(stride) {
        bgra.extend_from_slice(&line[..row]);
    }
    for pixel in bgra.as_chunks_mut::<4>().0 {
        if swap_rb {
            pixel.swap(0, 2);
        }
        pixel[3] = 255;
    }
    Some(bgra)
}

/// The bytes of a frame.
#[derive(Debug, Clone)]
pub enum FramePixels {
    /// In memory: the fallback path, USB cameras, and systems without GPU sharing.
    Cpu {
        /// Layout of `data`.
        format: PixelFormat,
        /// All planes.
        data: Vec<u8>,
        /// One for BGRA and YUY2, two for NV12.
        planes: Vec<Plane>,
    },
    /// On the GPU, shared with the renderer.
    Gpu(SharedFrame),
}

/// One frame of a live source.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// Counts frames of one source. The renderer uploads when it sees a new one.
    pub seq: u64,
    /// When the frame was captured, in nanoseconds on the [`MediaClock`](crate::MediaClock).
    pub captured_ns: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// How to read the pixels.
    pub color: ColorInfo,
    /// The pixels.
    pub pixels: FramePixels,
}

impl VideoFrame {
    /// A BGRA frame from rows of `stride` bytes.
    pub fn bgra(seq: u64, captured_ns: u64, width: u32, height: u32, stride: usize, data: Vec<u8>) -> Self {
        Self {
            seq,
            captured_ns,
            width,
            height,
            color: ColorInfo::RGB,
            pixels: FramePixels::Cpu {
                format: PixelFormat::Bgra8,
                data,
                planes: vec![Plane { offset: 0, stride }],
            },
        }
    }

    /// A copy of a memory frame scaled down to `width` pixels (never up), as RGBA with rows tight.
    /// Each output pixel is the mean of the source pixels it covers. `None` for frames that stay
    /// on the GPU, and for frames whose bytes are short.
    pub fn downscaled_rgba(&self, width: u32) -> Option<(u32, u32, Vec<u8>)> {
        let FramePixels::Cpu { format, data, planes } = &self.pixels else {
            return None;
        };
        if !self.is_consistent() || width == 0 {
            return None;
        }
        // Cameras send YUV: the picture is converted first, then averaged like any other.
        let converted;
        let (data, stride): (&[u8], usize) = match format {
            PixelFormat::Bgra8 => (data, planes.first()?.stride),
            PixelFormat::Nv12 => {
                converted = crate::camera::nv12_to_bgra(self.width, self.height, self.color, data, planes)?;
                (&converted, self.width as usize * 4)
            }
            PixelFormat::Yuy2 => {
                converted =
                    crate::camera::yuy2_to_bgra(self.width, self.height, planes.first()?.stride, self.color, data)?;
                (&converted, self.width as usize * 4)
            }
        };
        let (source_width, source_height) = (self.width as usize, self.height as usize);
        let out_width = (width as usize).min(source_width);
        let out_height = (source_height * out_width / source_width).max(1);
        let mut out = Vec::with_capacity(out_width * out_height * 4);
        for y in 0..out_height {
            let (y0, y1) = (
                y * source_height / out_height,
                ((y + 1) * source_height / out_height).max(y * source_height / out_height + 1),
            );
            for x in 0..out_width {
                let (x0, x1) = (
                    x * source_width / out_width,
                    ((x + 1) * source_width / out_width).max(x * source_width / out_width + 1),
                );
                let (mut blue, mut green, mut red) = (0_u32, 0_u32, 0_u32);
                for row in y0..y1 {
                    let line = &data[row * stride + x0 * 4..row * stride + x1 * 4];
                    for pixel in line.as_chunks::<4>().0 {
                        blue += u32::from(pixel[0]);
                        green += u32::from(pixel[1]);
                        red += u32::from(pixel[2]);
                    }
                }
                let count = u32::try_from((y1 - y0) * (x1 - x0)).ok()?;
                out.extend_from_slice(&[
                    u8::try_from(red / count).ok()?,
                    u8::try_from(green / count).ok()?,
                    u8::try_from(blue / count).ok()?,
                    255,
                ]);
            }
        }
        Some((u32::try_from(out_width).ok()?, u32::try_from(out_height).ok()?, out))
    }

    /// A memory frame scaled down to `width` pixels (never up) as luma, one byte per pixel, full
    /// range 0..255, rows tight. Each output pixel is the mean of the source pixels it covers. Reads
    /// the Y bytes of NV12 and YUY2 directly; BGRA becomes luma with BT.709 weights. `None` for
    /// frames that stay on the GPU, and for frames whose bytes are short.
    pub fn luma_grid(&self, width: u32) -> Option<(u32, u32, Vec<u8>)> {
        let FramePixels::Cpu { format, data, planes } = &self.pixels else {
            return None;
        };
        if !self.is_consistent() || width == 0 {
            return None;
        }
        let plane = planes.first()?;
        let (source_width, source_height) = (self.width as usize, self.height as usize);
        let out_width = (width as usize).min(source_width);
        let out_height = (source_height * out_width / source_width).max(1);
        // Limited range stretches 16..235 to 0..255. RGB sources are already full range.
        let stretch = self.color.matrix != ColorMatrix::Rgb && self.color.range == ColorRange::Limited;
        let mut out = Vec::with_capacity(out_width * out_height);
        for y in 0..out_height {
            let (y0, y1) = (
                y * source_height / out_height,
                ((y + 1) * source_height / out_height).max(y * source_height / out_height + 1),
            );
            for x in 0..out_width {
                let (x0, x1) = (
                    x * source_width / out_width,
                    ((x + 1) * source_width / out_width).max(x * source_width / out_width + 1),
                );
                let mut sum = 0_u32;
                for row in y0..y1 {
                    let start = plane.offset + row * plane.stride;
                    sum += match format {
                        PixelFormat::Nv12 => data[start + x0..start + x1]
                            .iter()
                            .map(|&luma| u32::from(luma))
                            .sum::<u32>(),
                        PixelFormat::Yuy2 => data[start + x0 * 2..start + x1 * 2]
                            .iter()
                            .step_by(2)
                            .map(|&luma| u32::from(luma))
                            .sum::<u32>(),
                        PixelFormat::Bgra8 => data[start + x0 * 4..start + x1 * 4]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|p| (54 * u32::from(p[2]) + 183 * u32::from(p[1]) + 19 * u32::from(p[0]) + 128) >> 8)
                            .sum::<u32>(),
                    };
                }
                let count = u32::try_from((y1 - y0) * (x1 - x0)).ok()?;
                let mut luma = sum / count;
                if stretch {
                    luma = ((luma.saturating_sub(16) * 255 + 109) / 219).min(255);
                }
                out.push(u8::try_from(luma).ok()?);
            }
        }
        Some((u32::try_from(out_width).ok()?, u32::try_from(out_height).ok()?, out))
    }

    /// Scales tight RGBA down to `width` pixels (never up). `None` when `rgba` is short.
    pub fn scale_rgba(width: u32, height: u32, rgba: &[u8], target_width: u32) -> Option<(u32, u32, Vec<u8>)> {
        if width == 0 || height == 0 || target_width == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
            return None;
        }
        let (source_width, source_height) = (width as usize, height as usize);
        let out_width = (target_width as usize).min(source_width);
        let out_height = (source_height * out_width / source_width).max(1);
        if out_width == source_width && out_height == source_height {
            return Some((width, height, rgba.to_vec()));
        }
        let mut out = Vec::with_capacity(out_width * out_height * 4);
        for y in 0..out_height {
            let (y0, y1) = (
                y * source_height / out_height,
                ((y + 1) * source_height / out_height).max(y * source_height / out_height + 1),
            );
            for x in 0..out_width {
                let (x0, x1) = (
                    x * source_width / out_width,
                    ((x + 1) * source_width / out_width).max(x * source_width / out_width + 1),
                );
                let (mut red, mut green, mut blue) = (0_u32, 0_u32, 0_u32);
                for row in y0..y1 {
                    let line = &rgba[row * source_width * 4 + x0 * 4..row * source_width * 4 + x1 * 4];
                    for pixel in line.as_chunks::<4>().0 {
                        red += u32::from(pixel[0]);
                        green += u32::from(pixel[1]);
                        blue += u32::from(pixel[2]);
                    }
                }
                let count = u32::try_from((y1 - y0) * (x1 - x0)).ok()?;
                out.extend_from_slice(&[
                    u8::try_from(red / count).ok()?,
                    u8::try_from(green / count).ok()?,
                    u8::try_from(blue / count).ok()?,
                    255,
                ]);
            }
        }
        Some((u32::try_from(out_width).ok()?, u32::try_from(out_height).ok()?, out))
    }

    /// Whether the bytes cover what the size and the planes promise. A driver that hands out a
    /// short buffer would otherwise crash the upload.
    pub fn is_consistent(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let FramePixels::Cpu { format, data, planes } = &self.pixels else {
            return true;
        };
        let (width, height) = (self.width as usize, self.height as usize);
        let (expected, row_bytes): (usize, [usize; 2]) = match format {
            PixelFormat::Bgra8 => (1, [width * 4, 0]),
            PixelFormat::Yuy2 => (1, [width * 2, 0]),
            PixelFormat::Nv12 => (2, [width, width]),
        };
        if planes.len() != expected {
            return false;
        }
        planes.iter().enumerate().all(|(index, plane)| {
            // The chroma plane of NV12 has half the rows.
            let rows = if index == 1 { height.div_ceil(2) } else { height };
            plane.stride >= row_bytes[index]
                && rows
                    .checked_sub(1)
                    .and_then(|last| last.checked_mul(plane.stride))
                    .and_then(|start| start.checked_add(plane.offset))
                    .and_then(|start| start.checked_add(row_bytes[index]))
                    .is_some_and(|end| end <= data.len())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4x2 frame whose left half is blue and right half red, with 4 bytes of padding per row.
    fn halves() -> VideoFrame {
        let mut data = Vec::new();
        for _ in 0..2 {
            data.extend_from_slice(&[255, 0, 0, 255, 255, 0, 0, 255]); // blue, blue
            data.extend_from_slice(&[0, 0, 255, 255, 0, 0, 255, 255]); // red, red
            data.extend_from_slice(&[9; 4]);
        }
        VideoFrame::bgra(1, 0, 4, 2, 20, data)
    }

    #[test]
    fn downscaling_averages_blocks_and_swaps_to_rgba() {
        let (width, height, rgba) = halves().downscaled_rgba(2).expect("scaled");
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba, vec![0, 0, 255, 255, 255, 0, 0, 255]);
        // A block that mixes colors gives their mean.
        let (_, _, mixed) = halves().downscaled_rgba(1).expect("scaled");
        assert_eq!(mixed, vec![127, 0, 127, 255]);
    }

    #[test]
    fn downscaling_never_enlarges_and_refuses_what_it_cannot_read() {
        let (width, height, rgba) = halves().downscaled_rgba(640).expect("kept");
        assert_eq!((width, height, rgba.len()), (4, 2, 32));
        assert_eq!(halves().downscaled_rgba(0), None);
        let short = VideoFrame::bgra(1, 0, 4, 2, 20, vec![0; 10]);
        assert_eq!(short.downscaled_rgba(2), None);
    }

    #[test]
    fn a_padded_bgra_frame_is_consistent_and_a_short_one_is_not() {
        let stride = 4 * 3 + 8;
        assert!(VideoFrame::bgra(1, 0, 3, 2, stride, vec![0; stride * 2]).is_consistent());
        // The last row needs only its pixels, not its padding.
        assert!(VideoFrame::bgra(1, 0, 3, 2, stride, vec![0; stride + 12]).is_consistent());
        assert!(!VideoFrame::bgra(1, 0, 3, 2, stride, vec![0; stride + 11]).is_consistent());
        // A stride shorter than the row is a driver bug.
        assert!(!VideoFrame::bgra(1, 0, 3, 2, 8, vec![0; 64]).is_consistent());
        assert!(!VideoFrame::bgra(1, 0, 0, 2, 8, vec![0; 64]).is_consistent());
    }

    fn bgra_pixels(pixels: &[[u8; 3]]) -> Vec<u8> {
        pixels.iter().flat_map(|&[b, g, r]| [b, g, r, 255]).collect()
    }

    #[test]
    fn luma_grid_of_bgra_uses_bt709_weights() {
        let grid = |bgr: [u8; 3]| {
            VideoFrame::bgra(1, 0, 2, 2, 8, bgra_pixels(&[bgr; 4]))
                .luma_grid(2)
                .expect("luma")
                .2
        };
        assert_eq!(grid([255, 255, 255]), vec![255; 4]);
        assert_eq!(grid([0, 0, 255]), vec![54; 4]);
        // (183 * 255 + 128) >> 8 is 182.
        assert_eq!(grid([0, 255, 0]), vec![182; 4]);
    }

    /// An NV12 frame of `width` x 2 pixels with rows `stride` bytes apart, every Y byte `luma`.
    fn nv12_of(luma: u8, width: usize, stride: usize, color: ColorInfo) -> VideoFrame {
        let mut data = Vec::new();
        for _ in 0..2 {
            data.extend((0..stride).map(|x| if x < width { luma } else { 77 }));
        }
        data.extend(std::iter::repeat_n(128, stride));
        VideoFrame::nv12(
            1,
            0,
            (u32::try_from(width).unwrap(), 2),
            color,
            stride,
            stride * 2,
            data,
        )
    }

    #[test]
    fn luma_grid_of_limited_nv12_maps_16_to_0_and_235_to_255() {
        let limited = ColorInfo {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        };
        let full = ColorInfo {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Full,
        };
        assert_eq!(nv12_of(16, 4, 4, limited).luma_grid(4).expect("luma").2, vec![0; 8]);
        assert_eq!(nv12_of(235, 4, 4, limited).luma_grid(4).expect("luma").2, vec![255; 8]);
        assert_eq!(nv12_of(100, 4, 4, full).luma_grid(4).expect("luma").2, vec![100; 8]);
    }

    #[test]
    fn luma_grid_of_nv12_skips_row_padding() {
        // The padding bytes (77) must never reach the mean: 4 pixels of 200 in rows of 8 bytes.
        let (width, height, luma) = nv12_of(200, 4, 8, ColorInfo::RGB).luma_grid(2).expect("luma");
        assert_eq!((width, height, luma), (2, 1, vec![200, 200]));
    }

    #[test]
    fn luma_grid_of_yuy2_reads_every_other_byte() {
        // Y0 U Y1 V per pair of pixels.
        let data = vec![10, 128, 20, 128, 30, 128, 40, 128];
        let frame = VideoFrame {
            seq: 1,
            captured_ns: 0,
            width: 4,
            height: 1,
            color: ColorInfo::RGB,
            pixels: FramePixels::Cpu {
                format: PixelFormat::Yuy2,
                data,
                planes: vec![Plane { offset: 0, stride: 8 }],
            },
        };
        assert_eq!(frame.luma_grid(4).expect("luma").2, vec![10, 20, 30, 40]);
    }

    #[test]
    fn luma_grid_averages_blocks() {
        // Checkerboard of luma 0 and 200 (grey 200 is luma 200 under BT.709 weights).
        let (black, grey) = ([0, 0, 0], [200, 200, 200]);
        let data = bgra_pixels(&[black, grey, black, grey, grey, black, grey, black]);
        let frame = VideoFrame::bgra(1, 0, 4, 2, 16, data);
        assert_eq!(frame.luma_grid(2).expect("luma"), (2, 1, vec![100, 100]));
    }

    #[test]
    fn luma_grid_refuses_short_data_and_zero_width() {
        assert_eq!(VideoFrame::bgra(1, 0, 4, 2, 16, vec![0; 10]).luma_grid(2), None);
        assert_eq!(halves().luma_grid(0), None);
    }

    #[test]
    fn nv12_needs_both_planes() {
        let frame = |planes: Vec<Plane>, len: usize| VideoFrame {
            seq: 1,
            captured_ns: 0,
            width: 4,
            height: 4,
            color: ColorInfo::RGB,
            pixels: FramePixels::Cpu {
                format: PixelFormat::Nv12,
                data: vec![0; len],
                planes,
            },
        };
        let luma = Plane { offset: 0, stride: 4 };
        let chroma = Plane { offset: 16, stride: 4 };
        assert!(frame(vec![luma, chroma], 24).is_consistent());
        assert!(!frame(vec![luma], 24).is_consistent());
        assert!(!frame(vec![luma, chroma], 23).is_consistent());
    }

    #[test]
    fn padded_rows_become_tight_opaque_bgra() {
        // Two rows of one pixel, 6 bytes apart; the last row has no padding.
        let src = [1, 2, 3, 0, 9, 9, 4, 5, 6, 7];
        assert_eq!(
            xrgb_to_bgra(1, 2, 6, &src, false),
            Some(vec![1, 2, 3, 255, 4, 5, 6, 255])
        );
    }

    #[test]
    fn rgbx_swaps_red_and_blue() {
        assert_eq!(xrgb_to_bgra(1, 1, 4, &[1, 2, 3, 4], true), Some(vec![3, 2, 1, 255]));
    }

    #[test]
    fn a_short_buffer_or_stride_is_refused() {
        assert_eq!(xrgb_to_bgra(2, 2, 8, &[0; 15], false), None);
        assert_eq!(xrgb_to_bgra(2, 1, 7, &[0; 16], false), None);
        assert_eq!(xrgb_to_bgra(0, 1, 4, &[0; 4], false), None);
        assert_eq!(xrgb_to_bgra(1, 0, 4, &[0; 4], false), None);
        assert_eq!(xrgb_to_bgra(1, u32::MAX, usize::MAX, &[0; 4], false), None);
    }
}
