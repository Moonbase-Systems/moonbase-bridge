//! What a camera delivers and which mode to ask for (D7), without any operating system calls.
//!
//! The sessions in `windows/camera.rs` and `linux/camera.rs` read the modes from the system and
//! call [`pick_mode`]. Colors are converted here so the same arithmetic serves the CPU path (YUY2, the
//! editor preview) and the test that checks the GPU shader.

use bridge_contract::VideoMode;

use crate::frame::{ColorInfo, ColorMatrix, ColorRange, PixelFormat, Plane, VideoFrame};

/// How a camera sends its pictures. The declaration order is the order of preference (D7): NV12
/// goes to the GPU as it is, YUY2 is converted on the CPU, and a camera that only has MJPEG is
/// asked for NV12, which Media Foundation decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CameraFormat {
    /// Luma plane, then interleaved chroma at half resolution.
    Nv12,
    /// Interleaved luma and chroma.
    Yuy2,
    /// A JPEG per frame.
    Mjpeg,
}

/// One mode a camera can capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraMode {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Frames per second.
    pub frame_rate: f64,
    /// How the frames are sent.
    pub format: CameraFormat,
}

/// What the Program asks of a camera: the size and rate the scene needs. Part of the session key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CameraRequest {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Frames per second.
    pub frame_rate: u32,
}

impl CameraRequest {
    /// The request that satisfies both: the largest size, then the higher rate. Several sources
    /// can show one camera with different settings, and the camera opens once (D6).
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self {
            width: self.width.max(other.width),
            height: self.height.max(other.height),
            frame_rate: self.frame_rate.max(other.frame_rate),
        }
    }
}

/// The mode closest to `request`: size first, then frame rate, then the preferred format.
///
/// Uncompressed modes of many USB cameras run slowly at large sizes, so a size that matches with
/// a rate that does not loses against a compressed mode that matches both.
pub fn pick_mode(modes: &[CameraMode], request: CameraRequest) -> Option<CameraMode> {
    modes.iter().copied().min_by_key(|mode| {
        let size = u64::from(mode.width.abs_diff(request.width)) + u64::from(mode.height.abs_diff(request.height));
        let rate = ((mode.frame_rate - f64::from(request.frame_rate)).abs() * 1000.0).round();
        // A frame rate is a small number; the cast cannot overflow.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rate = rate as u64;
        (size, rate, mode.format)
    })
}

/// The modes the contract lists: one per size and rate whatever the format, largest first.
#[cfg_attr(
    not(any(windows, target_os = "linux")),
    allow(dead_code, reason = "used by the camera lists; tested on every system")
)]
pub(crate) fn video_modes(modes: &[CameraMode]) -> Vec<VideoMode> {
    let mut list: Vec<VideoMode> = Vec::new();
    for mode in modes {
        let rate = (mode.frame_rate > 0.0).then(|| (mode.frame_rate * 100.0).round() / 100.0);
        if !list
            .iter()
            .any(|known| known.width == mode.width && known.height == mode.height && known.frame_rate == rate)
        {
            list.push(VideoMode {
                width: mode.width,
                height: mode.height,
                frame_rate: rate,
            });
        }
    }
    list.sort_by(|a, b| {
        (u64::from(b.width) * u64::from(b.height))
            .cmp(&(u64::from(a.width) * u64::from(a.height)))
            .then(
                b.frame_rate
                    .partial_cmp(&a.frame_rate)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    list
}

impl ColorInfo {
    /// What a camera delivers without saying otherwise: BT.709 from 720 lines up and BT.601
    /// below, over the limited range.
    pub const fn camera_default(height: u32) -> Self {
        Self {
            matrix: if height >= 720 {
                ColorMatrix::Bt709
            } else {
                ColorMatrix::Bt601
            },
            range: ColorRange::Limited,
        }
    }

    /// The color of a camera type from its Media Foundation attributes `MF_MT_YUV_MATRIX` and
    /// `MF_MT_VIDEO_NOMINAL_RANGE`. An absent or unknown value falls back to [`Self::camera_default`].
    pub const fn from_media_foundation(matrix: Option<u32>, range: Option<u32>, height: u32) -> Self {
        let default = Self::camera_default(height);
        Self {
            matrix: match matrix {
                // MFVideoTransferMatrix_BT709, then _BT601.
                Some(1) => ColorMatrix::Bt709,
                Some(2) => ColorMatrix::Bt601,
                _ => default.matrix,
            },
            range: match range {
                // MFNominalRange_0_255, then _16_235.
                Some(1) => ColorRange::Full,
                Some(2) => ColorRange::Limited,
                _ => default.range,
            },
        }
    }

    /// The color of a V4L2 format from its `colorspace`, `ycbcr_enc` and `quantization`. An
    /// explicit encoding wins over the colorspace. The default encoding is the one the kernel
    /// gives that colorspace (`V4L2_MAP_YCBCR_ENC_DEFAULT`): most USB cameras say sRGB and
    /// nothing else, which is BT.601 at every size. A driver that names no colorspace, or one
    /// Bridge has no matrix for, falls back to [`Self::camera_default`].
    pub const fn from_v4l2(colorspace: u32, ycbcr_enc: u32, quantization: u32, height: u32) -> Self {
        let default = Self::camera_default(height);
        Self {
            matrix: match (ycbcr_enc, colorspace) {
                // V4L2_YCBCR_ENC_709 and _XV709, or the default encoding of V4L2_COLORSPACE_REC709
                // and _DCI_P3.
                (2 | 4, _) | (0, 3 | 12) => ColorMatrix::Bt709,
                // V4L2_YCBCR_ENC_601 and _XV601, or the default encoding of V4L2_COLORSPACE_SMPTE170M,
                // _470_SYSTEM_M, _470_SYSTEM_BG, _JPEG, _SRGB and _OPRGB.
                (1 | 3, _) | (0, 1 | 5..=9) => ColorMatrix::Bt601,
                _ => default.matrix,
            },
            range: match (quantization, colorspace) {
                // V4L2_QUANTIZATION_FULL_RANGE, or the default of V4L2_COLORSPACE_JPEG, then _LIM_RANGE.
                (1, _) | (0, 7) => ColorRange::Full,
                (2, _) => ColorRange::Limited,
                _ => default.range,
            },
        }
    }

    /// Red, green and blue for one YUV sample. A frame that is already RGB is read as BT.709.
    pub fn yuv_to_rgb(self, y: u8, u: u8, v: u8) -> [u8; 3] {
        let (kr, kb) = match self.matrix {
            ColorMatrix::Bt601 => (0.299_f32, 0.114_f32),
            ColorMatrix::Bt709 | ColorMatrix::Rgb => (0.2126_f32, 0.0722_f32),
        };
        let kg = 1.0 - kr - kb;
        let (luma, chroma) = match self.range {
            ColorRange::Full => ((f32::from(y)) / 255.0, 1.0 / 255.0),
            ColorRange::Limited => ((f32::from(y) - 16.0) / 219.0, 1.0 / 224.0),
        };
        let cb = (f32::from(u) - 128.0) * chroma;
        let cr = (f32::from(v) - 128.0) * chroma;
        let red = luma + 2.0 * (1.0 - kr) * cr;
        let blue = luma + 2.0 * (1.0 - kb) * cb;
        let green = (luma - kr * red - kb * blue) / kg;
        [to_byte(red), to_byte(green), to_byte(blue)]
    }
}

fn to_byte(value: f32) -> u8 {
    // Clamped to the byte range first, so the cast is exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    byte
}

/// YUY2 rows of `stride` bytes as BGRA with tight rows. `None` when `data` is short.
pub fn yuy2_to_bgra(width: u32, height: u32, stride: usize, color: ColorInfo, data: &[u8]) -> Option<Vec<u8>> {
    let (columns, rows) = (width as usize, height as usize);
    let row_bytes = columns.div_ceil(2) * 4;
    if columns == 0 || rows == 0 || stride < row_bytes || data.len() < (rows - 1) * stride + row_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(columns * rows * 4);
    for row in 0..rows {
        let line = &data[row * stride..row * stride + row_bytes];
        for (pair, group) in line.as_chunks::<4>().0.iter().enumerate() {
            let [first, cb, second, cr] = *group;
            let rgb = color.yuv_to_rgb(first, cb, cr);
            out.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
            if pair * 2 + 1 < columns {
                let rgb = color.yuv_to_rgb(second, cb, cr);
                out.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
            }
        }
    }
    Some(out)
}

/// NV12 as BGRA with tight rows. `None` when a plane is short.
pub fn nv12_to_bgra(width: u32, height: u32, color: ColorInfo, data: &[u8], planes: &[Plane]) -> Option<Vec<u8>> {
    let (columns, rows) = (width as usize, height as usize);
    let [luma, chroma] = planes else {
        return None;
    };
    let chroma_rows = rows.div_ceil(2);
    let chroma_bytes = columns.div_ceil(2) * 2;
    if columns == 0
        || rows == 0
        || luma.stride < columns
        || chroma.stride < chroma_bytes
        || data.len() < luma.offset + (rows - 1) * luma.stride + columns
        || data.len() < chroma.offset + (chroma_rows - 1) * chroma.stride + chroma_bytes
    {
        return None;
    }
    let mut out = Vec::with_capacity(columns * rows * 4);
    for row in 0..rows {
        let luma_line = &data[luma.offset + row * luma.stride..];
        let chroma_line = &data[chroma.offset + (row / 2) * chroma.stride..];
        for (column, &luma_value) in luma_line[..columns].iter().enumerate() {
            let pair = (column / 2) * 2;
            let rgb = color.yuv_to_rgb(luma_value, chroma_line[pair], chroma_line[pair + 1]);
            out.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    }
    Some(out)
}

impl VideoFrame {
    /// An NV12 frame: the luma plane, then the chroma plane at `chroma_offset`, both with rows of
    /// `stride` bytes.
    #[must_use]
    pub fn nv12(
        seq: u64,
        captured_ns: u64,
        (width, height): (u32, u32),
        color: ColorInfo,
        stride: usize,
        chroma_offset: usize,
        data: Vec<u8>,
    ) -> Self {
        Self {
            seq,
            captured_ns,
            width,
            height,
            color,
            pixels: crate::frame::FramePixels::Cpu {
                format: PixelFormat::Nv12,
                data,
                planes: vec![
                    Plane { offset: 0, stride },
                    Plane {
                        offset: chroma_offset,
                        stride,
                    },
                ],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn mode(width: u32, height: u32, frame_rate: f64, format: CameraFormat) -> CameraMode {
        CameraMode {
            width,
            height,
            frame_rate,
            format,
        }
    }

    const fn request(width: u32, height: u32, frame_rate: u32) -> CameraRequest {
        CameraRequest {
            width,
            height,
            frame_rate,
        }
    }

    #[test]
    fn the_contract_lists_each_size_and_rate_once_largest_first() {
        let mode = |width, height, frame_rate, format| CameraMode {
            width,
            height,
            frame_rate,
            format,
        };
        let list = video_modes(&[
            mode(640, 480, 30.0, CameraFormat::Yuy2),
            mode(1920, 1080, 30.0, CameraFormat::Mjpeg),
            mode(1920, 1080, 30.0, CameraFormat::Nv12),
            mode(1920, 1080, 60.0, CameraFormat::Mjpeg),
            mode(1280, 720, 29.97003, CameraFormat::Nv12),
        ]);
        let sizes: Vec<_> = list
            .iter()
            .map(|mode| (mode.width, mode.height, mode.frame_rate))
            .collect();
        assert_eq!(
            sizes,
            vec![
                (1920, 1080, Some(60.0)),
                (1920, 1080, Some(30.0)),
                (1280, 720, Some(29.97)),
                (640, 480, Some(30.0)),
            ]
        );
    }

    #[test]
    fn v4l2_colors_are_read_and_unknown_ones_get_the_default() {
        let color = |matrix, range| ColorInfo { matrix, range };
        let bt601_full = color(ColorMatrix::Bt601, ColorRange::Full);
        let bt709 = color(ColorMatrix::Bt709, ColorRange::Limited);
        // REC709 and SMPTE170M colorspaces with the default encoding.
        assert_eq!(ColorInfo::from_v4l2(3, 0, 0, 480), bt709);
        assert_eq!(ColorInfo::from_v4l2(1, 0, 1, 1080), bt601_full);
        // An explicit encoding wins over the colorspace.
        assert_eq!(ColorInfo::from_v4l2(3, 1, 1, 1080), bt601_full);
        assert_eq!(ColorInfo::from_v4l2(1, 2, 2, 480), bt709);
        // What most USB cameras say: sRGB and the defaults. BT.601 also at 1080 lines.
        let bt601 = color(ColorMatrix::Bt601, ColorRange::Limited);
        assert_eq!(ColorInfo::from_v4l2(8, 0, 0, 1080), bt601);
        assert_eq!(ColorInfo::from_v4l2(8, 2, 0, 1080), bt709);
        // JPEG is BT.601 over the full range, unless the driver says otherwise.
        assert_eq!(ColorInfo::from_v4l2(7, 0, 0, 1080), bt601_full);
        assert_eq!(ColorInfo::from_v4l2(7, 0, 2, 1080), bt601);
        // No colorspace, BT.2020 and nonsense values.
        for (colorspace, encoding, quantization) in [(0, 0, 0), (10, 6, 0), (99, 99, 99)] {
            for height in [480, 1080] {
                assert_eq!(
                    ColorInfo::from_v4l2(colorspace, encoding, quantization, height),
                    ColorInfo::camera_default(height)
                );
            }
        }
    }

    #[test]
    fn the_closest_size_wins_before_the_rate() {
        let modes = [
            mode(1280, 720, 60.0, CameraFormat::Nv12),
            mode(1920, 1080, 30.0, CameraFormat::Nv12),
            mode(640, 480, 30.0, CameraFormat::Nv12),
        ];
        assert_eq!(pick_mode(&modes, request(1920, 1080, 60)), Some(modes[1]));
        assert_eq!(pick_mode(&modes, request(1280, 720, 30)), Some(modes[0]));
        assert_eq!(pick_mode(&modes, request(700, 500, 30)), Some(modes[2]));
    }

    #[test]
    fn the_rate_decides_between_equal_sizes_and_the_format_between_equal_rates() {
        let modes = [
            mode(1920, 1080, 5.0, CameraFormat::Yuy2),
            mode(1920, 1080, 30.0, CameraFormat::Mjpeg),
            mode(1920, 1080, 30.0, CameraFormat::Nv12),
        ];
        // Uncompressed 1080p at 5 fps loses against a mode that runs at the asked rate.
        assert_eq!(pick_mode(&modes, request(1920, 1080, 30)), Some(modes[2]));
        let no_nv12 = &modes[..2];
        assert_eq!(pick_mode(no_nv12, request(1920, 1080, 30)), Some(modes[1]));
        assert_eq!(pick_mode(no_nv12, request(1920, 1080, 5)), Some(modes[0]));
        assert_eq!(pick_mode(&[], request(1920, 1080, 30)), None);
    }

    #[test]
    fn several_sources_with_one_camera_ask_for_the_largest() {
        let merged = request(1280, 720, 60).max(request(1920, 1080, 30));
        assert_eq!(merged, request(1920, 1080, 60));
    }

    #[test]
    fn media_foundation_color_falls_back_to_the_height() {
        let hd = ColorInfo::from_media_foundation(None, None, 1080);
        assert_eq!((hd.matrix, hd.range), (ColorMatrix::Bt709, ColorRange::Limited));
        let sd = ColorInfo::from_media_foundation(None, None, 480);
        assert_eq!(sd.matrix, ColorMatrix::Bt601);
        let said = ColorInfo::from_media_foundation(Some(2), Some(1), 1080);
        assert_eq!((said.matrix, said.range), (ColorMatrix::Bt601, ColorRange::Full));
        let unknown = ColorInfo::from_media_foundation(Some(99), Some(0), 1080);
        assert_eq!(unknown, ColorInfo::camera_default(1080));
    }

    const fn info(matrix: ColorMatrix, range: ColorRange) -> ColorInfo {
        ColorInfo { matrix, range }
    }

    fn near(actual: [u8; 3], expected: [u8; 3]) {
        for (a, e) in actual.iter().zip(expected) {
            assert!(a.abs_diff(e) <= 2, "{actual:?} is not within 2 of {expected:?}");
        }
    }

    #[test]
    fn limited_range_black_and_white_map_to_the_ends() {
        let color = info(ColorMatrix::Bt709, ColorRange::Limited);
        near(color.yuv_to_rgb(16, 128, 128), [0, 0, 0]);
        near(color.yuv_to_rgb(235, 128, 128), [255, 255, 255]);
        near(color.yuv_to_rgb(126, 128, 128), [128, 128, 128]);
    }

    #[test]
    fn full_range_uses_every_value() {
        let color = info(ColorMatrix::Bt709, ColorRange::Full);
        near(color.yuv_to_rgb(0, 128, 128), [0, 0, 0]);
        near(color.yuv_to_rgb(255, 128, 128), [255, 255, 255]);
    }

    #[test]
    fn the_matrices_differ_on_saturated_colors() {
        // The 75 % color bars, limited range, as the standard defines them.
        for (matrix, red, green, blue) in [
            // Y, Cb, Cr of 100 % red.
            (ColorMatrix::Bt709, (63, 102, 240), (173, 42, 26), (32, 240, 118)),
            (ColorMatrix::Bt601, (81, 90, 240), (145, 54, 34), (41, 240, 110)),
        ] {
            let color = info(matrix, ColorRange::Limited);
            near(color.yuv_to_rgb(red.0, red.1, red.2), [255, 0, 0]);
            near(color.yuv_to_rgb(green.0, green.1, green.2), [0, 255, 0]);
            near(color.yuv_to_rgb(blue.0, blue.1, blue.2), [0, 0, 255]);
        }
    }

    #[test]
    fn yuy2_converts_pairs_and_odd_widths() {
        let color = info(ColorMatrix::Bt709, ColorRange::Limited);
        // Two pixels: black and white share chroma.
        let data = [16, 128, 235, 128];
        let bgra = yuy2_to_bgra(2, 1, 4, color, &data).expect("two pixels");
        assert_eq!(bgra.len(), 8);
        near([bgra[2], bgra[1], bgra[0]], [0, 0, 0]);
        near([bgra[6], bgra[5], bgra[4]], [255, 255, 255]);
        assert_eq!(bgra[3], 255);
        // An odd width keeps the last pixel and drops the pair's second sample.
        let odd = yuy2_to_bgra(1, 1, 4, color, &data).expect("one pixel");
        assert_eq!(odd.len(), 4);
        assert!(yuy2_to_bgra(2, 1, 4, color, &data[..3]).is_none());
    }

    #[test]
    fn nv12_reads_padded_rows_and_shared_chroma() {
        let color = info(ColorMatrix::Bt709, ColorRange::Limited);
        // 2 x 2, rows padded to 4 bytes, chroma after the two luma rows.
        let data = [16, 235, 0, 0, 235, 16, 0, 0, 128, 128, 0, 0];
        let planes = [Plane { offset: 0, stride: 4 }, Plane { offset: 8, stride: 4 }];
        let bgra = nv12_to_bgra(2, 2, color, &data, &planes).expect("a frame");
        assert_eq!(bgra.len(), 16);
        near([bgra[2], bgra[1], bgra[0]], [0, 0, 0]);
        near([bgra[6], bgra[5], bgra[4]], [255, 255, 255]);
        near([bgra[10], bgra[9], bgra[8]], [255, 255, 255]);
        near([bgra[14], bgra[13], bgra[12]], [0, 0, 0]);
        assert!(nv12_to_bgra(2, 2, color, &data[..9], &planes).is_none());
    }

    #[test]
    fn an_nv12_frame_is_consistent_when_its_planes_fit() {
        let frame = VideoFrame::nv12(1, 0, (4, 2), ColorInfo::camera_default(2), 4, 8, vec![0; 12]);
        assert!(frame.is_consistent());
        let short = VideoFrame::nv12(1, 0, (4, 2), ColorInfo::camera_default(2), 4, 8, vec![0; 11]);
        assert!(!short.is_consistent());
    }
}
