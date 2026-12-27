//! The director host of Moonbase Bridge (`docs/director-plugins.md`).
//!
//! Bridge has no director of its own. A director plugin is a program in a folder of the machine:
//! the host finds it, checks its manifest, starts it, tells it what the studio looks like and what
//! the microphones deliver, and executes the cuts it asks for. The host keeps three guards: the
//! operator wins over a late cut, a cut goes only to a scene the operator made available, and a
//! plugin that died or went silent turns the automatic off.
//!
//! A failure of the plugin or of the host turns automatic choice off. It never stops the program.

mod board;
mod child;
mod handle;
mod manifest;
mod process;
mod registry;
mod runner;
mod stage;
mod values;

pub use handle::{CameraFrames, Handle, MicrophoneSound};
pub use manifest::{
    MANIFEST_FILE, MAX_MANIFEST_BYTES, ManifestError, PluginFolder, load_folder, parse_manifest, platform,
};
pub use runner::{Delivery, HostConfig, Ports, PublishPlugins, PublishState, SwitchScene, Timeouts, spawn};
pub use stage::{
    CandidateScene, HeardMicrophone, MAX_HEARD_MICROPHONES, MAX_WATCHED_CAMERAS, Media, SceneKeys, Stage,
    WatchedCamera, heard_microphones, plugin_stage,
};
pub use values::clean_values;
