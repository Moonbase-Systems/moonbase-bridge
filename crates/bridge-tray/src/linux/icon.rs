//! The `.ico` files of the states as the pixmaps `StatusNotifierItem` takes: ARGB32, big endian,
//! top row first.

use crate::api::IconState;
use crate::icon;

/// Sizes offered; the tray host picks one.
const SIZES: [u32; 4] = [24, 32, 48, 64];

/// One picture: width, height and ARGB bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixmap {
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
    /// `width * height * 4` bytes, A, R, G, B.
    pub data: Vec<u8>,
}

/// The pixmaps of `state`.
pub fn pixmaps(state: IconState) -> Vec<Pixmap> {
    SIZES
        .iter()
        .filter_map(|&size| icon::pick(icon::ico(state), size).and_then(decode_dib))
        .collect()
}

/// A 32-bit DIB as it sits in an `.ico`: a 40-byte header whose height counts the mask too, then
/// BGRA rows from the bottom up. `None` for anything else.
fn decode_dib(dib: &[u8]) -> Option<Pixmap> {
    let long = |at: usize| Some(i32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?));
    let width = long(4)?;
    let height = long(8)? / 2;
    let bits = u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?);
    if long(0)? != 40 || bits != 32 || !(1..=512).contains(&width) || !(1..=512).contains(&height) {
        return None;
    }
    let stride = usize::try_from(width).ok()? * 4;
    let pixels = dib.get(40..40 + stride * usize::try_from(height).ok()?)?;
    let data = pixels
        .chunks_exact(stride)
        .rev()
        .flat_map(|row| row.as_chunks::<4>().0.iter().flat_map(|&[b, g, r, a]| [a, r, g, b]))
        .collect();
    Some(Pixmap { width, height, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_has_every_size() {
        for state in [IconState::Normal, IconState::Update, IconState::Live, IconState::Error] {
            let pixmaps = pixmaps(state);
            assert_eq!(pixmaps.len(), SIZES.len(), "{state:?}");
            for (pixmap, size) in pixmaps.iter().zip(SIZES) {
                assert_eq!(pixmap.width, i32::try_from(size).unwrap_or(0));
                assert_eq!(pixmap.data.len(), (size * size * 4) as usize);
                assert!(pixmap.data.as_chunks::<4>().0.iter().any(|pixel| pixel[0] != 0));
            }
        }
    }

    #[test]
    fn rows_are_turned_over_and_channels_reordered() {
        let mut dib = vec![0_u8; 40];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 4;
        dib[14] = 32;
        dib.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let pixmap = decode_dib(&dib).expect("a picture");
        assert_eq!(pixmap.data, [8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(decode_dib(&dib[..44]), None);
        assert_eq!(decode_dib(b"\x89PNG"), None);
    }
}
