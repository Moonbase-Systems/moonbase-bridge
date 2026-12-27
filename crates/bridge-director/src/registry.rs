//! The plugins of the directors folder: what is in it and which of it can run.

use std::fs;
use std::path::{Path, PathBuf};

use bridge_contract::{DirectorPlugin, PluginError, PluginState, plugin_error};
use tracing::warn;

use crate::manifest::{ManifestError, PluginFolder, load_folder};

/// Most sub-folders that are listed.
const MAX_FOLDERS: usize = 256;

/// One sub-folder of the directors folder.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// Name of the sub-folder.
    pub(crate) folder: String,
    /// The plugin, or why it is none.
    pub(crate) plugin: Result<PluginFolder, ManifestError>,
}

/// The content of the directors folder at the last read, ordered by folder name.
#[derive(Debug, Clone, Default)]
pub(crate) struct Registry {
    entries: Vec<Entry>,
}

impl Registry {
    /// Reads `dir` for the machine `platform`. A folder that cannot be read lists nothing.
    pub(crate) fn scan(dir: &Path, platform: &str) -> Self {
        let mut folders = folders(dir);
        folders.sort();
        folders.truncate(MAX_FOLDERS);
        let mut entries: Vec<Entry> = Vec::with_capacity(folders.len());
        for (folder, path) in folders {
            let mut plugin = load_folder(&path, platform);
            if let Ok(found) = &plugin {
                let id = &found.manifest.id;
                if let Some(first) = entries
                    .iter()
                    .find(|entry| entry.plugin.as_ref().is_ok_and(|other| &other.manifest.id == id))
                {
                    plugin = Err(ManifestError {
                        code: plugin_error::DUPLICATE_ID,
                        message: format!("id: \"{id}\" is already the id of the folder \"{}\"", first.folder),
                    });
                }
            }
            entries.push(Entry { folder, plugin });
        }
        Self { entries }
    }

    /// The plugin with `id`.
    pub(crate) fn find(&self, id: &str) -> Option<&PluginFolder> {
        self.entries
            .iter()
            .filter_map(|entry| entry.plugin.as_ref().ok())
            .find(|plugin| plugin.manifest.id == id)
    }

    /// The list of `director.plugins.state`. `running` overrides the state of one plugin.
    pub(crate) fn list(&self, running: Option<(&str, PluginState, Option<&PluginError>)>) -> Vec<DirectorPlugin> {
        self.entries.iter().map(|entry| describe(entry, running)).collect()
    }
}

/// The sub-folders of `dir` with their names. A link that leads out of `dir` is not one of them.
fn folders(dir: &Path) -> Vec<(String, PathBuf)> {
    let (Ok(root), Ok(read)) = (dir.canonicalize(), fs::read_dir(dir)) else {
        warn!(dir = %dir.display(), "cannot read the directors folder");
        return Vec::new();
    };
    read.filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let target = path.canonicalize().ok()?;
            if !target.is_dir() {
                return None;
            }
            if !target.starts_with(&root) {
                warn!(path = %path.display(), "a link out of the directors folder is not followed");
                return None;
            }
            Some((entry.file_name().to_string_lossy().into_owned(), path))
        })
        .collect()
}

fn describe(entry: &Entry, running: Option<(&str, PluginState, Option<&PluginError>)>) -> DirectorPlugin {
    let mut listed = DirectorPlugin {
        id: None,
        folder: entry.folder.clone(),
        state: PluginState::Invalid,
        error: None,
        name: None,
        description: None,
        version: None,
        author: None,
        homepage: None,
        inputs: None,
        fields: Vec::new(),
        tools: Vec::new(),
        reasons: std::collections::BTreeMap::new(),
        signals: std::collections::BTreeMap::new(),
    };
    match &entry.plugin {
        Err(error) => {
            listed.error = Some(PluginError {
                code: error.code.to_owned(),
                message: error.message.clone(),
            });
        }
        Ok(plugin) => {
            let manifest = plugin.manifest.clone();
            listed.state = if plugin.program.is_some() {
                PluginState::Available
            } else {
                PluginState::Unsupported
            };
            if let Some((id, state, error)) = running
                && id == manifest.id
                && plugin.program.is_some()
            {
                listed.state = state;
                listed.error = error.cloned();
            }
            listed.id = Some(manifest.id);
            listed.name = Some(manifest.name);
            listed.description = manifest.description;
            listed.version = Some(manifest.version);
            listed.author = manifest.author;
            listed.homepage = manifest.homepage;
            listed.inputs = Some(manifest.inputs);
            listed.fields = manifest.fields;
            listed.tools = manifest.tools;
            listed.reasons = manifest.reasons;
            listed.signals = manifest.signals;
        }
    }
    listed
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use bridge_contract::{PluginState, plugin_error};

    use super::Registry;

    fn plugin(dir: &Path, folder: &str, id: &str, platform: &str) {
        let path = dir.join(folder);
        fs::create_dir_all(&path).expect("folder");
        fs::write(path.join("run"), "").expect("program");
        let manifest =
            format!(r#"{{"api":1,"id":"{id}","name":"n","version":"1","run":{{"{platform}":{{"program":"run"}}}}}}"#);
        fs::write(path.join("manifest.json"), manifest).expect("manifest");
    }

    #[test]
    fn lists_folders_by_name_with_their_states() {
        let dir = tempfile::tempdir().expect("dir");
        plugin(dir.path(), "b-second", "same", "test-os");
        plugin(dir.path(), "a-first", "same", "test-os");
        plugin(dir.path(), "c-other", "other", "plan9-mips");
        fs::create_dir(dir.path().join("d-broken")).expect("folder");
        fs::write(dir.path().join("a-file"), "").expect("file");
        let registry = Registry::scan(dir.path(), "test-os");
        let list = registry.list(None);
        let states: Vec<_> = list.iter().map(|p| (p.folder.as_str(), p.state)).collect();
        assert_eq!(
            states,
            [
                ("a-first", PluginState::Available),
                ("b-second", PluginState::Invalid),
                ("c-other", PluginState::Unsupported),
                ("d-broken", PluginState::Invalid),
            ]
        );
        assert_eq!(list[1].error.as_ref().expect("error").code, plugin_error::DUPLICATE_ID);
        assert_eq!(list[1].id, None);
        assert!(registry.find("same").is_some_and(|p| p.dir.ends_with("a-first")));
        let running = registry.list(Some(("same", PluginState::Running, None)));
        assert_eq!(running[0].state, PluginState::Running);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_folder_is_not_listed() {
        let outside = tempfile::tempdir().expect("outside");
        plugin(outside.path(), "p", "outside", "test-os");
        let dir = tempfile::tempdir().expect("dir");
        std::os::unix::fs::symlink(outside.path().join("p"), dir.path().join("link")).expect("link");
        assert!(Registry::scan(dir.path(), "test-os").list(None).is_empty());
    }
}
