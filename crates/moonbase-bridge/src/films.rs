//! Film control over the source manager: what `media.control` and `media.state` ask of it.
//!
//! The session knows sources and the manager knows films (a [`VideoKey`] without `sound`). A
//! source plays the film [`film_key`] says, so two sources with one file and equal settings share
//! one film and are controlled and listed together.

use std::collections::HashSet;
use std::sync::Arc;

use bridge_contract::{MediaAction, MediaFilm, MediaFilmState, SourceId};
use bridge_platform::{FilmAction, FilmHold, FilmState, SourceManager, VideoKey, film_key};
use bridge_project::Project;
use bridge_session::Films;

/// Controls the films of the source manager for the session.
pub(crate) struct FilmDesk {
    sources: Arc<SourceManager>,
}

impl FilmDesk {
    pub(crate) fn new(sources: Arc<SourceManager>) -> Self {
        Self { sources }
    }
}

/// What the operator's action does to the film.
pub(crate) const fn film_action(action: MediaAction) -> FilmAction {
    match action {
        MediaAction::Play => FilmAction::Play,
        MediaAction::Pause => FilmAction::Pause,
        MediaAction::Stop => FilmAction::Stop,
        MediaAction::Restart => FilmAction::Restart,
    }
}

/// What a film that does not play is called on the wire.
pub(crate) const fn media_state(state: FilmState) -> MediaFilmState {
    match state {
        FilmState::Held(FilmHold::Paused) => MediaFilmState::Paused,
        FilmState::Held(FilmHold::Stopped) => MediaFilmState::Stopped,
        FilmState::Ended => MediaFilmState::Ended,
    }
}

/// The film of `source` in `project`, if it plays one.
fn film_of(project: &Project, source: &SourceId) -> Option<VideoKey> {
    film_key(project, project.source(source)?)
}

impl Films for FilmDesk {
    fn control(&self, project: &Project, source: &SourceId, action: MediaAction) {
        if let Some(film) = film_of(project, source) {
            self.sources.film(&film, film_action(action));
        }
    }

    fn retain(&self, project: &Project) {
        let films: HashSet<VideoKey> = project
            .sources
            .iter()
            .filter_map(|source| film_key(project, source))
            .collect();
        self.sources.retain_films(|film| films.contains(film));
    }

    fn state(&self, project: &Project) -> Vec<MediaFilm> {
        let states = self.sources.film_states();
        if states.is_empty() {
            return Vec::new();
        }
        project
            .sources
            .iter()
            .filter_map(|source| {
                let film = film_key(project, source)?;
                let (_, state) = states.iter().find(|(held, _)| *held == film)?;
                Some(MediaFilm {
                    source_id: source.id.clone(),
                    state: media_state(*state),
                })
            })
            .collect()
    }

    fn on_change(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        self.sources.on_films_changed(notify);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use bridge_contract::ProjectBlob;
    use bridge_platform::{LiveError, LiveSink, Session, SessionFactory, SessionKey};
    use serde_json::Value;

    use super::*;

    const A: &str = "00000000-0000-4000-8000-000000000006";
    const B: &str = "00000000-0000-4000-8000-000000000007";
    const FILE_A: &str = "00000000-0000-4000-8000-000000000004";

    struct Nothing;

    impl Session for Nothing {}

    struct Open;

    impl SessionFactory for Open {
        fn open(&self, _: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            Ok(Box::new(Nothing))
        }
    }

    /// The Studio fixture with two film sources. `edit` changes the document.
    fn project(edit: impl FnOnce(&mut Value)) -> Project {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/video-sound.json");
        let mut document: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
        edit(&mut document["project"]);
        let Value::Object(map) = document else { unreachable!() };
        bridge_project::parse(&ProjectBlob(map)).expect("project").project
    }

    fn same_file(project: &mut Value) {
        let source = project["sources"]
            .as_array_mut()
            .expect("sources")
            .iter_mut()
            .find(|source| source["id"] == B)
            .expect("second source");
        source["assetId"] = FILE_A.into();
    }

    fn desk() -> (FilmDesk, Arc<SourceManager>) {
        let manager = Arc::new(SourceManager::manual(
            Box::new(Open),
            Duration::from_secs(10),
            Duration::from_secs(2),
        ));
        (FilmDesk::new(Arc::clone(&manager)), manager)
    }

    fn held(state: &[MediaFilm]) -> Vec<(String, MediaFilmState)> {
        state
            .iter()
            .map(|film| (film.source_id.to_string(), film.state))
            .collect()
    }

    #[test]
    fn every_action_and_state_has_its_wire_name() {
        assert_eq!(film_action(MediaAction::Restart), FilmAction::Restart);
        assert_eq!(film_action(MediaAction::Stop), FilmAction::Stop);
        assert_eq!(media_state(FilmState::Ended), MediaFilmState::Ended);
        assert_eq!(media_state(FilmState::Held(FilmHold::Paused)), MediaFilmState::Paused);
        assert_eq!(media_state(FilmState::Held(FilmHold::Stopped)), MediaFilmState::Stopped);
    }

    #[test]
    fn a_film_is_held_for_every_source_that_plays_the_same_file_and_only_for_those() {
        let (desk, manager) = desk();
        let apart = project(|_| {});
        desk.control(&apart, &A.into(), MediaAction::Pause);
        assert_eq!(held(&desk.state(&apart)), [(A.to_owned(), MediaFilmState::Paused)]);

        // The second source now points at the same file: the document says one film.
        let shared = project(same_file);
        assert_eq!(
            held(&desk.state(&shared)),
            [
                (A.to_owned(), MediaFilmState::Paused),
                (B.to_owned(), MediaFilmState::Paused)
            ],
            "both sources are listed"
        );
        desk.control(&shared, &B.into(), MediaAction::Play);
        assert!(
            desk.state(&shared).is_empty(),
            "play through the other source ended the hold of both"
        );
        manager.sweep(Instant::now());
    }

    #[test]
    fn a_document_without_the_film_forgets_its_hold() {
        let (desk, _manager) = desk();
        let before = project(|_| {});
        desk.control(&before, &A.into(), MediaAction::Stop);
        desk.retain(&before);
        assert_eq!(held(&desk.state(&before)), [(A.to_owned(), MediaFilmState::Stopped)]);
        // A new file for the source is another film.
        let after = project(|project| {
            project["assets"][0]["metadata"]["sha256"] = "ab".repeat(32).into();
        });
        desk.retain(&after);
        assert!(
            desk.state(&before).is_empty(),
            "the hold is gone, whatever the document says"
        );
        assert!(desk.state(&after).is_empty());
    }
}
