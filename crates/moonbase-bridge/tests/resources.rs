//! Parses the generated `.res` back: headers, alignment, icon ids and VERSIONINFO.

#[path = "../build/resources.rs"]
mod resources;

use resources::{RT_GROUP_ICON, RT_ICON, RT_VERSION, VersionInfo, build_res, ico_entries};

const ICO: &[u8] = include_bytes!("../../../packaging/icons/moonbase-bridge.ico");

fn info() -> VersionInfo<'static> {
    VersionInfo {
        version: [1, 2, 3, 0],
        description: "MoonBase Bridge",
        company: "Moonbase Systems",
        original_filename: "moonbase-bridge.exe",
        copyright: "MIT OR Apache-2.0",
    }
}

fn u16_at(b: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([b[at], b[at + 1]]))
}

fn u32_at(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
}

/// `(type, id, data)` of every record after the empty one; checks headers and alignment.
fn records(res: &[u8]) -> Vec<(usize, usize, &[u8])> {
    let empty = [
        0, 0, 0, 0, 32, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    assert_eq!(&res[..32], &empty);
    let mut at = 32;
    let mut out = Vec::new();
    while at < res.len() {
        assert_eq!(at % 4, 0);
        let (size, header) = (u32_at(res, at), u32_at(res, at + 4));
        assert_eq!(header, 32);
        assert_eq!(u16_at(res, at + 8), 0xFFFF);
        assert_eq!(u16_at(res, at + 12), 0xFFFF);
        let (kind, id) = (u16_at(res, at + 10), u16_at(res, at + 14));
        assert_eq!(u32_at(res, at + 16), 0, "data version");
        assert_eq!(u16_at(res, at + 22), 0x0409, "language");
        out.push((kind, id, &res[at + 32..at + 32 + size]));
        at += 32 + size.next_multiple_of(4);
    }
    assert_eq!(at, res.len());
    out
}

#[test]
fn icons_and_group_match_the_ico_file() {
    let res = build_res(ICO, &info()).expect("res");
    let found = records(&res);
    let entries = ico_entries(ICO).expect("ico");
    assert!(entries.len() >= 8);
    let icons: Vec<_> = found.iter().filter(|r| r.0 == usize::from(RT_ICON)).collect();
    assert_eq!(icons.len(), entries.len());
    for (i, (icon, (_, image))) in icons.iter().zip(&entries).enumerate() {
        assert_eq!(icon.1, i + 1);
        assert_eq!(icon.2, *image);
    }
    let groups: Vec<_> = found.iter().filter(|r| r.0 == usize::from(RT_GROUP_ICON)).collect();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].1, 1);
    let g = groups[0].2;
    assert_eq!((u16_at(g, 0), u16_at(g, 2), u16_at(g, 4)), (0, 1, entries.len()));
    assert_eq!(g.len(), 6 + 14 * entries.len());
    for (i, (entry, image)) in entries.iter().enumerate() {
        let e = &g[6 + 14 * i..6 + 14 * (i + 1)];
        assert_eq!(&e[..12 - 4], &entry[..8], "width, height, colours, planes, bit count");
        assert_eq!(u32_at(e, 8), image.len());
        assert_eq!(u16_at(e, 12), i + 1, "id of the RT_ICON");
    }
}

/// A parsed VERSIONINFO node.
struct Node<'a> {
    key: String,
    value_len: usize,
    value: &'a [u8],
    children: Vec<Node<'a>>,
    end: usize,
}

/// Type 1 nodes count the value in UTF-16 words, type 0 nodes in bytes.
fn parse_node(b: &[u8], at: usize) -> Node<'_> {
    let len = u16_at(b, at);
    let (value_len, kind) = (u16_at(b, at + 2), u16_at(b, at + 4));
    let mut p = at + 6;
    let mut key = Vec::new();
    while u16_at(b, p) != 0 {
        key.push(u16::from_le_bytes([b[p], b[p + 1]]));
        p += 2;
    }
    p = (p + 2).next_multiple_of(4);
    let bytes = if kind == 1 { value_len * 2 } else { value_len };
    let value = &b[p..p + bytes];
    p = (p + bytes).next_multiple_of(4);
    let mut children = Vec::new();
    while p < at + len {
        let child = parse_node(b, p);
        p = child.end.next_multiple_of(4);
        children.push(child);
    }
    Node {
        key: String::from_utf16(&key).expect("utf16"),
        value_len,
        value,
        children,
        end: at + len,
    }
}

#[test]
fn version_info_lengths_and_keys() {
    let res = build_res(ICO, &info()).expect("res");
    let found = records(&res);
    let v = found.iter().find(|r| r.0 == usize::from(RT_VERSION)).expect("version");
    assert_eq!(v.1, 1);
    let data = v.2;
    let root = parse_node(data, 0);
    assert_eq!(root.key, "VS_VERSION_INFO");
    assert_eq!(root.end, data.len(), "root wLength covers the data");
    assert_eq!(root.value_len, 52);
    let fixed = root.value;
    assert_eq!(u32_at(fixed, 0), 0xFEEF_04BD);
    assert_eq!(u32_at(fixed, 8), (1 << 16) | 2);
    assert_eq!(u32_at(fixed, 12), 3 << 16);
    let names: Vec<_> = root.children.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(names, ["StringFileInfo", "VarFileInfo"]);
    let table = &root.children[0].children[0];
    assert_eq!(table.key, "040904B0");
    let text = |key: &str| {
        let s = table
            .children
            .iter()
            .find(|s| s.key == key)
            .unwrap_or_else(|| panic!("{key}"));
        let words: Vec<u16> = s.value.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(words.last(), Some(&0));
        assert_eq!(s.value_len, words.len(), "value length in words with the terminator");
        String::from_utf16(&words[..words.len() - 1]).expect("utf16")
    };
    assert_eq!(text("FileDescription"), "MoonBase Bridge");
    assert_eq!(text("ProductName"), "MoonBase Bridge");
    assert_eq!(text("CompanyName"), "Moonbase Systems");
    assert_eq!(text("FileVersion"), "1.2.3.0");
    assert_eq!(text("OriginalFilename"), "moonbase-bridge.exe");
    assert_eq!(text("LegalCopyright"), "MIT OR Apache-2.0");
    let var = &root.children[1].children[0];
    assert_eq!(var.key, "Translation");
    assert_eq!(var.value, [0x09, 0x04, 0xB0, 0x04]);
}

#[test]
fn bad_ico_is_rejected() {
    assert!(build_res(&[0, 0, 1, 0, 1, 0], &info()).is_err());
    assert!(build_res(b"nope", &info()).is_err());
}
