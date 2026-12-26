//! For `tools/browser-engine.mjs`: takes the files of the browser engine out of a downloaded archive the
//! way an install does, and prints their sizes and SHA-256 sums as the `files` of a list entry.
//!
//! `measure_engine <archive> <folder in the archive>`. The names of the files come from the newest entry
//! of the built-in list.

use std::io::Write;
use std::path::{Path, PathBuf};

use bridge_modules::Keep;
use bridge_modules::archive::{Take, extract};
use bridge_modules::engines::{EngineFile, EngineList, kind_of};
use bridge_modules::install::measure;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let (Some(archive), Some(folder), None) = (arguments.next(), arguments.next(), arguments.next()) else {
        return Err("usage: measure_engine <archive> <folder in the archive>".into());
    };
    let kind = kind_of(&archive).ok_or("an archive of an unknown kind")?;
    let list = EngineList::built_in().ok_or("no built-in list")?;
    let known = &list.versions[0].files;

    let work = PathBuf::from(format!("{archive}.files"));
    std::fs::create_dir(&work)?;
    let result = files(kind, Path::new(&archive), &folder, known, &work);
    std::fs::remove_dir_all(&work)?;
    writeln!(std::io::stdout(), "{}", serde_json::to_string_pretty(&result?)?)?;
    Ok(())
}

fn files(
    kind: bridge_modules::ArchiveKind,
    archive: &Path,
    folder: &str,
    known: &[EngineFile],
    work: &Path,
) -> Result<Vec<EngineFile>, Box<dyn std::error::Error>> {
    let entries: Vec<String> = known.iter().map(|file| format!("{folder}/{}", file.entry)).collect();
    let takes: Vec<Take<'_>> = known
        .iter()
        .zip(&entries)
        .enumerate()
        .map(|(index, (file, entry))| Take {
            entry,
            out: work.join(index.to_string()),
            keep: if file.loaded_part_only {
                Keep::Loaded
            } else {
                Keep::Whole
            },
        })
        .collect();
    extract(kind, archive, &takes)?;
    known
        .iter()
        .zip(&takes)
        .map(|(file, take)| {
            let (size, sha256) = measure(&take.out)?;
            Ok(EngineFile {
                size,
                sha256,
                ..file.clone()
            })
        })
        .collect()
}
