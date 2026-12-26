//! Taking files out of a downloaded archive. Never unpacks a whole archive and never builds a path
//! from an entry name: the caller says where each file goes.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::catalog::{ArchiveKind, Keep};

/// A file to take out of an archive.
#[derive(Debug, Clone)]
pub struct Take<'a> {
    /// The path in the archive.
    pub entry: &'a str,
    /// Where the file goes. Its folder is there.
    pub out: PathBuf,
    /// How much of it is kept.
    pub keep: Keep,
}

/// Why a file could not be taken out of an archive.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// The archive has no regular file of that name.
    #[error("`{0}` is not in the archive")]
    Missing(String),
    /// The archive cannot be read.
    #[error("archive: {0}")]
    Corrupt(String),
    /// Reading or writing failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Copies regular files of the archive at `archive`, reading it once.
pub fn extract(kind: ArchiveKind, archive: &Path, takes: &[Take<'_>]) -> Result<(), ArchiveError> {
    let file = File::open(archive)?;
    match kind {
        ArchiveKind::Zip => extract_zip(file, takes),
        ArchiveKind::TarGz => extract_tar(flate2::read::GzDecoder::new(file), takes),
        ArchiveKind::TarBz2 => extract_tar(bzip2::read::BzDecoder::new(BufReader::new(file)), takes),
        ArchiveKind::TarXz => extract_tar(lzma_rust2::XzReader::new(BufReader::new(file), true), takes),
    }
}

fn extract_zip(archive: File, takes: &[Take<'_>]) -> Result<(), ArchiveError> {
    let mut zip = zip::ZipArchive::new(archive).map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
    for take in takes {
        let mut file = match zip.by_name(take.entry) {
            Ok(file) => file,
            Err(zip::result::ZipError::FileNotFound) => return Err(ArchiveError::Missing(take.entry.to_owned())),
            Err(e) => return Err(ArchiveError::Corrupt(e.to_string())),
        };
        if !file.is_file() {
            return Err(ArchiveError::Missing(take.entry.to_owned()));
        }
        write(&mut file, take)?;
    }
    Ok(())
}

fn extract_tar(archive: impl Read, takes: &[Take<'_>]) -> Result<(), ArchiveError> {
    let mut left: Vec<&Take<'_>> = takes.iter().collect();
    let mut tar = tar::Archive::new(archive);
    let entries = tar.entries().map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
    for item in entries {
        if left.is_empty() {
            break;
        }
        let mut item = item.map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
        let at = {
            let path = item.path().map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
            left.iter().position(|take| path.as_ref() == Path::new(take.entry))
        };
        let Some(at) = at else {
            continue;
        };
        let take = left.swap_remove(at);
        if !item.header().entry_type().is_file() {
            return Err(ArchiveError::Missing(take.entry.to_owned()));
        }
        write(&mut item, take)?;
    }
    match left.first() {
        Some(take) => Err(ArchiveError::Missing(take.entry.to_owned())),
        None => Ok(()),
    }
}

fn write(from: &mut impl Read, take: &Take<'_>) -> Result<(), ArchiveError> {
    let mut out = File::create(&take.out)?;
    match take.keep {
        Keep::Whole => {
            io::copy(from, &mut out)?;
        }
        Keep::Loaded => {
            // The headers of the segments follow the header of the file.
            let mut head = Vec::new();
            from.take(64 * 1024).read_to_end(&mut head)?;
            let end = loaded_end(&head)
                .filter(|end| *end >= head.len() as u64)
                .ok_or_else(|| ArchiveError::Corrupt(format!("`{}` is not a library of 64 bits", take.entry)))?;
            out.write_all(&head)?;
            io::copy(&mut from.take(end - head.len() as u64), &mut out)?;
            // The table of sections stood behind that part: a library without one says so.
            out.seek(SeekFrom::Start(ELF_SECTIONS_AT))?;
            out.write_all(&[0; 8])?;
            out.seek(SeekFrom::Start(ELF_SECTION_COUNT_AT))?;
            out.write_all(&[0; 4])?;
        }
    }
    Ok(())
}

/// Where the header of an ELF file of 64 bits holds the place of the sections, and their count with
/// the number of the section of names.
const ELF_SECTIONS_AT: u64 = 0x28;
const ELF_SECTION_COUNT_AT: u64 = 0x3c;

/// Where the last loaded segment of a little-endian ELF file of 64 bits ends, from its beginning.
fn loaded_end(head: &[u8]) -> Option<u64> {
    const LOAD: u32 = 1;
    if head.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let short = |at: usize| Some(u16::from_le_bytes(head.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u64::from_le_bytes(head.get(at..at + 8)?.try_into().ok()?));
    let table = usize::try_from(long(0x20)?).ok()?;
    let (size, count) = (usize::from(short(0x36)?), usize::from(short(0x38)?));
    let mut end = None;
    for index in 0..count {
        let at = table.checked_add(index * size)?;
        let kind = u32::from_le_bytes(head.get(at..at.checked_add(4)?)?.try_into().ok()?);
        if kind == LOAD {
            end = end.max(Some(long(at + 0x08)?.checked_add(long(at + 0x20)?)?));
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One whole file, as most tests need it. Returns its size.
    fn one(kind: ArchiveKind, archive: &Path, entry: &str, out: &Path) -> Result<u64, ArchiveError> {
        let take = Take {
            entry,
            out: out.to_owned(),
            keep: Keep::Whole,
        };
        extract(kind, archive, &[take])?;
        Ok(std::fs::metadata(out)?.len())
    }

    fn tgz(path: &Path, build: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<File>>)) {
        let encoder = flate2::write::GzEncoder::new(File::create(path).expect("create"), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        build(&mut builder);
        builder.into_inner().expect("finish tar").finish().expect("finish gz");
    }

    fn add_file(builder: &mut tar::Builder<flate2::write::GzEncoder<File>>, name: &str, data: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, data).expect("append");
    }

    #[test]
    fn takes_one_file_out_of_a_stored_zip() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).expect("create"));
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.start_file("top/lib/a.dll", options).expect("start");
        writer.write_all(b"library").expect("write");
        writer.start_file("top/LICENSE", options).expect("start");
        writer.write_all(b"licence").expect("write");
        writer.finish().expect("finish");

        let out = dir.path().join("out.bin");
        let size = one(ArchiveKind::Zip, &path, "top/lib/a.dll", &out).expect("extract");
        assert_eq!(size, 7);
        assert_eq!(std::fs::read(&out).expect("read"), b"library");
    }

    #[test]
    fn takes_one_file_out_of_a_tgz() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.tgz");
        tgz(&path, |b| {
            add_file(b, "top/lib/a.so.1", b"library");
            add_file(b, "top/LICENSE", b"licence");
        });
        let out = dir.path().join("out.bin");
        assert_eq!(one(ArchiveKind::TarGz, &path, "top/LICENSE", &out).expect("extract"), 7);
        assert_eq!(std::fs::read(&out).expect("read"), b"licence");
    }

    #[test]
    fn a_symlink_in_a_tgz_is_not_the_file() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.tgz");
        tgz(&path, |b| {
            add_file(b, "top/lib/a.so.1.2", b"library");
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_cksum();
            b.append_link(&mut header, "top/lib/a.so", "a.so.1.2").expect("link");
        });
        let out = dir.path().join("out.bin");
        let error = one(ArchiveKind::TarGz, &path, "top/lib/a.so", &out).expect_err("a link");
        assert!(matches!(error, ArchiveError::Missing(_)));
        assert!(!out.exists());
    }

    #[test]
    fn a_missing_entry_is_missing() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.tgz");
        tgz(&path, |b| add_file(b, "top/x", b"x"));
        let out = dir.path().join("out.bin");
        assert!(matches!(
            one(ArchiveKind::TarGz, &path, "top/y", &out),
            Err(ArchiveError::Missing(_))
        ));

        let zip_path = dir.path().join("a.zip");
        let mut writer = zip::ZipWriter::new(File::create(&zip_path).expect("create"));
        writer
            .start_file("top/x", zip::write::SimpleFileOptions::default())
            .expect("start");
        writer.finish().expect("finish");
        assert!(matches!(
            one(ArchiveKind::Zip, &zip_path, "top/y", &out),
            Err(ArchiveError::Missing(_))
        ));
    }

    #[test]
    fn garbage_is_corrupt() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.bin");
        std::fs::write(&path, b"this is not an archive at all").expect("write");
        let out = dir.path().join("out.bin");
        assert!(matches!(
            one(ArchiveKind::Zip, &path, "x", &out),
            Err(ArchiveError::Corrupt(_))
        ));
        assert!(matches!(
            one(ArchiveKind::TarGz, &path, "x", &out),
            Err(ArchiveError::Corrupt(_))
        ));
    }

    /// A library of 64 bits: two loaded segments that end at `end`, then what a debugger reads.
    #[allow(clippy::cast_possible_truncation)]
    fn library(end: usize, behind: usize) -> Vec<u8> {
        let mut file: Vec<u8> = (0..end + behind).map(|at| (at % 251) as u8).collect();
        file[..64].fill(0);
        file[..6].copy_from_slice(b"\x7fELF\x02\x01");
        file[0x20..0x28].copy_from_slice(&64_u64.to_le_bytes());
        file[0x28..0x30].copy_from_slice(&(end as u64 + 8).to_le_bytes());
        file[0x36..0x38].copy_from_slice(&56_u16.to_le_bytes());
        file[0x38..0x3a].copy_from_slice(&3_u16.to_le_bytes());
        file[0x3c..0x40].copy_from_slice(&[9, 0, 8, 0]);
        let segments = [(1_u32, 0, 1000), (1, 1000, end - 1000), (6, end + 1, behind)];
        for (index, (kind, offset, size)) in segments.into_iter().enumerate() {
            let at = 64 + index * 56;
            file[at..at + 56].fill(0);
            file[at..at + 4].copy_from_slice(&kind.to_le_bytes());
            file[at + 0x08..at + 0x10].copy_from_slice(&(offset as u64).to_le_bytes());
            file[at + 0x20..at + 0x28].copy_from_slice(&(size as u64).to_le_bytes());
        }
        file
    }

    #[test]
    fn a_library_keeps_what_a_program_loads() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.tar.bz2");
        let whole = library(200_000, 300_000);
        let encoder = bzip2::write::BzEncoder::new(File::create(&path).expect("create"), bzip2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (name, data) in [
            ("top/other", &b"x"[..]),
            ("top/lib.so", &whole),
            ("top/LICENSE", b"licence"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, data).expect("append");
        }
        builder.into_inner().expect("tar").finish().expect("bz2");

        // In another order than the archive has, in one pass.
        let (license, kept) = (dir.path().join("license"), dir.path().join("lib"));
        let takes = [
            Take {
                entry: "top/LICENSE",
                out: license.clone(),
                keep: Keep::Whole,
            },
            Take {
                entry: "top/lib.so",
                out: kept.clone(),
                keep: Keep::Loaded,
            },
        ];
        extract(ArchiveKind::TarBz2, &path, &takes).expect("extract");
        assert_eq!(std::fs::read(&license).expect("read"), b"licence");
        let mut expected = whole[..200_000].to_vec();
        expected[0x28..0x30].fill(0);
        expected[0x3c..0x40].fill(0);
        assert!(std::fs::read(&kept).expect("read") == expected, "another file");

        // What is no library is refused, and so is a missing file.
        let refused = |entry| {
            let take = Take {
                entry,
                out: dir.path().join("out"),
                keep: Keep::Loaded,
            };
            extract(ArchiveKind::TarBz2, &path, &[take]).expect_err("refused")
        };
        assert!(matches!(refused("top/LICENSE"), ArchiveError::Corrupt(_)));
        assert!(matches!(refused("top/none"), ArchiveError::Missing(_)));
    }

    #[test]
    fn takes_one_file_out_of_a_tar_xz() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.tar.xz");
        let options = lzma_rust2::XzOptions::with_preset(1);
        let encoder = lzma_rust2::XzWriter::new(File::create(&path).expect("create"), options).expect("xz");
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(7);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "top/LICENSE", &b"licence"[..])
            .expect("append");
        builder.into_inner().expect("tar").finish().expect("xz");
        let out = dir.path().join("out.bin");
        assert_eq!(one(ArchiveKind::TarXz, &path, "top/LICENSE", &out).expect("extract"), 7);
        assert_eq!(std::fs::read(&out).expect("read"), b"licence");

        let whole = std::fs::read(&path).expect("read");
        std::fs::write(&path, &whole[..whole.len() / 2]).expect("write");
        one(ArchiveKind::TarXz, &path, "top/LICENSE", &out).expect_err("cut off");
    }

    #[test]
    fn a_broken_library_header_is_refused() {
        let good = library(200_000, 10);
        assert_eq!(loaded_end(&good), Some(200_000));
        assert_eq!(loaded_end(&good[..100]), None, "the table is cut off");
        let mut far = good.clone();
        far[0x20..0x28].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(loaded_end(&far), None, "the table is nowhere");
        let mut long = good;
        long[64 + 0x20..64 + 0x28].copy_from_slice(&u64::MAX.to_le_bytes());
        long[64 + 0x08..64 + 0x10].copy_from_slice(&1_u64.to_le_bytes());
        assert_eq!(loaded_end(&long), None, "a segment without an end");
    }
}
