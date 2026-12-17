//! The recording machine, next to the session and RTMP machines.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;

use bridge_contract::{
    ErrorCode, ErrorPayload, ProjectBlob, ProjectUpdate, RecordingState, RtmpState, ServerFrame, SessionLoad,
    SessionState,
};
use bridge_session::{Command, Effect, OutputEvent, RecorderCommand, RecorderEvent, RecordingSettings, Session};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

const T0: &str = "2026-01-01T00:00:00Z";
const T1: &str = "2026-01-01T00:00:01Z";
const T2: &str = "2026-01-01T00:00:02Z";

/// Two scenes, 1920×1080 at 30 fps, publishing to a local server.
fn document() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/transitions.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
    doc["project"]["settings"]["output"]["destination"] =
        json!({ "service": "custom", "url": "rtmp://127.0.0.1:1935/live/", "streamKey": "moonbase" });
    doc
}

fn blob(value: Value) -> ProjectBlob {
    match value {
        Value::Object(map) => ProjectBlob(map),
        other => panic!("not an object: {other}"),
    }
}

fn load_of(revision: u64, doc: Value) -> Command {
    Command::Load(SessionLoad {
        revision,
        project: blob(doc),
    })
}

fn update_of(base_revision: u64, revision: u64, doc: Value) -> Command {
    Command::Update(ProjectUpdate {
        revision,
        base_revision,
        project: blob(doc),
    })
}

fn resized() -> Value {
    let mut doc = document();
    doc["project"]["settings"]["outputProfile"]["width"] = json!(1280);
    doc["project"]["settings"]["outputProfile"]["height"] = json!(720);
    doc
}

fn faster() -> Value {
    let mut doc = document();
    doc["project"]["settings"]["outputProfile"]["frameRate"] = json!(60);
    doc
}

fn foreign() -> Value {
    let mut doc = document();
    doc["project"]["id"] = json!("00000000-0000-4000-8000-0000000000ff");
    doc
}

fn broken_profile() -> Value {
    let mut doc = document();
    doc["project"]["settings"]["outputProfile"]["width"] = json!(0);
    doc
}

fn failure() -> ErrorPayload {
    ErrorPayload {
        code: ErrorCode::RecordingFailed,
        message: "the disk is full".to_owned(),
        details: Some(serde_json::Map::from_iter([("reason".to_owned(), json!("disk_full"))])),
    }
}

fn session() -> Session {
    let mut session = Session::new(T0, true);
    session.set_recorder_available(true);
    session
}

fn ready() -> Session {
    let mut session = session();
    session.handle(load_of(10, document()), T0).expect("load");
    session
}

fn recorder(effects: &[Effect]) -> Vec<&RecorderCommand> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Recorder(command) => Some(command),
            _ => None,
        })
        .collect()
}

fn frames(effects: &[Effect]) -> Vec<&ServerFrame> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Publish(frame) => Some(frame),
            _ => None,
        })
        .collect()
}

fn count_session_events(effects: &[Effect]) -> usize {
    frames(effects)
        .iter()
        .filter(|frame| matches!(frame, ServerFrame::SessionState { .. }))
        .count()
}

fn opening() -> RecorderEvent {
    RecorderEvent::Opening {
        folder: "/v/MoonBase".to_owned(),
        file: "Show-20260101-000000.mkv".to_owned(),
    }
}

fn recording() -> Session {
    let mut session = ready();
    session.handle(Command::RecordStart, T1).expect("start");
    session.on_recorder(opening(), T1);
    session.on_recorder(RecorderEvent::Started, T1);
    assert_eq!(session.recording_state(), RecordingState::Recording);
    session
}

#[test]
fn a_recording_without_a_stream_leaves_the_session_ready() {
    let mut session = ready();
    let before = (session.session_payload(), session.rtmp_payload());
    let effects = session.handle(Command::RecordStart, T1).expect("start");
    assert_eq!(session.recording_state(), RecordingState::Starting);
    assert_eq!(session.recording_payload().since, T1);
    assert_eq!(
        recorder(&effects),
        [&RecorderCommand::Start(RecordingSettings {
            project_name: document()["project"]["name"].as_str().expect("name").to_owned(),
            width: 1920,
            height: 1080,
            frame_rate: 30.0,
            encoder: "auto".to_owned(),
        })]
    );
    assert_eq!(count_session_events(&effects), 0);

    session.on_recorder(opening(), T1);
    let payload = session.recording_payload();
    assert_eq!(payload.folder.as_deref(), Some("/v/MoonBase"));
    assert_eq!(payload.file.as_deref(), Some("Show-20260101-000000.mkv"));
    let effects = session.on_recorder(RecorderEvent::Started, T2);
    assert_eq!(session.recording_state(), RecordingState::Recording);
    assert_eq!(session.recording_payload().since, T2);
    assert_eq!(count_session_events(&effects), 0);
    assert_eq!((session.session_payload(), session.rtmp_payload()), before);
    assert_eq!(session.state(), SessionState::Ready);
}

#[test]
fn a_recording_needs_no_rtmp_destination() {
    let mut doc = document();
    doc["project"]["settings"]["output"]["destination"] = Value::Null;
    let mut session = session();
    session.handle(load_of(1, doc), T0).expect("load");
    assert_eq!(
        session.handle(Command::Start, T0).expect_err("no destination").code,
        ErrorCode::StreamNotConfigured
    );
    session
        .handle(Command::RecordStart, T0)
        .expect("a recording does not need one");
}

#[test]
fn stop_goes_through_stopping_and_the_file_stays_named() {
    let mut session = recording();
    let effects = session.handle(Command::RecordStop, T1).expect("stop");
    assert_eq!(session.recording_state(), RecordingState::Stopping);
    assert_eq!(recorder(&effects), [&RecorderCommand::Stop]);
    let effects = session.on_recorder(RecorderEvent::Stopped, T2);
    assert_eq!(session.recording_state(), RecordingState::Idle);
    assert_eq!(
        session.recording_payload().file.as_deref(),
        Some("Show-20260101-000000.mkv")
    );
    assert_eq!(session.recording_payload().since, T2);
    assert_eq!(count_session_events(&effects), 1, "session.state is sent again");
    assert_eq!(session.state(), SessionState::Ready);
}

#[test]
fn a_stop_during_starting_is_accepted_and_a_late_started_changes_nothing() {
    let mut session = ready();
    session.handle(Command::RecordStart, T0).expect("start");
    session.handle(Command::RecordStop, T1).expect("stop in starting");
    assert_eq!(session.recording_state(), RecordingState::Stopping);
    assert_eq!(session.on_recorder(RecorderEvent::Started, T2), Vec::new());
    assert_eq!(session.recording_state(), RecordingState::Stopping);
    session.on_recorder(RecorderEvent::Stopped, T2);
    assert_eq!(session.recording_state(), RecordingState::Idle);
}

#[test]
fn a_failure_is_an_error_state_with_the_error_and_a_session_event() {
    for state in ["starting", "recording", "stopping"] {
        let mut session = ready();
        session.handle(Command::RecordStart, T0).expect("start");
        if state != "starting" {
            session.on_recorder(RecorderEvent::Started, T0);
        }
        if state == "stopping" {
            session.handle(Command::RecordStop, T0).expect("stop");
        }
        session.on_recorder(RecorderEvent::LowDisk(true), T0);
        let effects = session.on_recorder(RecorderEvent::Failed(failure()), T1);
        let payload = session.recording_payload();
        assert_eq!(payload.state, RecordingState::Error, "{state}");
        assert_eq!(payload.error, Some(failure()), "{state}");
        assert!(!payload.low_disk, "{state}");
        assert_eq!(count_session_events(&effects), 1, "{state}");
        // The error can be left by a new start.
        session.handle(Command::RecordStart, T2).expect("start again");
        assert_eq!(session.recording_payload().error, None);
        assert_eq!(session.recording_payload().file, None);
    }
}

#[test]
fn low_disk_is_reported_once_per_change() {
    let mut session = recording();
    assert_eq!(session.on_recorder(RecorderEvent::LowDisk(false), T1), Vec::new());
    let effects = session.on_recorder(RecorderEvent::LowDisk(true), T1);
    assert_eq!(frames(&effects).len(), 1);
    assert!(session.recording_payload().low_disk);
    assert_eq!(session.on_recorder(RecorderEvent::LowDisk(true), T1), Vec::new());
    session.on_recorder(RecorderEvent::LowDisk(false), T1);
    assert!(!session.recording_payload().low_disk);
}

#[test]
fn stream_commands_and_reports_never_touch_the_recording() {
    let mut session = recording();
    let before = session.recording_payload();
    session.handle(Command::Start, T2).expect("stream start");
    session.on_output(OutputEvent::Live, T2);
    session.on_output(OutputEvent::Failed(failure()), T2);
    assert_eq!(session.rtmp_state(), RtmpState::Error);
    session.handle(Command::Resume, T2).expect("resume");
    session.on_output(OutputEvent::Live, T2);
    session.handle(Command::Pause, T2).expect("pause");
    session.handle(Command::Stop, T2).expect("stop the stream");
    session.on_output(OutputEvent::StopFailed(failure()), T2);
    assert_eq!(session.state(), SessionState::Error);
    assert_eq!(session.recording_payload(), before);
}

#[test]
fn recording_commands_never_touch_the_session_or_rtmp() {
    let mut session = ready();
    session.handle(Command::Start, T0).expect("stream");
    session.on_output(OutputEvent::Live, T0);
    let (state, rtmp, rtmp_payload) = (session.state(), session.rtmp_state(), session.rtmp_payload());
    session.handle(Command::RecordStart, T1).expect("record");
    session.on_recorder(RecorderEvent::Started, T1);
    session.handle(Command::RecordStop, T1).expect("stop");
    session.on_recorder(RecorderEvent::Failed(failure()), T1);
    assert_eq!((session.state(), session.rtmp_state()), (state, rtmp));
    assert_eq!(session.rtmp_payload(), rtmp_payload);
}

#[test]
fn a_recording_can_start_while_the_stream_is_stopping() {
    let mut session = ready();
    session.handle(Command::Start, T0).expect("stream");
    session.handle(Command::Stop, T0).expect("stop");
    assert_eq!(session.state(), SessionState::Stopping);
    session.handle(Command::RecordStart, T1).expect("record while stopping");
}

#[test]
fn start_is_refused_without_a_document_and_in_the_wrong_recording_state() {
    let mut session = session();
    assert_eq!(
        session
            .handle(Command::RecordStart, T0)
            .expect_err("nothing loaded")
            .code,
        ErrorCode::InvalidState
    );
    let mut session = recording();
    let before = session.recording_payload();
    assert_eq!(
        session
            .handle(Command::RecordStart, T1)
            .expect_err("already recording")
            .code,
        ErrorCode::InvalidState
    );
    assert_eq!(session.recording_payload(), before);
    session.handle(Command::RecordStop, T1).expect("stop");
    for command in [Command::RecordStart, Command::RecordStop] {
        assert_eq!(
            session.handle(command, T1).expect_err("stopping").code,
            ErrorCode::InvalidState
        );
    }
    session.on_recorder(RecorderEvent::Stopped, T1);
    assert_eq!(
        session.handle(Command::RecordStop, T1).expect_err("idle").code,
        ErrorCode::InvalidState
    );
}

#[test]
fn a_profile_that_cannot_be_recorded_is_refused_with_its_field() {
    let mut session = session();
    session.handle(load_of(1, broken_profile()), T0).expect("loads");
    let error = session.handle(Command::RecordStart, T0).expect_err("bad profile");
    assert_eq!(error.code, ErrorCode::RecordingFailed);
    let details = error.details.expect("details");
    assert_eq!(details["reason"], "profile_invalid");
    assert_eq!(details["field"], "settings.outputProfile.width");
    assert_eq!(session.recording_state(), RecordingState::Idle);
}

#[test]
fn without_a_recorder_recording_commands_are_not_supported() {
    let mut session = Session::new(T0, true);
    session.handle(load_of(1, document()), T0).expect("load");
    for command in [Command::RecordStart, Command::RecordStop] {
        assert_eq!(
            session.handle(command, T0).expect_err("no recorder").code,
            ErrorCode::NotSupported
        );
    }
    assert_eq!(session.recording_state(), RecordingState::Idle);
}

#[test]
fn another_project_is_refused_while_recording_and_the_same_one_is_accepted() {
    for active in ["starting", "recording", "stopping"] {
        let mut session = ready();
        session.handle(Command::RecordStart, T0).expect("start");
        if active != "starting" {
            session.on_recorder(RecorderEvent::Started, T0);
        }
        if active == "stopping" {
            session.handle(Command::RecordStop, T0).expect("stop");
        }
        let payload = session.session_payload();
        let recording = session.recording_payload();
        for command in [load_of(20, foreign()), update_of(10, 11, foreign())] {
            let error = session.handle(command, T1).expect_err("foreign project");
            assert_eq!(error.code, ErrorCode::InvalidState, "{active}");
            assert_eq!(session.session_payload(), payload, "{active}");
            assert_eq!(session.recording_payload(), recording, "{active}");
        }
        session.handle(update_of(10, 11, document()), T1).expect("same project");
        session
            .handle(load_of(12, document()), T1)
            .expect("reload of the same project");
    }
}

#[test]
fn another_project_is_accepted_when_no_recording_is_active() {
    let mut session = ready();
    session.handle(load_of(20, foreign()), T1).expect("nothing records");
    session.handle(Command::RecordStart, T1).expect("start");
    session.on_recorder(RecorderEvent::Failed(failure()), T1);
    session.handle(load_of(21, document()), T1).expect("after an error");
}

#[test]
fn a_change_of_size_or_rate_restarts_the_recording_and_nothing_else_does() {
    for (name, doc, restarts) in [
        ("same", document(), false),
        ("size", resized(), true),
        ("rate", faster(), true),
    ] {
        for active in ["starting", "recording"] {
            let mut session = ready();
            session.handle(Command::RecordStart, T0).expect("start");
            if active == "recording" {
                session.on_recorder(opening(), T0);
                session.on_recorder(RecorderEvent::Started, T0);
            }
            let effects = session.handle(update_of(10, 11, doc.clone()), T1).expect("update");
            let commands = recorder(&effects);
            if restarts {
                let [RecorderCommand::Restart(settings)] = commands.as_slice() else {
                    panic!("{name}/{active}: {commands:?}");
                };
                assert_eq!(
                    (settings.width, settings.height, settings.frame_rate),
                    match name {
                        "size" => (1280, 720, 30.0),
                        _ => (1920, 1080, 60.0),
                    }
                );
                assert_eq!(session.recording_state(), RecordingState::Starting, "{name}/{active}");
                assert_eq!(session.recording_payload().since, T1);
                assert_eq!(
                    session.recording_payload().file,
                    None,
                    "the old file is not the current one"
                );
            } else {
                assert!(commands.is_empty(), "{name}/{active}: {commands:?}");
                assert_eq!(
                    session.recording_state(),
                    if active == "recording" {
                        RecordingState::Recording
                    } else {
                        RecordingState::Starting
                    }
                );
            }
        }
    }
}

#[test]
fn no_restart_while_stopping_idle_or_in_error() {
    let mut session = recording();
    session.handle(Command::RecordStop, T0).expect("stop");
    let effects = session.handle(update_of(10, 11, resized()), T1).expect("update");
    assert!(recorder(&effects).is_empty());
    assert_eq!(session.recording_state(), RecordingState::Stopping);

    let mut idle = ready();
    let effects = idle.handle(update_of(10, 11, resized()), T1).expect("update");
    assert!(recorder(&effects).is_empty());
    assert_eq!(idle.recording_state(), RecordingState::Idle);
}

#[test]
fn a_new_profile_that_cannot_be_recorded_stops_the_recording() {
    let mut session = recording();
    let effects = session
        .handle(update_of(10, 11, broken_profile()), T1)
        .expect("the document is accepted");
    assert_eq!(recorder(&effects), [&RecorderCommand::Stop]);
    assert_eq!(session.recording_state(), RecordingState::Stopping);
}

#[test]
fn a_restart_goes_through_starting_again_and_a_stop_during_it_is_a_stop() {
    let mut session = recording();
    session.handle(update_of(10, 11, resized()), T1).expect("update");
    assert_eq!(session.recording_state(), RecordingState::Starting);
    // A stale report of the old file is ignored by the order of events: Started is for the new one.
    let effects = session
        .handle(Command::RecordStop, T2)
        .expect("stop during the restart");
    assert_eq!(recorder(&effects), [&RecorderCommand::Stop]);
    assert_eq!(session.recording_state(), RecordingState::Stopping);
}

#[test]
fn a_second_tab_reads_the_same_recording_payload() {
    let session = recording();
    let payload = session.recording_payload();
    assert_eq!(payload.state, RecordingState::Recording);
    assert_eq!(payload.folder.as_deref(), Some("/v/MoonBase"));
    assert!(!payload.low_disk);
}

// --- A table over every reachable combination ------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Input {
    Load,
    Update,
    UpdateResized,
    UpdateForeign,
    LoadForeign,
    StreamStart,
    StreamStop,
    StreamLive,
    StreamFailed,
    StreamStopped,
    RecStart,
    RecStop,
    RecOpening,
    RecStarted,
    RecLowDisk,
    RecStopped,
    RecFailed,
}

const INPUTS: [Input; 17] = [
    Input::Load,
    Input::Update,
    Input::UpdateResized,
    Input::UpdateForeign,
    Input::LoadForeign,
    Input::StreamStart,
    Input::StreamStop,
    Input::StreamLive,
    Input::StreamFailed,
    Input::StreamStopped,
    Input::RecStart,
    Input::RecStop,
    Input::RecOpening,
    Input::RecStarted,
    Input::RecLowDisk,
    Input::RecStopped,
    Input::RecFailed,
];

fn apply(session: &mut Session, input: Input) -> Result<Vec<Effect>, ErrorPayload> {
    let revision = session.session_payload().revision.unwrap_or(1);
    match input {
        Input::Load => session.handle(load_of(revision + 1, document()), T1),
        Input::LoadForeign => session.handle(load_of(revision + 1, foreign()), T1),
        Input::Update => session.handle(update_of(revision, revision + 1, document()), T1),
        Input::UpdateResized => session.handle(update_of(revision, revision + 1, resized()), T1),
        Input::UpdateForeign => session.handle(update_of(revision, revision + 1, foreign()), T1),
        Input::StreamStart => session.handle(Command::Start, T1),
        Input::StreamStop => session.handle(Command::Stop, T1),
        Input::StreamLive => Ok(session.on_output(OutputEvent::Live, T1)),
        Input::StreamFailed => Ok(session.on_output(OutputEvent::Failed(failure()), T1)),
        Input::StreamStopped => Ok(session.on_output(OutputEvent::Stopped, T1)),
        Input::RecStart => session.handle(Command::RecordStart, T1),
        Input::RecStop => session.handle(Command::RecordStop, T1),
        Input::RecOpening => Ok(session.on_recorder(opening(), T1)),
        Input::RecStarted => Ok(session.on_recorder(RecorderEvent::Started, T1)),
        Input::RecLowDisk => Ok(session.on_recorder(RecorderEvent::LowDisk(true), T1)),
        Input::RecStopped => Ok(session.on_recorder(RecorderEvent::Stopped, T1)),
        Input::RecFailed => Ok(session.on_recorder(RecorderEvent::Failed(failure()), T1)),
    }
}

fn is_recorder_input(input: Input) -> bool {
    matches!(
        input,
        Input::RecStart
            | Input::RecStop
            | Input::RecOpening
            | Input::RecStarted
            | Input::RecLowDisk
            | Input::RecStopped
            | Input::RecFailed
    )
}

fn is_stream_input(input: Input) -> bool {
    matches!(
        input,
        Input::StreamStart | Input::StreamStop | Input::StreamLive | Input::StreamFailed | Input::StreamStopped
    )
}

/// The recording state after `input`, or `None` when it must not change. `Err` is the code the
/// command must fail with.
fn expected(
    recording: RecordingState,
    session: SessionState,
    loaded: bool,
    input: Input,
) -> Result<Option<RecordingState>, ErrorCode> {
    use RecordingState::{Error, Idle, Recording, Starting, Stopping};
    let active = matches!(recording, Starting | Recording | Stopping);
    Ok(match (input, recording) {
        (Input::RecStart, Idle | Error) => {
            if loaded
                && matches!(
                    session,
                    SessionState::Ready | SessionState::Running | SessionState::Stopping
                )
            {
                Some(Starting)
            } else {
                return Err(ErrorCode::InvalidState);
            }
        }
        (Input::RecStop, Starting | Recording) => Some(Stopping),
        (Input::RecStart | Input::RecStop, _) => return Err(ErrorCode::InvalidState),
        (Input::RecStarted, Starting) => Some(Recording),
        (Input::RecStopped, Stopping) => Some(Idle),
        (Input::RecFailed, Starting | Recording | Stopping) => Some(Error),
        (Input::UpdateForeign | Input::LoadForeign, _) if active && loaded => {
            // The session machine may refuse these for its own reasons first; both are errors.
            return Err(ErrorCode::InvalidState);
        }
        (Input::UpdateResized, Starting | Recording) if loaded => match session {
            SessionState::Ready | SessionState::Running | SessionState::Stopping => Some(Starting),
            _ => None,
        },
        _ => None,
    })
}

#[test]
fn the_recording_machine_is_independent_and_follows_its_table() {
    let key = |session: &Session| {
        (
            session.state(),
            session.rtmp_state(),
            session.recording_state(),
            session.loaded().is_some(),
            session.recording_payload().low_disk,
        )
    };
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([session()]);
    let mut checked = 0;
    while let Some(start) = queue.pop_front() {
        if !seen.insert(key(&start)) {
            continue;
        }
        for input in INPUTS {
            let mut next = start.clone();
            let from = key(&start);
            let result = apply(&mut next, input);
            checked += 1;
            let rec_before = start.recording_payload();
            let rec_expected = expected(from.2, from.0, from.3, input);
            match &result {
                Err(error) => {
                    assert_eq!(next.recording_payload(), rec_before, "{input:?} in {from:?}");
                    assert_eq!(next.state(), start.state(), "{input:?} in {from:?}");
                    assert_eq!(next.rtmp_state(), start.rtmp_state(), "{input:?} in {from:?}");
                    if is_recorder_input(input) {
                        assert_eq!(rec_expected, Err(error.code), "{input:?} in {from:?}");
                    }
                    continue;
                }
                Ok(_) if rec_expected.is_err() && is_recorder_input(input) => {
                    panic!("{input:?} in {from:?} should be refused");
                }
                Ok(_) => {}
            }
            let effects = result.expect("checked");
            let to = next.recording_state();
            if let Ok(Some(want)) = rec_expected {
                assert_eq!(to, want, "{input:?} in {from:?}");
            } else if is_recorder_input(input) {
                assert_eq!(to, from.2, "{input:?} in {from:?} should change nothing");
            }
            if is_recorder_input(input) {
                // The recording never moves the session or RTMP.
                assert_eq!(next.state(), start.state(), "{input:?} in {from:?}");
                assert_eq!(next.rtmp_state(), start.rtmp_state(), "{input:?} in {from:?}");
                assert_eq!(next.rtmp_payload(), start.rtmp_payload(), "{input:?} in {from:?}");
            }
            if is_stream_input(input) {
                // The stream never moves the recording.
                assert_eq!(next.recording_payload(), rec_before, "{input:?} in {from:?}");
                assert!(recorder(&effects).is_empty(), "{input:?} in {from:?}");
            }
            // The end of a recording says the session state again; nothing else does.
            let ended = matches!(to, RecordingState::Idle | RecordingState::Error)
                && matches!(
                    from.2,
                    RecordingState::Starting | RecordingState::Recording | RecordingState::Stopping
                );
            if is_recorder_input(input) {
                assert_eq!(
                    count_session_events(&effects),
                    usize::from(ended),
                    "{input:?} in {from:?}"
                );
            }
            // A recording that is not active holds no error and no low-disk flag.
            let payload = next.recording_payload();
            assert_eq!(
                payload.error.is_some(),
                to == RecordingState::Error,
                "{input:?} in {from:?}"
            );
            if matches!(to, RecordingState::Idle | RecordingState::Error) {
                assert!(!payload.low_disk);
            }
            queue.push_back(next);
        }
    }
    // session {connected, ready, running × rtmp, stopping, error} × recording × low disk, as reached.
    assert!(seen.len() > 40, "{}", seen.len());
    assert_eq!(checked, seen.len() * INPUTS.len());
}
