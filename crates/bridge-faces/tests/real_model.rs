//! Runs the real model from an installed package. Needs ONNX Runtime and the model, so it is
//! ignored by default:
//!
//! ```text
//! MOONBASE_FACE_DIR=<modules>/face/1.0.0 [MOONBASE_FACE_IMAGE=<picture>] \
//!   cargo nextest run -p bridge-faces --run-ignored only
//! ```
//!
//! ONNX Runtime loads its library once per process, so run these with nextest, which gives each
//! test its own process (`a_wrong_runtime_path_is_refused_without_a_panic` relies on it).

use std::path::PathBuf;

use bridge_faces::{Detector, FacePicture, find_in_package};

fn package() -> (PathBuf, PathBuf) {
    let dir = std::env::var_os("MOONBASE_FACE_DIR").expect("MOONBASE_FACE_DIR names an installed package");
    find_in_package(&PathBuf::from(dir)).expect("the package holds the library and the model")
}

fn detector() -> Detector {
    let (runtime, model) = package();
    Detector::load(&runtime, &model).expect("the model loads")
}

/// A 16:9 piece from the top of the picture (5 % down), scaled to 320 pixels wide.
fn picture_of(path: &std::path::Path) -> FacePicture {
    let image = image::open(path).expect("the picture opens").to_rgba8();
    let (w, h) = image.dimensions();
    let crop_h = (w * 9 / 16).min(h);
    let top = (h / 20).min(h - crop_h);
    let piece = image::imageops::crop_imm(&image, 0, top, w, crop_h).to_image();
    let small = image::imageops::resize(&piece, 320, 180, image::imageops::FilterType::Triangle);
    FacePicture {
        camera_id: "test".to_owned(),
        width: 320,
        height: 180,
        rgba: small.into_raw(),
    }
}

#[test]
#[ignore = "needs MOONBASE_FACE_DIR with an installed package"]
fn the_model_loads_and_a_run_has_the_expected_shapes() {
    let mut detector = detector();
    // `detect` checks the shapes of both outputs and gives `Shape` when they differ.
    let faces = detector
        .detect(&FacePicture {
            camera_id: "zeros".to_owned(),
            width: 320,
            height: 180,
            rgba: vec![0; 320 * 180 * 4],
        })
        .expect("a run");
    assert!(faces.is_empty());
}

#[test]
#[ignore = "needs MOONBASE_FACE_DIR with an installed package"]
fn a_flat_grey_picture_has_no_face() {
    let mut detector = detector();
    let grey = FacePicture {
        camera_id: "grey".to_owned(),
        width: 320,
        height: 180,
        rgba: vec![128; 320 * 180 * 4],
    };
    assert!(detector.detect(&grey).expect("a run").is_empty());
}

#[test]
#[ignore = "needs MOONBASE_FACE_DIR with an installed package and MOONBASE_FACE_IMAGE"]
fn the_picture_in_moonbase_face_image_has_a_face() {
    let image = PathBuf::from(std::env::var_os("MOONBASE_FACE_IMAGE").expect("MOONBASE_FACE_IMAGE names a picture"));
    let mut detector = detector();
    let faces = detector.detect(&picture_of(&image)).expect("a run");
    assert!(!faces.is_empty(), "no face found");
}

#[test]
#[ignore = "needs MOONBASE_FACE_DIR with an installed package"]
fn a_wrong_runtime_path_is_refused_without_a_panic() {
    let (_, model) = package();
    let error =
        Detector::load(std::path::Path::new("/nonexistent/libonnxruntime.so.1.31.0"), &model).expect_err("no library");
    assert!(matches!(error, bridge_faces::FaceError::WrongRuntime(None)), "{error}");
    assert!(!bridge_faces::library_loaded());
}
