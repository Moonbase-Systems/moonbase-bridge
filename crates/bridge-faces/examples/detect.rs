//! `cargo run -p bridge-faces --example detect -- <package folder> <picture>`
//!
//! Prints the faces of a picture and the mean time of `detect` over 20 runs, to measure the cost
//! on a machine (Linux or Windows).

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::path::PathBuf;
use std::time::Instant;

use bridge_faces::{Detector, FacePicture, find_in_package};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(dir), Some(picture)) = (args.next(), args.next()) else {
        eprintln!("usage: detect <package folder> <picture>");
        std::process::exit(2);
    };
    let (runtime, model) = find_in_package(&PathBuf::from(dir)).expect("the folder holds the library and the model");
    let mut detector = Detector::load(&runtime, &model).expect("the model loads");

    let image = image::open(picture).expect("the picture opens").to_rgba8();
    let (w, h) = image.dimensions();
    let crop_h = (w * 9 / 16).min(h);
    let top = (h / 20).min(h - crop_h);
    let piece = image::imageops::crop_imm(&image, 0, top, w, crop_h).to_image();
    let small = image::imageops::resize(&piece, 320, 180, image::imageops::FilterType::Triangle);
    let picture = FacePicture {
        camera_id: "example".to_owned(),
        width: 320,
        height: 180,
        rgba: small.into_raw(),
    };

    let faces = detector.detect(&picture).expect("a run");
    println!("{} face(s)", faces.len());
    for face in &faces {
        println!(
            "  {:.2} at ({:.2}, {:.2})-({:.2}, {:.2})",
            face.score, face.x1, face.y1, face.x2, face.y2
        );
    }
    let started = Instant::now();
    for _ in 0..20 {
        detector.detect(&picture).expect("a run");
    }
    println!("detect: {:?} on average over 20 runs", started.elapsed() / 20);
}
