//! `.cube` 3D lookup tables of the `lut` effect (`docs/element-effects.md`).
//!
//! The parser is strict: a file is either a 3D LUT exactly as described there, or nothing.

/// The smallest and largest `LUT_3D_SIZE`.
const SIZES: std::ops::RangeInclusive<u32> = 2..=65;

/// A file larger than this is not read. A table of 65³ rows is about 8 MB of text.
pub(crate) const MAX_CUBE_BYTES: u64 = 64 << 20;

/// A parsed 3D LUT.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Cube {
    /// Lattice points per axis.
    pub(crate) size: u32,
    pub(crate) domain_min: [f32; 3],
    pub(crate) domain_max: [f32; 3],
    /// `size³` rows of RGBA, alpha 1, red changing fastest. Values are as in the file.
    pub(crate) table: Vec<f32>,
}

/// Parses the text of a `.cube` file. The error says why it is not a 3D LUT.
pub(crate) fn parse_cube(text: &str) -> Result<Cube, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut size = None;
    let mut title = false;
    let mut domain_min = None;
    let mut domain_max = None;
    let mut input_range = None;
    let mut table = Vec::new();
    for (number, line) in (1..).zip(text.lines()) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |what: &str| format!("line {number}: {what}");
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else {
            continue;
        };
        if first.parse::<f64>().is_ok() {
            let Some(size) = size else {
                return Err(at("a data row before LUT_3D_SIZE"));
            };
            if table.len() >= 4 * rows(size) {
                return Err(at("more rows than LUT_3D_SIZE asks for"));
            }
            let row = numbers::<3>(std::iter::once(first).chain(words))
                .ok_or_else(|| at("a data row is three finite numbers"))?;
            table.extend_from_slice(&[row[0], row[1], row[2], 1.0]);
            continue;
        }
        if !table.is_empty() {
            return Err(at("a keyword after the first data row"));
        }
        let repeated = match first {
            "TITLE" => std::mem::replace(&mut title, true),
            "LUT_3D_SIZE" => {
                let value = words
                    .next()
                    .and_then(|word| word.parse::<u32>().ok())
                    .filter(|value| SIZES.contains(value) && words.next().is_none())
                    .ok_or_else(|| at("LUT_3D_SIZE is a whole number from 2 to 65"))?;
                size.replace(value).is_some()
            }
            "DOMAIN_MIN" => {
                let value = numbers::<3>(words).ok_or_else(|| at("DOMAIN_MIN is three finite numbers"))?;
                domain_min.replace(value).is_some()
            }
            "DOMAIN_MAX" => {
                let value = numbers::<3>(words).ok_or_else(|| at("DOMAIN_MAX is three finite numbers"))?;
                domain_max.replace(value).is_some()
            }
            "LUT_3D_INPUT_RANGE" => {
                let value = numbers::<2>(words).ok_or_else(|| at("LUT_3D_INPUT_RANGE is two finite numbers"))?;
                input_range.replace(value).is_some()
            }
            _ => return Err(at("a keyword that is not of a 3D LUT")),
        };
        if repeated {
            return Err(at("a keyword given twice"));
        }
    }
    let size = size.ok_or("no LUT_3D_SIZE")?;
    if table.len() != 4 * rows(size) {
        return Err(format!("{} rows, want {}", table.len() / 4, rows(size)));
    }
    let (domain_min, domain_max) = match input_range {
        Some(_) if domain_min.is_some() || domain_max.is_some() => {
            return Err("both DOMAIN_MIN or DOMAIN_MAX and LUT_3D_INPUT_RANGE".to_owned());
        }
        Some([min, max]) => ([min; 3], [max; 3]),
        None => (domain_min.unwrap_or([0.0; 3]), domain_max.unwrap_or([1.0; 3])),
    };
    if domain_min.iter().zip(domain_max).any(|(&min, max)| max <= min) {
        return Err("DOMAIN_MAX is not above DOMAIN_MIN".to_owned());
    }
    Ok(Cube {
        size,
        domain_min,
        domain_max,
        table,
    })
}

fn rows(size: u32) -> usize {
    (size as usize).pow(3)
}

/// Exactly `N` finite numbers.
fn numbers<'a, const N: usize>(mut words: impl Iterator<Item = &'a str>) -> Option<[f32; N]> {
    let mut values = [0.0; N];
    for value in &mut values {
        *value = words.next()?.parse::<f32>().ok().filter(|value| value.is_finite())?;
    }
    words.next().is_none().then_some(values)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::float_cmp, reason = "the parsed values are exact")]

    use std::fmt::Write as _;

    use super::*;

    /// The table that changes nothing, `size` points per axis.
    fn identity(size: u32) -> String {
        let step = |i: u32| f64::from(i) / f64::from(size - 1);
        let mut text = format!("LUT_3D_SIZE {size}\n");
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let _ = writeln!(text, "{} {} {}", step(r), step(g), step(b));
                }
            }
        }
        text
    }

    fn rejected(text: &str, why: &str) {
        let error = parse_cube(text).expect_err("not a LUT");
        assert!(error.contains(why), "{error:?} does not say {why:?}");
    }

    /// Eight rows, for a table of two points per axis.
    const ROWS: &str = "0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";

    #[test]
    fn reads_a_table_with_red_changing_fastest() {
        let cube = parse_cube(&identity(3)).expect("cube");
        assert_eq!(cube.size, 3);
        assert_eq!((cube.domain_min, cube.domain_max), ([0.0; 3], [1.0; 3]));
        assert_eq!(cube.table.len(), 27 * 4);
        assert_eq!(cube.table[4..8], [0.5, 0.0, 0.0, 1.0]);
        assert_eq!(cube.table[9 * 4..10 * 4], [0.0, 0.0, 0.5, 1.0]);
    }

    #[test]
    fn reads_the_header_comments_and_any_line_ends() {
        let text = format!(
            "\u{feff}# made by hand\r\n  TITLE \"A look\"  \r\n\r\nLUT_3D_SIZE\t2\r\nDOMAIN_MIN -0.5 0 0\r\n\
             DOMAIN_MAX 1.5 1 2e0\r\n  # the rows\r\n\t{}",
            ROWS.replace('\n', "  \r\n ").replace(' ', "  ")
        );
        let cube = parse_cube(&text).expect("cube");
        assert_eq!(cube.size, 2);
        assert_eq!(cube.domain_min, [-0.5, 0.0, 0.0]);
        assert_eq!(cube.domain_max, [1.5, 1.0, 2.0]);
        assert_eq!(cube.table.len(), 32);
    }

    #[test]
    fn an_input_range_is_the_domain_of_all_channels() {
        let cube = parse_cube(&format!("LUT_3D_INPUT_RANGE -1 2\nLUT_3D_SIZE 2\n{ROWS}")).expect("cube");
        assert_eq!((cube.domain_min, cube.domain_max), ([-1.0; 3], [2.0; 3]));
        rejected(
            &format!("LUT_3D_INPUT_RANGE 0 1\nDOMAIN_MAX 1 1 1\nLUT_3D_SIZE 2\n{ROWS}"),
            "both",
        );
    }

    #[test]
    fn values_outside_zero_to_one_are_kept() {
        let text = format!("LUT_3D_SIZE 2\n{}", ROWS.replacen("0 0 0", "-0.25 1.5 1e-3", 1));
        assert_eq!(parse_cube(&text).expect("cube").table[..3], [-0.25, 1.5, 0.001]);
    }

    #[test]
    fn refuses_what_is_not_a_3d_lut() {
        rejected("", "no LUT_3D_SIZE");
        rejected("LUT_1D_SIZE 2\n0 0 0\n1 1 1\n", "keyword");
        rejected(&format!("LUT_3D_SIZE 2\nLUT_1D_INPUT_RANGE 0 1\n{ROWS}"), "keyword");
        rejected(&format!("LUT_3D_SIZE 2\nGAMMA 2.2\n{ROWS}"), "keyword");
        rejected(&format!("lut_3d_size 2\n{ROWS}"), "keyword");
        rejected(ROWS, "before LUT_3D_SIZE");
        rejected(&format!("LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n{ROWS}"), "twice");
        rejected(&format!("TITLE a\nTITLE b\nLUT_3D_SIZE 2\n{ROWS}"), "twice");
        rejected(
            &format!("LUT_3D_SIZE 2\n{ROWS}TITLE late\n"),
            "after the first data row",
        );
    }

    #[test]
    fn refuses_a_wrong_number_of_rows() {
        rejected(&format!("LUT_3D_SIZE 3\n{ROWS}"), "8 rows, want 27");
        rejected(&format!("LUT_3D_SIZE 2\n{ROWS}0 0 0\n"), "more rows");
        rejected("LUT_3D_SIZE 2\n", "0 rows");
    }

    #[test]
    fn refuses_a_size_out_of_range() {
        for size in ["0", "1", "66", "-2", "2.0", "2 2", ""] {
            rejected(&format!("LUT_3D_SIZE {size}\n{ROWS}"), "from 2 to 65");
        }
        assert_eq!(parse_cube(&identity(65)).expect("cube").size, 65);
    }

    #[test]
    fn refuses_rows_and_domains_that_are_not_finite_numbers() {
        for row in ["nan 0 0", "0 inf 0", "0 0 1e39", "0 0", "0 0 0 0", "0 0 x", "0,0,0"] {
            let text = format!("LUT_3D_SIZE 2\n{}", ROWS.replacen("0 0 0", row, 1));
            assert!(parse_cube(&text).is_err(), "{row}");
        }
        rejected(&format!("LUT_3D_SIZE 2\nDOMAIN_MIN 0 nan 0\n{ROWS}"), "three finite");
        rejected(&format!("LUT_3D_SIZE 2\nDOMAIN_MAX 1 1\n{ROWS}"), "three finite");
        rejected(&format!("LUT_3D_SIZE 2\nDOMAIN_MAX 1 0 1\n{ROWS}"), "not above");
        rejected(&format!("LUT_3D_SIZE 2\nDOMAIN_MIN 0 0 2\n{ROWS}"), "not above");
        rejected(&format!("LUT_3D_SIZE 2\nLUT_3D_INPUT_RANGE 1 1\n{ROWS}"), "not above");
    }
}
