//! Writes a Windows `.res` file by hand: the exe icon (`RT_ICON` + `RT_GROUP_ICON`) and
//! `VERSIONINFO`. Included into `build.rs` and into `tests/resources.rs` with `#[path]`.

pub(crate) const RT_ICON: u16 = 3;
pub(crate) const RT_GROUP_ICON: u16 = 14;
pub(crate) const RT_VERSION: u16 = 16;
const LANG_EN_US: u16 = 0x0409;
const MOVEABLE_DISCARDABLE: u16 = 0x1030;
/// What `rc.exe` writes first: no data, ordinal 0 type and name, no flags, no language.
const EMPTY_RECORD: [u8; 32] = [
    0, 0, 0, 0, 32, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];
const FIXED_FILE_INFO_LEN: u16 = 52;

/// What goes into `VERSIONINFO`.
pub(crate) struct VersionInfo<'a> {
    pub(crate) version: [u16; 4],
    pub(crate) description: &'a str,
    pub(crate) company: &'a str,
    pub(crate) original_filename: &'a str,
    pub(crate) copyright: &'a str,
}

fn pad4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn u16_le(v: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(v.get(at..at + 2)?.try_into().ok()?))
}

fn u32_le(v: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(v.get(at..at + 4)?.try_into().ok()?))
}

/// One resource record: the 32-byte header (ordinal type and name) and the DWORD-padded data.
fn record(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    for ordinal in [kind, id] {
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
        out.extend_from_slice(&ordinal.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes()); // data version
    out.extend_from_slice(&MOVEABLE_DISCARDABLE.to_le_bytes());
    out.extend_from_slice(&LANG_EN_US.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // version
    out.extend_from_slice(&0u32.to_le_bytes()); // characteristics
    out.extend_from_slice(data);
    pad4(out);
}

/// An entry of an `.ico` file: its 16-byte directory entry and its image bytes.
pub(crate) type IcoEntry<'a> = (&'a [u8], &'a [u8]);

/// The entries of an `.ico` file.
pub(crate) fn ico_entries(ico: &[u8]) -> Result<Vec<IcoEntry<'_>>, String> {
    let bad = || "the .ico file is truncated".to_string();
    if u16_le(ico, 0) != Some(0) || u16_le(ico, 2) != Some(1) {
        return Err("not an .ico file".into());
    }
    let count = usize::from(u16_le(ico, 4).ok_or_else(bad)?);
    (0..count)
        .map(|i| {
            let entry = ico.get(6 + 16 * i..6 + 16 * (i + 1)).ok_or_else(bad)?;
            let size = u32_le(entry, 8).ok_or_else(bad)? as usize;
            let offset = u32_le(entry, 12).ok_or_else(bad)? as usize;
            let image = ico.get(offset..offset.checked_add(size).ok_or_else(bad)?);
            Ok((entry, image.ok_or_else(bad)?))
        })
        .collect()
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect()
}

/// A `VERSIONINFO` node: `wLength`, `wValueLength`, `wType`, key, padding, value, children.
fn node(key: &str, value_len: u16, kind: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0, 0];
    out.extend_from_slice(&value_len.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&utf16z(key));
    pad4(&mut out);
    out.extend_from_slice(value);
    for child in children {
        pad4(&mut out);
        out.extend_from_slice(child);
    }
    let len = u16::try_from(out.len()).unwrap_or(u16::MAX);
    out[..2].copy_from_slice(&len.to_le_bytes());
    out
}

fn string(key: &str, value: &str) -> Vec<u8> {
    let words = u16::try_from(value.encode_utf16().count() + 1).unwrap_or(u16::MAX);
    node(key, words, 1, &utf16z(value), &[])
}

fn version_info(info: &VersionInfo) -> Vec<u8> {
    let [a, b, c, d] = info.version;
    let dotted = format!("{a}.{b}.{c}.{d}");
    let mut fixed = Vec::with_capacity(usize::from(FIXED_FILE_INFO_LEN));
    let ms = (u32::from(a) << 16) | u32::from(b);
    let ls = (u32::from(c) << 16) | u32::from(d);
    for word in [
        0xFEEF_04BD,
        0x0001_0000,
        ms,
        ls,
        ms,
        ls,
        0x3F,
        0,
        0x0004_0004,
        1,
        0,
        0,
        0,
    ] {
        fixed.extend_from_slice(&u32::to_le_bytes(word));
    }
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", info.company),
        ("FileDescription", info.description),
        ("FileVersion", dotted.as_str()),
        ("InternalName", info.description),
        ("LegalCopyright", info.copyright),
        ("OriginalFilename", info.original_filename),
        ("ProductName", info.description),
        ("ProductVersion", dotted.as_str()),
    ]
    .iter()
    .map(|(k, v)| string(k, v))
    .collect();
    let table = node("040904B0", 0, 1, &[], &strings);
    let string_info = node("StringFileInfo", 0, 1, &[], &[table]);
    let translation: Vec<u8> = [LANG_EN_US, 1200].into_iter().flat_map(u16::to_le_bytes).collect();
    let var = node("Translation", 4, 0, &translation, &[]);
    let var_info = node("VarFileInfo", 0, 1, &[], &[var]);
    node(
        "VS_VERSION_INFO",
        FIXED_FILE_INFO_LEN,
        0,
        &fixed,
        &[string_info, var_info],
    )
}

/// The whole `.res` file: empty first record, icons 1..n, group icon 1, version 1.
pub(crate) fn build_res(ico: &[u8], info: &VersionInfo) -> Result<Vec<u8>, String> {
    let entries = ico_entries(ico)?;
    let mut out = Vec::new();
    out.extend_from_slice(&EMPTY_RECORD);
    let mut group = vec![0, 0, 1, 0];
    group.extend_from_slice(&u16::try_from(entries.len()).map_err(|e| e.to_string())?.to_le_bytes());
    for (i, (entry, image)) in entries.iter().enumerate() {
        let id = u16::try_from(i + 1).map_err(|e| e.to_string())?;
        record(&mut out, RT_ICON, id, image);
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    record(&mut out, RT_GROUP_ICON, 1, &group);
    record(&mut out, RT_VERSION, 1, &version_info(info));
    Ok(out)
}
