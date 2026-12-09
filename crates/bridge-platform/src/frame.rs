//! One picture from a live source (D1).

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

/// The bytes of a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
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
}

/// One frame of a live source.
#[derive(Debug, Clone, PartialEq, Eq)]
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

    /// Whether the bytes cover what the size and the planes promise. A driver that hands out a
    /// short buffer would otherwise crash the upload.
    pub fn is_consistent(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let FramePixels::Cpu { format, data, planes } = &self.pixels;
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
}
