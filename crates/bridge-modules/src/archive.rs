//! Taking one file out of a downloaded archive. Never unpacks a whole archive and never builds a
//! path from an entry name: the caller says where the file goes.

use std::fs::File;
use std::io;
use std::path::Path;

use crate::catalog::ArchiveKind;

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

/// Copies the regular file `entry` of the archive at `archive` to `out`. Returns its size.
pub fn extract(kind: ArchiveKind, archive: &Path, entry: &str, out: &Path) -> Result<u64, ArchiveError> {
    match kind {
        ArchiveKind::Zip => extract_zip(archive, entry, out),
        ArchiveKind::TarGz => extract_tgz(archive, entry, out),
    }
}

fn extract_zip(archive: &Path, entry: &str, out: &Path) -> Result<u64, ArchiveError> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?).map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
    let mut file = match zip.by_name(entry) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Err(ArchiveError::Missing(entry.to_owned())),
        Err(e) => return Err(ArchiveError::Corrupt(e.to_string())),
    };
    if !file.is_file() {
        return Err(ArchiveError::Missing(entry.to_owned()));
    }
    let mut target = File::create(out)?;
    Ok(io::copy(&mut file, &mut target)?)
}

fn extract_tgz(archive: &Path, entry: &str, out: &Path) -> Result<u64, ArchiveError> {
    let decoder = flate2::read::GzDecoder::new(File::open(archive)?);
    let mut tar = tar::Archive::new(decoder);
    let entries = tar.entries().map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
    for item in entries {
        let mut item = item.map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
        let path = item.path().map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
        if path.as_ref() != Path::new(entry) {
            continue;
        }
        if !item.header().entry_type().is_file() {
            return Err(ArchiveError::Missing(entry.to_owned()));
        }
        let mut target = File::create(out)?;
        return Ok(io::copy(&mut item, &mut target)?);
    }
    Err(ArchiveError::Missing(entry.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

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
        let size = extract(ArchiveKind::Zip, &path, "top/lib/a.dll", &out).expect("extract");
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
        assert_eq!(
            extract(ArchiveKind::TarGz, &path, "top/LICENSE", &out).expect("extract"),
            7
        );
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
        let error = extract(ArchiveKind::TarGz, &path, "top/lib/a.so", &out).expect_err("a link");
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
            extract(ArchiveKind::TarGz, &path, "top/y", &out),
            Err(ArchiveError::Missing(_))
        ));

        let zip_path = dir.path().join("a.zip");
        let mut writer = zip::ZipWriter::new(File::create(&zip_path).expect("create"));
        writer
            .start_file("top/x", zip::write::SimpleFileOptions::default())
            .expect("start");
        writer.finish().expect("finish");
        assert!(matches!(
            extract(ArchiveKind::Zip, &zip_path, "top/y", &out),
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
            extract(ArchiveKind::Zip, &path, "x", &out),
            Err(ArchiveError::Corrupt(_))
        ));
        assert!(matches!(
            extract(ArchiveKind::TarGz, &path, "x", &out),
            Err(ArchiveError::Corrupt(_))
        ));
    }
}
