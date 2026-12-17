//! The port of film control: what the session asks of the video decoders.
//!
//! The trait lives here because `moonbase-bridge`, which implements it over the source manager,
//! depends on this crate. The session checks `media.control` against the document and hands the
//! document along, so the implementation can tell which film a source plays.

use std::sync::Arc;

use bridge_contract::{MediaAction, MediaFilm, SourceId};
use bridge_project::Project;

/// Controls the films of the loaded document. None of the methods blocks on a decoder.
pub trait Films: Send + Sync {
    /// Does `action` to the film of `source`, which the session found to be an animation that is
    /// a video file with a stored file.
    fn control(&self, project: &Project, source: &SourceId, action: MediaAction);

    /// A document was loaded: forgets the holds of films that none of its sources plays.
    fn retain(&self, project: &Project);

    /// The sources whose film does not play: held by the operator, or ended. Sources that share
    /// one film are all listed.
    fn state(&self, project: &Project) -> Vec<MediaFilm>;

    /// Calls `notify`, from any thread and with no lock held, when [`Films::state`] may have
    /// changed. Called once, right after the port is set.
    fn on_change(&self, notify: Arc<dyn Fn() + Send + Sync>);
}
