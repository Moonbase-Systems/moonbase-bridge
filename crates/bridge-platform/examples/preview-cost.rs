//! Cost of one source preview frame on the CPU: scaling a 1080p BGRA frame and encoding a JPEG.

#![allow(clippy::print_stdout, clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::time::Instant;

use bridge_platform::VideoFrame;

fn main() {
    let (width, height) = (1920_u32, 1080_u32);
    let mut data = vec![0_u8; (width * height * 4) as usize];
    for (index, byte) in data.iter_mut().enumerate() {
        *byte = (index * 31 % 251) as u8;
    }
    let frame = VideoFrame::bgra(1, 0, width, height, (width * 4) as usize, data);
    for target in [960, 640] {
        let mut scale = Vec::new();
        let mut encode = Vec::new();
        for _ in 0..10 {
            let begin = Instant::now();
            let (w, h, rgba) = frame.downscaled_rgba(target).unwrap();
            scale.push(begin.elapsed().as_secs_f64() * 1000.0);
            let begin = Instant::now();
            let rgb = image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(w, h, rgba).unwrap()).into_rgb8();
            let mut bytes = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 75)
                .encode(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
                .unwrap();
            encode.push(begin.elapsed().as_secs_f64() * 1000.0);
        }
        scale.sort_by(f64::total_cmp);
        encode.sort_by(f64::total_cmp);
        println!("1080p -> {target}: scale {:.1} ms, jpeg {:.1} ms", scale[5], encode[5]);
    }
}
