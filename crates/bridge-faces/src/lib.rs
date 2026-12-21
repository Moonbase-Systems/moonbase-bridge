//! Face detection for the director (stage 11, part H). ONNX Runtime is loaded at run time from
//! the downloaded package; Bridge builds and runs without it.
//!
//! The model is `UltraFace` RFB-320 (MIT). Its graph already decodes the boxes: the output `boxes`
//! holds corners `[x1, y1, x2, y2]` in 0..1 and `scores` holds `[background, face]` for each of
//! 4420 anchors. What is left is a threshold and non-maximum suppression, which [`decode`] does.
//! The functions that prepare the picture and read the output do not touch ONNX Runtime, so
//! their tests run without the package.

mod detector;

use std::path::Path;

pub use detector::{Detector, library_loaded};

/// Model input width.
pub const INPUT_WIDTH: u32 = 320;
/// Model input height.
pub const INPUT_HEIGHT: u32 = 240;
/// Width of the pictures the frames thread makes for the model.
pub const PICTURE_WIDTH: u32 = 320;
/// A face counts above this score (reference: 0.7).
pub const SCORE_THRESHOLD: f32 = 0.7;
/// Boxes overlapping more than this are one face (reference: 0.3).
pub const IOU_THRESHOLD: f32 = 0.3;
/// Best candidates kept before suppression (reference: 200).
pub const CANDIDATES: usize = 200;

/// A small RGBA picture of one studio camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FacePicture {
    /// The studio camera id of the document.
    pub camera_id: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes, rows without padding.
    pub rgba: Vec<u8>,
}

/// A face in 0..1 picture coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceBox {
    /// Left.
    pub x1: f32,
    /// Top.
    pub y1: f32,
    /// Right.
    pub x2: f32,
    /// Bottom.
    pub y2: f32,
    /// Score of the face class.
    pub score: f32,
}

/// Why the model did not load or did not run.
#[derive(Debug, thiserror::Error)]
pub enum FaceError {
    /// The library is not ONNX Runtime 1.31 (`None`: it does not load or does not say).
    #[error("this is not ONNX Runtime 1.31 (found {0:?})")]
    WrongRuntime(Option<u32>),
    /// The library or the model does not load.
    #[error("load: {0}")]
    Load(String),
    /// A run failed.
    #[error("run: {0}")]
    Run(String),
    /// An output has another shape than the model should give.
    #[error("shape: {0}")]
    Shape(String),
}

impl FaceError {
    /// The `module_error` code of the contract for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::WrongRuntime(_) | Self::Load(_) => "load_failed",
            Self::Run(_) | Self::Shape(_) => "model_failed",
        }
    }
}

/// `[1, 3, 240, 320]` f32, RGB, `(v - 127) / 128`, the picture stretched to 320×240 by the nearest
/// row and column (as the reference code does). `None` when `rgba` is short or a side is 0.
pub fn input_tensor(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<f32>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() < w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    let (out_w, out_h) = (INPUT_WIDTH as usize, INPUT_HEIGHT as usize);
    let plane = out_w * out_h;
    let mut out = vec![0.0_f32; 3 * plane];
    for y in 0..out_h {
        let source_row = (y * h / out_h) * w;
        for x in 0..out_w {
            let pixel = (source_row + x * w / out_w) * 4;
            for channel in 0..3 {
                out[channel * plane + y * out_w + x] = (f32::from(rgba[pixel + channel]) - 127.0) / 128.0;
            }
        }
    }
    Some(out)
}

/// Intersection over union of two boxes.
pub fn iou(a: &FaceBox, b: &FaceBox) -> f32 {
    let width = (a.x2.min(b.x2) - a.x1.max(b.x1)).max(0.0);
    let height = (a.y2.min(b.y2) - a.y1.max(b.y1)).max(0.0);
    let inter = width * height;
    let area = |f: &FaceBox| (f.x2 - f.x1).max(0.0) * (f.y2 - f.y1).max(0.0);
    let union = area(a) + area(b) - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

/// Faces from the two outputs: `scores` `[n, 2]` (background, face), `boxes` `[n, 4]` corners 0..1.
/// Score above [`SCORE_THRESHOLD`], the [`CANDIDATES`] best, then greedy suppression at
/// [`IOU_THRESHOLD`], best first.
pub fn decode(scores: &[f32], boxes: &[f32]) -> Vec<FaceBox> {
    let n = (scores.len() / 2).min(boxes.len() / 4);
    let mut candidates: Vec<FaceBox> = (0..n)
        .filter_map(|i| {
            let score = scores[2 * i + 1];
            (score > SCORE_THRESHOLD).then(|| FaceBox {
                x1: boxes[4 * i],
                y1: boxes[4 * i + 1],
                x2: boxes[4 * i + 2],
                y2: boxes[4 * i + 3],
                score,
            })
        })
        .collect();
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    candidates.truncate(CANDIDATES);
    let mut kept: Vec<FaceBox> = Vec::new();
    for candidate in candidates {
        if kept.iter().all(|k| iou(k, &candidate) <= IOU_THRESHOLD) {
            kept.push(candidate);
        }
    }
    kept
}

/// For the tests and the example: the library and the model in a package folder. Bridge takes the
/// paths from the installed package instead.
pub fn find_in_package(dir: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let mut runtime = None;
    let mut model = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("libonnxruntime.so") || name == "onnxruntime.dll" {
            runtime = Some(entry.path());
        } else if Path::new(&name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("onnx"))
        {
            model = Some(entry.path());
        }
    }
    Some((runtime?, model?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(x1: f32, y1: f32, x2: f32, y2: f32, score: f32) -> FaceBox {
        FaceBox { x1, y1, x2, y2, score }
    }

    #[test]
    fn input_tensor_normalises_and_orders_channels() {
        let rgba = [255, 127, 0, 255].repeat(4);
        let tensor = input_tensor(2, 2, &rgba).expect("tensor");
        let plane = (INPUT_WIDTH * INPUT_HEIGHT) as usize;
        assert_eq!(tensor.len(), 3 * plane);
        assert!((tensor[0] - 1.0).abs() < 1e-6);
        assert!(tensor[plane].abs() < 1e-6);
        assert!((tensor[2 * plane] + 127.0 / 128.0).abs() < 1e-6);
    }

    #[test]
    fn input_tensor_stretches_16_9_to_4_3() {
        let (w, h) = (320_usize, 180_usize);
        let mut rgba = vec![0_u8; w * h * 4];
        for pixel in rgba[..w * 4].chunks_mut(4) {
            pixel.copy_from_slice(&[255, 255, 255, 255]);
        }
        // The last source row is red: output row 239 must read it (239 * 180 / 240 = 179).
        for pixel in rgba[(h - 1) * w * 4..].chunks_mut(4) {
            pixel.copy_from_slice(&[255, 0, 0, 255]);
        }
        let tensor = input_tensor(320, 180, &rgba).expect("tensor");
        let out_w = INPUT_WIDTH as usize;
        assert!((tensor[0] - 1.0).abs() < 1e-6, "row 0 is the white row");
        assert!((tensor[out_w * 5] + 127.0 / 128.0).abs() < 1e-6, "row 5 is black");
        let plane = out_w * INPUT_HEIGHT as usize;
        let last = (INPUT_HEIGHT as usize - 1) * out_w;
        assert!((tensor[last] - 1.0).abs() < 1e-6, "red channel of the last row");
        assert!(
            (tensor[plane + last] + 127.0 / 128.0).abs() < 1e-6,
            "green channel of the last row"
        );
    }

    #[test]
    fn input_tensor_refuses_short_data() {
        assert_eq!(input_tensor(4, 4, &[0; 10]), None);
        assert_eq!(input_tensor(0, 4, &[]), None);
        assert_eq!(input_tensor(4, 0, &[]), None);
    }

    #[test]
    fn decode_keeps_scores_above_the_threshold() {
        let scores = [0.31, 0.69, 0.29, 0.71, 0.05, 0.95];
        let boxes = [0.0, 0.0, 0.1, 0.1, 0.3, 0.3, 0.4, 0.4, 0.6, 0.6, 0.7, 0.7];
        let faces = decode(&scores, &boxes);
        assert_eq!(faces.len(), 2);
        assert!((faces[0].score - 0.95).abs() < 1e-6);
        assert!((faces[1].score - 0.71).abs() < 1e-6);
    }

    #[test]
    fn decode_merges_overlapping_boxes() {
        // Same corner: half the height gives IoU 0.5, a fifth of the width gives IoU 0.2.
        let a = face(0.0, 0.0, 0.4, 0.4, 0.9);
        let near = face(0.0, 0.0, 0.4, 0.4 * 0.5, 0.8); // IoU 0.5
        assert!((iou(&a, &near) - 0.5).abs() < 1e-6);
        let far = face(0.0, 0.0, 0.4 * 0.2, 0.4, 0.8); // IoU 0.2
        assert!((iou(&a, &far) - 0.2).abs() < 1e-6);
        let pack = |boxes: &[FaceBox]| -> (Vec<f32>, Vec<f32>) {
            let scores = boxes.iter().flat_map(|b| [1.0 - b.score, b.score]).collect();
            let coords = boxes.iter().flat_map(|b| [b.x1, b.y1, b.x2, b.y2]).collect();
            (scores, coords)
        };
        let (s, c) = pack(&[a, near]);
        assert_eq!(decode(&s, &c).len(), 1);
        let (s, c) = pack(&[a, far]);
        assert_eq!(decode(&s, &c).len(), 2);
    }

    #[test]
    fn decode_keeps_at_most_200_candidates() {
        let n = 300_u16;
        let mut scores = Vec::new();
        let mut boxes = Vec::new();
        for i in 0..n {
            scores.extend([0.1, 0.9]);
            // Disjoint boxes on a grid of 20 columns.
            let (col, row) = (f32::from(i % 20), f32::from(i / 20));
            boxes.extend([col * 0.05, row * 0.05, col * 0.05 + 0.04, row * 0.05 + 0.04]);
        }
        assert_eq!(decode(&scores, &boxes).len(), CANDIDATES);
    }

    #[test]
    fn decode_of_nothing_is_empty() {
        assert!(decode(&[], &[]).is_empty());
        let scores = [1.0, 0.0].repeat(5);
        let boxes = [0.0, 0.0, 1.0, 1.0].repeat(5);
        assert!(decode(&scores, &boxes).is_empty());
    }

    #[test]
    fn iou_of_disjoint_is_zero_and_of_equal_is_one() {
        let a = face(0.0, 0.0, 0.2, 0.2, 1.0);
        assert!(iou(&a, &face(0.5, 0.5, 0.7, 0.7, 1.0)).abs() < 1e-9);
        assert!((iou(&a, &a) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn errors_map_to_contract_codes() {
        assert_eq!(FaceError::WrongRuntime(None).code(), "load_failed");
        assert_eq!(FaceError::Load(String::new()).code(), "load_failed");
        assert_eq!(FaceError::Run(String::new()).code(), "model_failed");
        assert_eq!(FaceError::Shape(String::new()).code(), "model_failed");
    }
}
