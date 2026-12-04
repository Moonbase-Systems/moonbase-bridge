//! The session and RTMP machines against the tables in `docs/contract.md`.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;

use bridge_contract::{
    ErrorCode, ErrorPayload, ProjectBlob, ProjectUpdate, RtmpState, SceneId, ServerFrame, SessionLoad, SessionState,
};
use bridge_session::{Command, Effect, OutputCommand, OutputEvent, ProgramChange, Session, StreamSettings};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

const T0: &str = "2026-01-01T00:00:00Z";
const T1: &str = "2026-01-01T00:00:01Z";

/// Two scenes, 1920×1080 at 30 fps, publishing to a local server.
fn document() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/transitions.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
    doc["project"]["settings"]["output"]["destination"] =
        json!({ "service": "custom", "url": "rtmp://127.0.0.1:1935/live/", "streamKey": " moonbase " });
    doc
}

fn blob(value: Value) -> ProjectBlob {
    match value {
        Value::Object(map) => ProjectBlob(map),
        other => panic!("not an object: {other}"),
    }
}

fn scene_ids() -> (SceneId, SceneId) {
    let doc = document();
    let id = |at: usize| SceneId::from(doc["project"]["scenes"][at]["id"].as_str().expect("scene id"));
    (id(0), id(1))
}

fn load(revision: u64) -> Command {
    Command::Load(SessionLoad {
        revision,
        project: blob(document()),
    })
}

fn update(base_revision: u64, revision: u64, project: Value) -> Command {
    Command::Update(ProjectUpdate {
        revision,
        base_revision,
        project: blob(project),
    })
}

fn failure() -> ErrorPayload {
    ErrorPayload {
        code: ErrorCode::Internal,
        message: "connection refused".to_owned(),
        details: None,
    }
}

fn published(effects: &[Effect]) -> Vec<&ServerFrame> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Publish(frame) => Some(frame),
            _ => None,
        })
        .collect()
}

fn output(effects: &[Effect]) -> Vec<&OutputCommand> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Output(command) => Some(command),
            _ => None,
        })
        .collect()
}

fn ready() -> Session {
    let mut session = Session::new(T0, true);
    session.handle(load(10), T0).expect("load");
    session
}

fn live() -> Session {
    let mut session = ready();
    session.handle(Command::Start, T0).expect("start");
    session.on_output(OutputEvent::Live, T0);
    session
}

#[test]
fn load_reports_ready_with_revision_and_the_first_scene() {
    let (first, _) = scene_ids();
    let mut session = Session::new(T0, true);
    let effects = session.handle(load(7), T0).expect("load");

    assert_eq!(session.state(), SessionState::Ready);
    let payload = session.session_payload();
    assert_eq!(payload.revision, Some(7));
    assert_eq!(payload.program_scene_id, Some(first.clone()));
    assert_eq!(payload.project_id.as_deref(), document()["project"]["id"].as_str());
    assert_eq!(payload.project_name.as_deref(), document()["project"]["name"].as_str());
    assert!(matches!(effects[0], Effect::ProjectLoaded(_)));
    assert_eq!(
        effects[1],
        Effect::ProgramChanged {
            scene_id: Some(first),
            reason: ProgramChange::Loaded
        }
    );
    assert_eq!(
        published(&effects),
        [&ServerFrame::SessionState {
            payload: payload.clone()
        }]
    );
}

#[test]
fn a_project_without_scenes_loads_with_nothing_on_program() {
    let mut empty = document();
    empty["project"]["scenes"] = json!([]);
    let mut session = ready();
    let effects = session
        .handle(update(10, 11, empty.clone()), T1)
        .expect("a new Studio project has no scenes");
    assert_eq!(session.program_scene(), None);
    assert_eq!(session.session_payload().program_scene_id, None);
    assert!(effects.contains(&Effect::ProgramChanged {
        scene_id: None,
        reason: ProgramChange::SceneRemoved
    }));

    let mut fresh = Session::new(T0, true);
    let effects = fresh
        .handle(
            Command::Load(SessionLoad {
                revision: 1,
                project: blob(empty),
            }),
            T0,
        )
        .expect("load");
    assert_eq!(fresh.state(), SessionState::Ready);
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ProgramChanged { .. }))
    );
}

#[test]
fn a_rejected_document_changes_nothing() {
    let mut session = ready();
    let before = session.session_payload();

    let mut bad = document();
    bad["formatVersion"] = json!(99);
    let error = session
        .handle(
            Command::Load(SessionLoad {
                revision: 11,
                project: blob(bad.clone()),
            }),
            T1,
        )
        .expect_err("rejected");
    assert_eq!(error.code, ErrorCode::InvalidProject);
    assert_eq!(session.session_payload(), before);

    let error = session.handle(update(10, 11, bad), T1).expect_err("rejected");
    assert_eq!(error.code, ErrorCode::InvalidProject);
    assert_eq!(session.session_payload(), before);
}

#[test]
fn update_checks_revisions() {
    let mut session = ready();

    let error = session.handle(update(9, 11, document()), T1).expect_err("stale base");
    assert_eq!(error.code, ErrorCode::RevisionConflict);

    let error = session
        .handle(update(10, 10, document()), T1)
        .expect_err("same revision");
    assert_eq!(error.code, ErrorCode::InvalidPayload);

    let effects = session.handle(update(10, 11, document()), T1).expect("update");
    assert_eq!(session.session_payload().revision, Some(11));
    assert_eq!(session.state(), SessionState::Ready);
    assert_eq!(published(&effects).len(), 1);
}

#[test]
fn update_is_accepted_while_streaming_and_keeps_rtmp() {
    let mut session = live();
    session.handle(update(10, 11, document()), T1).expect("update");
    assert_eq!(session.state(), SessionState::Running);
    assert_eq!(session.rtmp_state(), RtmpState::Live);
    assert_eq!(session.rtmp_payload().since, T0);
}

#[test]
fn removing_the_program_scene_moves_program_to_the_first_scene() {
    let (first, second) = scene_ids();
    let mut session = ready();
    session
        .handle(Command::SetScene(second.clone()), T1)
        .expect("set scene");
    assert_eq!(session.program_scene(), Some(&second));

    let mut without_second = document();
    without_second["project"]["scenes"]
        .as_array_mut()
        .expect("scenes")
        .truncate(1);
    let effects = session.handle(update(10, 11, without_second), T1).expect("update");
    assert_eq!(session.program_scene(), Some(&first));
    assert!(effects.contains(&Effect::ProgramChanged {
        scene_id: Some(first),
        reason: ProgramChange::SceneRemoved
    }));
}

#[test]
fn reloading_keeps_the_program_scene_when_it_still_exists() {
    let (_, second) = scene_ids();
    let mut session = ready();
    session
        .handle(Command::SetScene(second.clone()), T1)
        .expect("set scene");
    let effects = session.handle(load(20), T1).expect("reload");
    assert_eq!(session.program_scene(), Some(&second));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ProgramChanged { .. }))
    );
}

#[test]
fn set_scene_rejects_an_unknown_scene_and_ignores_the_current_one() {
    let (first, _) = scene_ids();
    let mut session = ready();
    let error = session
        .handle(Command::SetScene(SceneId::from("missing")), T1)
        .expect_err("unknown scene");
    assert_eq!(error.code, ErrorCode::InvalidPayload);
    assert_eq!(error.details.expect("details")["sceneId"], "missing");

    assert_eq!(
        session.handle(Command::SetScene(first), T1).expect("same scene"),
        Vec::new()
    );
}

#[test]
fn a_full_stream_cycle() {
    let mut session = ready();

    let effects = session.handle(Command::Start, T1).expect("start");
    assert_eq!(
        (session.state(), session.rtmp_state()),
        (SessionState::Running, RtmpState::Connecting)
    );
    assert_eq!(session.rtmp_payload().since, T1);
    assert_eq!(
        output(&effects),
        [&OutputCommand::Start(StreamSettings {
            width: 1920,
            height: 1080,
            frame_rate: 30.0,
            url: "rtmp://127.0.0.1:1935/live".to_owned(),
            stream_key: "moonbase".to_owned(),
            encoder: "auto".to_owned(),
            video_bitrate_kbps: 4_500,
            keyframe_interval_sec: 2.0,
            audio_bitrate_kbps: 160,
            sample_rate: 48_000,
            channels: 2,
        })]
    );

    session.on_output(OutputEvent::Live, T1);
    assert_eq!(session.rtmp_state(), RtmpState::Live);

    let effects = session.handle(Command::Pause, T1).expect("pause");
    assert_eq!(session.rtmp_state(), RtmpState::Paused);
    assert_eq!(output(&effects), [&OutputCommand::Pause]);

    let effects = session.handle(Command::Resume, T1).expect("resume");
    assert_eq!(session.rtmp_state(), RtmpState::Connecting);
    assert_eq!(output(&effects), [&OutputCommand::Resume]);

    session.on_output(OutputEvent::Failed(failure()), T1);
    assert_eq!(
        (session.state(), session.rtmp_state()),
        (SessionState::Running, RtmpState::Error)
    );
    assert_eq!(session.rtmp_payload().error, Some(failure()));

    session.handle(Command::Resume, T1).expect("retry");
    session.on_output(OutputEvent::Live, T1);
    assert_eq!(session.rtmp_payload().error, None);

    let effects = session.handle(Command::Stop, T1).expect("stop");
    assert_eq!(
        (session.state(), session.rtmp_state()),
        (SessionState::Stopping, RtmpState::Idle)
    );
    assert_eq!(published(&effects).len(), 2);
    assert_eq!(output(&effects), [&OutputCommand::Stop]);

    session.on_output(OutputEvent::Stopped, T1);
    assert_eq!(session.state(), SessionState::Ready);
    assert_eq!(session.session_payload().revision, Some(10));
}

#[test]
fn a_failed_stop_is_a_session_error_that_a_new_load_clears() {
    let mut session = live();
    session.handle(Command::Stop, T1).expect("stop");
    session.on_output(OutputEvent::StopFailed(failure()), T1);
    assert_eq!(session.state(), SessionState::Error);
    assert_eq!(session.session_payload().error, Some(failure()));
    assert_eq!(session.rtmp_state(), RtmpState::Idle);

    session.handle(load(30), T1).expect("load after error");
    assert_eq!(session.state(), SessionState::Ready);
    assert_eq!(session.session_payload().error, None);
}

#[test]
fn a_late_report_changes_nothing() {
    let mut session = ready();
    session.handle(Command::Start, T0).expect("start");
    session.handle(Command::Stop, T0).expect("stop while connecting");
    assert_eq!(session.rtmp_state(), RtmpState::Idle);

    assert_eq!(session.on_output(OutputEvent::Live, T1), Vec::new());
    assert_eq!(session.on_output(OutputEvent::Failed(failure()), T1), Vec::new());
    assert_eq!(session.rtmp_state(), RtmpState::Idle);
}

#[test]
fn without_an_output_start_is_not_supported() {
    let mut session = Session::new(T0, false);
    session.handle(load(1), T0).expect("load");
    let error = session.handle(Command::Start, T0).expect_err("no output");
    assert_eq!(error.code, ErrorCode::NotSupported);
    assert_eq!(session.state(), SessionState::Ready);
}

fn start_error(doc: Value) -> ErrorPayload {
    let mut session = Session::new(T0, true);
    session
        .handle(
            Command::Load(SessionLoad {
                revision: 1,
                project: blob(doc),
            }),
            T0,
        )
        .expect("load");
    let error = session.handle(Command::Start, T1).expect_err("not configured");
    assert_eq!(
        (session.state(), session.rtmp_state()),
        (SessionState::Ready, RtmpState::Idle)
    );
    error
}

fn field(error: &ErrorPayload) -> &str {
    assert_eq!(error.code, ErrorCode::StreamNotConfigured);
    error.details.as_ref().expect("details")["field"]
        .as_str()
        .expect("field")
}

#[test]
fn start_without_a_destination_is_not_configured() {
    let mut doc = document();
    doc["project"]["settings"]["output"]
        .as_object_mut()
        .expect("output")
        .remove("destination");
    assert_eq!(field(&start_error(doc)), "settings.output.destination");

    let mut doc = document();
    doc["project"]["settings"]["output"]["destination"]["url"] = json!("  ");
    assert_eq!(field(&start_error(doc)), "settings.output.destination.url");

    let mut doc = document();
    doc["project"]["settings"]["output"]["destination"]["url"] = json!("http://example.com/live");
    assert_eq!(field(&start_error(doc)), "settings.output.destination.url");

    let mut doc = document();
    doc["project"]["settings"]["output"]["video"] = json!({ "bitrateKbps": 0 });
    assert_eq!(field(&start_error(doc)), "settings.output.video.bitrateKbps");
}

#[test]
fn stream_settings_hide_the_key_in_debug() {
    let mut session = ready();
    let effects = session.handle(Command::Start, T1).expect("start");
    let text = format!("{:?}", output(&effects));
    assert!(!text.contains("moonbase\""), "{text}");
    assert!(text.contains("****"), "{text}");
}

// Every reachable state against an independent copy of the contract tables.

#[derive(Debug, Clone, Copy)]
enum Input {
    Load,
    Update,
    SetScene,
    Start,
    Stop,
    Pause,
    Resume,
    Live,
    Failed,
    Stopped,
    StopFailed,
}

const INPUTS: [Input; 11] = [
    Input::Load,
    Input::Update,
    Input::SetScene,
    Input::Start,
    Input::Stop,
    Input::Pause,
    Input::Resume,
    Input::Live,
    Input::Failed,
    Input::Stopped,
    Input::StopFailed,
];

type Machines = (SessionState, RtmpState);

/// What `docs/contract.md` says should happen. `None` means "unchanged, no event".
fn expected(from: Machines, loaded: bool, input: Input) -> Result<Option<Machines>, ErrorCode> {
    use RtmpState as R;
    use SessionState as S;
    let (session, rtmp) = from;
    match input {
        Input::Load => match session {
            S::Connected | S::Ready | S::Error => Ok(Some((S::Ready, rtmp))),
            _ => Err(ErrorCode::InvalidState),
        },
        Input::Update => match session {
            S::Ready | S::Running | S::Stopping if loaded => Ok(Some(from)),
            _ => Err(ErrorCode::InvalidState),
        },
        Input::SetScene => match session {
            S::Ready | S::Running if loaded => Ok(Some(from)),
            _ => Err(ErrorCode::InvalidState),
        },
        Input::Start => match from {
            (S::Ready, R::Idle) => Ok(Some((S::Running, R::Connecting))),
            _ => Err(ErrorCode::InvalidState),
        },
        Input::Stop => match session {
            S::Running => Ok(Some((S::Stopping, R::Idle))),
            _ => Err(ErrorCode::InvalidState),
        },
        Input::Pause => match from {
            (S::Running, R::Live) => Ok(Some((S::Running, R::Paused))),
            _ => Err(ErrorCode::InvalidState),
        },
        Input::Resume => match from {
            (S::Running, R::Paused | R::Error) => Ok(Some((S::Running, R::Connecting))),
            _ => Err(ErrorCode::InvalidState),
        },
        Input::Live => Ok(matches!(from, (S::Running, R::Connecting)).then_some((S::Running, R::Live))),
        Input::Failed => Ok(matches!(from, (S::Running, R::Connecting | R::Live)).then_some((S::Running, R::Error))),
        Input::Stopped => Ok((session == S::Stopping).then_some((S::Ready, rtmp))),
        Input::StopFailed => Ok((session == S::Stopping).then_some((S::Error, rtmp))),
    }
}

fn apply(session: &mut Session, input: Input) -> Result<Vec<Effect>, ErrorPayload> {
    let revision = session.session_payload().revision.unwrap_or(0);
    let (first, second) = scene_ids();
    let other = if session.program_scene() == Some(&first) {
        second
    } else {
        first
    };
    match input {
        Input::Load => session.handle(load(revision + 100), T1),
        Input::Update => session.handle(update(revision, revision + 1, document()), T1),
        Input::SetScene => session.handle(Command::SetScene(other), T1),
        Input::Start => session.handle(Command::Start, T1),
        Input::Stop => session.handle(Command::Stop, T1),
        Input::Pause => session.handle(Command::Pause, T1),
        Input::Resume => session.handle(Command::Resume, T1),
        Input::Live => Ok(session.on_output(OutputEvent::Live, T1)),
        Input::Failed => Ok(session.on_output(OutputEvent::Failed(failure()), T1)),
        Input::Stopped => Ok(session.on_output(OutputEvent::Stopped, T1)),
        Input::StopFailed => Ok(session.on_output(OutputEvent::StopFailed(failure()), T1)),
    }
}

fn machines(session: &Session) -> Machines {
    (session.state(), session.rtmp_state())
}

fn check_invariants(session: &Session) {
    let payload = session.session_payload();
    assert_eq!(payload.revision.is_some(), session.loaded().is_some(), "{payload:?}");
    let has_scene = session.loaded().is_some_and(|loaded| !loaded.project.scenes.is_empty());
    assert_eq!(payload.program_scene_id.is_some(), has_scene, "{payload:?}");
    if let (Some(scene), Some(loaded)) = (session.program_scene(), session.loaded()) {
        assert!(
            loaded.project.scene(scene).is_some(),
            "Program scene {scene} is not in the project"
        );
    }
    if session.rtmp_state() != RtmpState::Idle {
        assert_eq!(
            session.state(),
            SessionState::Running,
            "RTMP {:?} outside running",
            session.rtmp_state()
        );
    }
    assert_eq!(payload.error.is_some(), session.state() == SessionState::Error);
    assert_eq!(
        session.rtmp_payload().error.is_some(),
        session.rtmp_state() == RtmpState::Error
    );
}

#[test]
fn every_reachable_state_follows_the_contract_tables() {
    let mut seen: HashSet<(Machines, bool)> = HashSet::new();
    let mut queue = VecDeque::from([Session::new(T0, true)]);
    let mut checked = 0;

    while let Some(session) = queue.pop_front() {
        let key = (machines(&session), session.loaded().is_some());
        if !seen.insert(key) {
            continue;
        }
        check_invariants(&session);

        for input in INPUTS {
            let mut next = session.clone();
            let from = machines(&session);
            let result = apply(&mut next, input);
            let expectation = expected(from, session.loaded().is_some(), input);
            checked += 1;

            match (result, expectation) {
                (Err(error), Err(code)) => {
                    assert_eq!(error.code, code, "{input:?} in {from:?}");
                    assert_eq!(
                        next.session_payload(),
                        session.session_payload(),
                        "{input:?} in {from:?}"
                    );
                    assert_eq!(next.rtmp_payload(), session.rtmp_payload(), "{input:?} in {from:?}");
                }
                (Ok(effects), Ok(None)) => {
                    assert_eq!(effects, Vec::new(), "{input:?} in {from:?} should be ignored");
                    assert_eq!(machines(&next), from);
                }
                (Ok(effects), Ok(Some(to))) => {
                    assert_eq!(machines(&next), to, "{input:?} in {from:?}");
                    let frames = published(&effects);
                    let rtmp_events = frames
                        .iter()
                        .filter(|frame| matches!(frame, ServerFrame::RtmpState { .. }))
                        .count();
                    assert_eq!(
                        rtmp_events,
                        usize::from(to.1 != from.1),
                        "{input:?} in {from:?}: {frames:?}"
                    );
                    let session_changed = to.0 != from.0;
                    let session_events = frames
                        .iter()
                        .filter(|frame| matches!(frame, ServerFrame::SessionState { .. }))
                        .count();
                    if session_changed {
                        assert_eq!(session_events, 1, "{input:?} in {from:?}");
                    }
                    check_invariants(&next);
                    queue.push_back(next);
                }
                (result, expectation) => {
                    panic!("{input:?} in {from:?}: got {result:?}, contract says {expectation:?}");
                }
            }
        }
    }

    // connected; ready; running × connecting/live/paused/error; stopping; error.
    assert_eq!(seen.len(), 8, "{seen:?}");
    assert_eq!(checked, 8 * INPUTS.len());
}
