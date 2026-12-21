//! `ProjectFile.project` and lookups by id.

use std::collections::HashMap;

use bridge_contract::{SceneId, SourceId};
use serde::Deserialize;

use crate::asset::Asset;
use crate::audio::{AudioChannel, AudioMixer};
use crate::ids::{AssetId, ChannelId, ProjectId, TransitionId};
use crate::scene::Scene;
use crate::settings::ProjectSettings;
use crate::source::Source;
use crate::studio::VirtualStudio;
use crate::transition::Transition;

/// The project document Studio sends. Bridge reads it and never writes it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// Project id.
    pub id: ProjectId,
    /// Project name.
    pub name: String,
    /// Output frame, audio format, transmission slot.
    pub settings: ProjectSettings,
    /// Scenes in list order. A new Studio project has none.
    pub scenes: Vec<Scene>,
    /// Sources shared by the scenes.
    pub sources: Vec<Source>,
    /// Files the project uses.
    pub assets: Vec<Asset>,
    /// Program mix.
    pub audio_mixer: AudioMixer,
    /// Transitions between scenes.
    pub transitions: Vec<Transition>,
    /// Virtual studio (format 5). `None` in a format 4 document and in a project without one.
    pub studio: Option<VirtualStudio>,
    #[serde(skip)]
    pub(crate) index: Index,
}

/// Position of every id in its list. Built once by [`crate::parse`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Index {
    pub(crate) scenes: HashMap<SceneId, usize>,
    pub(crate) sources: HashMap<SourceId, usize>,
    pub(crate) assets: HashMap<AssetId, usize>,
    pub(crate) channels: HashMap<ChannelId, usize>,
    pub(crate) transitions: HashMap<TransitionId, usize>,
}

impl Project {
    /// Scene by id.
    pub fn scene(&self, id: &SceneId) -> Option<&Scene> {
        self.index.scenes.get(id).map(|&at| &self.scenes[at])
    }

    /// Source by id.
    pub fn source(&self, id: &SourceId) -> Option<&Source> {
        self.index.sources.get(id).map(|&at| &self.sources[at])
    }

    /// Asset by id.
    pub fn asset(&self, id: &AssetId) -> Option<&Asset> {
        self.index.assets.get(id).map(|&at| &self.assets[at])
    }

    /// Mixer channel by id.
    pub fn channel(&self, id: &ChannelId) -> Option<&AudioChannel> {
        self.index.channels.get(id).map(|&at| &self.audio_mixer.channels[at])
    }

    /// Transition by id.
    pub fn transition(&self, id: &TransitionId) -> Option<&Transition> {
        self.index.transitions.get(id).map(|&at| &self.transitions[at])
    }

    /// First scene in the list. `None` for a project without scenes.
    pub fn first_scene(&self) -> Option<&Scene> {
        self.scenes.first()
    }
}
