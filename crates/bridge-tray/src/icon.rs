//! Icons of the tray.

use crate::api::IconState;

const NORMAL: &[u8] = include_bytes!("../../../packaging/icons/moonbase-bridge.ico");
const UPDATE: &[u8] = include_bytes!("../../../packaging/icons/moonbase-bridge-update.ico");
const LIVE: &[u8] = include_bytes!("../../../packaging/icons/moonbase-bridge-live.ico");
const ERROR: &[u8] = include_bytes!("../../../packaging/icons/moonbase-bridge-error.ico");

/// The `.ico` file of a state.
pub fn ico(state: IconState) -> &'static [u8] {
    match state {
        IconState::Normal => NORMAL,
        IconState::Update => UPDATE,
        IconState::Live => LIVE,
        IconState::Error => ERROR,
    }
}

/// Picks the entry of an `.ico` file: the smallest at least `size` pixels, else the largest.
/// Returns the image bytes (a DIB or a PNG), as `CreateIconFromResourceEx` takes them.
pub fn pick(ico: &[u8], size: u32) -> Option<&[u8]> {
    let word = |at: usize| Some(u16::from_le_bytes(ico.get(at..at + 2)?.try_into().ok()?));
    let dword = |at: usize| Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?));
    if word(0)? != 0 || word(2)? != 1 {
        return None;
    }
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..usize::from(word(4)?) {
        let at = 6 + 16 * i;
        let width = match *ico.get(at)? {
            0 => 256,
            w => u32::from(w),
        };
        let len = usize::try_from(dword(at + 8)?).ok()?;
        let start = usize::try_from(dword(at + 12)?).ok()?;
        // Skip entries that do not fit in the file.
        if len == 0 || ico.get(start..start.checked_add(len)?).is_none() {
            continue;
        }
        let better = match best {
            None => true,
            Some((w, _, _)) if w >= size => width >= size && width < w,
            Some((w, _, _)) => width > w,
        };
        if better {
            best = Some((width, start, len));
        }
    }
    let (_, start, len) = best?;
    ico.get(start..start + len)
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// An `.ico` with the given widths; the image of entry `i` is `[i; 4]`.
    fn fake(widths: &[u8]) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0, widths.len() as u8, 0];
        let base = 6 + 16 * widths.len();
        for (i, w) in widths.iter().enumerate() {
            out.extend_from_slice(&[*w, *w, 0, 0, 1, 0, 32, 0, 4, 0, 0, 0]);
            out.extend_from_slice(&((base + 4 * i) as u32).to_le_bytes());
        }
        for i in 0..widths.len() {
            out.extend_from_slice(&[i as u8; 4]);
        }
        out
    }

    #[test]
    fn picks_smallest_at_least_size() {
        let f = fake(&[16, 24, 32, 48]);
        assert_eq!(pick(&f, 16), Some(&[0u8; 4][..]));
        assert_eq!(pick(&f, 20), Some(&[1u8; 4][..]));
        assert_eq!(pick(&f, 32), Some(&[2u8; 4][..]));
        assert_eq!(pick(&f, 33), Some(&[3u8; 4][..]));
    }

    #[test]
    fn picks_largest_when_all_are_smaller_and_any_order() {
        let f = fake(&[32, 16, 0, 24]);
        assert_eq!(pick(&f, 300), Some(&[2u8; 4][..]), "width 0 means 256");
        assert_eq!(pick(&f, 20), Some(&[3u8; 4][..]));
        let g = fake(&[48, 16, 32]);
        assert_eq!(pick(&g, 17), Some(&[2u8; 4][..]));
        assert_eq!(pick(&g, 100), Some(&[0u8; 4][..]));
    }

    #[test]
    fn rejects_garbage_and_truncation() {
        assert_eq!(pick(&[], 16), None);
        assert_eq!(pick(b"not an icon", 16), None);
        assert_eq!(pick(&[0, 0, 2, 0, 1, 0], 16), None);
        let f = fake(&[16, 32]);
        assert_eq!(pick(&f[..f.len() - 3], 16), Some(&[0u8; 4][..]));
        assert_eq!(
            pick(&f[..f.len() - 3], 32),
            Some(&[0u8; 4][..]),
            "the cut entry is skipped"
        );
        assert_eq!(pick(&f[..10], 16), None);
        assert_eq!(pick(&[0, 0, 1, 0, 0, 0], 16), None, "no entries");
    }

    #[test]
    fn every_state_has_the_expected_sizes() {
        for state in [IconState::Normal, IconState::Update, IconState::Live, IconState::Error] {
            for size in [16, 20, 24, 32, 40, 48, 64] {
                let image = pick(ico(state), size).expect("entry");
                assert_eq!(image[0], 40, "a DIB header");
                assert_eq!(u32::from_le_bytes(image[4..8].try_into().unwrap()), size);
            }
        }
        let big = pick(ico(IconState::Normal), 256).expect("png");
        assert_eq!(&big[1..4], b"PNG");
    }
}
