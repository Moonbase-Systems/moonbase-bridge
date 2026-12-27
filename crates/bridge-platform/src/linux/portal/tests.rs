use std::thread;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code;

use super::fake::{Answer, FakePortal};
use super::*;

fn broker(park: Duration) -> (Arc<Broker>, FakePortal) {
    let portal = FakePortal::default();
    let broker = Broker::new(Box::new(portal.clone()), TokenStore::open(None), park);
    (broker, portal)
}

fn token(broker: &Broker, id: &str) -> Option<String> {
    broker.tokens.get(id).map(|entry| entry.token.reveal().to_owned())
}

fn connect(broker: &Broker, id: &str, cursor: bool) -> Result<Connection, LiveError> {
    broker.connect(id, cursor, &|| false)
}

fn refused(broker: &Broker, id: &str) -> &'static str {
    match connect(broker, id, true) {
        Ok(_) => panic!("connected"),
        Err(error) => error.code,
    }
}

fn wait_until(what: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !what() {
        assert!(Instant::now() < end, "timed out");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_pick_gives_a_portal_id_and_stores_the_token() {
    let (broker, portal) = broker(PARK);
    let picked = broker.pick(PickTarget::Window).unwrap();
    let hex = picked.id.strip_prefix(PORTAL_ID_PREFIX).unwrap();
    assert!(hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()), "{hex}");
    assert_eq!(
        (picked.target, picked.width, picked.height),
        (PickTarget::Window, Some(1280), Some(720))
    );
    assert_eq!(token(&broker, &picked.id).as_deref(), Some("token-1"));
    assert_eq!(portal.asked(), [(PickTarget::Window, true, None)]);
    let again = broker.pick(PickTarget::Display).unwrap();
    assert_ne!(again.id, picked.id);
}

/// The dialog of Hyprland offers screens and windows whatever was asked for.
#[test]
fn a_pick_says_what_was_picked_and_not_what_was_asked_for() {
    let (broker, portal) = broker(PARK);
    portal.answer(Answer::StartWith(PickTarget::Display));
    let picked = broker.pick(PickTarget::Window).unwrap();
    assert_eq!(picked.target, PickTarget::Display);
    assert_eq!(broker.tokens().get(&picked.id).unwrap().target(), PickTarget::Display);
}

#[test]
fn without_a_token_the_portal_is_not_asked() {
    let (broker, portal) = broker(PARK);
    for _ in 0..5 {
        assert!(!broker.can_connect("portal:unknown", true));
        assert_eq!(refused(&broker, "portal:unknown"), source_error_code::PERMISSION_DENIED);
    }
    assert_eq!(portal.asked(), []);
}

#[test]
fn a_cancelled_restore_deletes_the_token_and_asks_no_more() {
    for failure in [PortalFailure::Cancelled, PortalFailure::Denied] {
        let (broker, portal) = broker(PARK);
        broker
            .tokens
            .put("portal:a", Token::new("old"), PickTarget::Display, None);
        portal.answer(Answer::Fail(failure));
        assert_eq!(refused(&broker, "portal:a"), source_error_code::PERMISSION_DENIED);
        assert_eq!(token(&broker, "portal:a"), None);
        assert_eq!(refused(&broker, "portal:a"), source_error_code::PERMISSION_DENIED);
        assert_eq!(portal.asked().len(), 1);
    }
}

#[test]
fn a_portal_that_fails_keeps_the_token() {
    let (broker, portal) = broker(PARK);
    broker
        .tokens
        .put("portal:a", Token::new("old"), PickTarget::Display, None);
    for (failure, code) in [
        (PortalFailure::Failed, source_error_code::DEVICE_LOST),
        (PortalFailure::Unsupported, source_error_code::UNSUPPORTED),
    ] {
        portal.answer(Answer::Fail(failure));
        assert_eq!(refused(&broker, "portal:a"), code);
    }
    assert_eq!(token(&broker, "portal:a").as_deref(), Some("old"));
}

#[test]
fn every_start_uses_the_newest_token_and_stores_the_next() {
    let (broker, portal) = broker(PARK);
    broker
        .tokens
        .put("portal:a", Token::new("old"), PickTarget::Window, None);
    for expected in ["token-1", "token-2"] {
        drop(connect(&broker, "portal:a", true).unwrap());
        assert_eq!(token(&broker, "portal:a").as_deref(), Some(expected));
    }
    let used: Vec<_> = portal.asked().into_iter().map(|asked| asked.2.unwrap()).collect();
    assert_eq!(used, ["old", "token-1"]);
    assert_eq!(portal.asked()[0].0, PickTarget::Window);
}

#[test]
fn a_start_without_a_stream_still_stores_its_token() {
    let (broker, portal) = broker(PARK);
    broker
        .tokens
        .put("portal:a", Token::new("old"), PickTarget::Display, None);
    portal.answer(Answer::NoStream);
    assert_eq!(refused(&broker, "portal:a"), source_error_code::DEVICE_LOST);
    assert_eq!(token(&broker, "portal:a").as_deref(), Some("token-1"));
    assert_eq!(portal.open_sessions(), 0);
}

#[test]
fn a_spent_token_without_a_successor_is_deleted() {
    let (broker, portal) = broker(PARK);
    broker
        .tokens
        .put("portal:a", Token::new("old"), PickTarget::Display, None);
    portal.answer(Answer::StartWithoutToken);
    assert!(connect(&broker, "portal:a", true).is_ok());
    assert_eq!(token(&broker, "portal:a"), None);
}

#[test]
fn the_two_cursor_settings_take_the_token_in_turn() {
    let (broker, portal) = broker(PARK);
    broker
        .tokens
        .put("portal:a", Token::new("old"), PickTarget::Display, None);
    portal.hold(true);
    let threads: Vec<_> = [true, false]
        .into_iter()
        .map(|cursor| {
            let broker = Arc::clone(&broker);
            thread::spawn(move || drop(connect(&broker, "portal:a", cursor).unwrap()))
        })
        .collect();
    wait_until(|| portal.asked().len() == 1);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(portal.asked().len(), 1, "the second waits for the first");
    portal.hold(false);
    for thread in threads {
        thread.join().unwrap();
    }
    let used: Vec<_> = portal.asked().into_iter().map(|asked| asked.2.unwrap()).collect();
    assert_eq!(used, ["old", "token-1"]);
}

#[test]
fn a_second_pick_is_busy_until_the_first_is_answered() {
    let (broker, portal) = broker(PARK);
    portal.hold(true);
    let first = {
        let broker = Arc::clone(&broker);
        thread::spawn(move || broker.pick(PickTarget::Display))
    };
    wait_until(|| portal.asked().len() == 1);
    assert_eq!(broker.pick(PickTarget::Window), Err(PickError::Busy));
    portal.hold(false);
    assert!(first.join().unwrap().is_ok());
    assert!(broker.pick(PickTarget::Window).is_ok());
}

#[test]
fn a_cancelled_or_failed_pick_stores_nothing() {
    let (broker, portal) = broker(PARK);
    portal.answer(Answer::Fail(PortalFailure::Cancelled));
    assert_eq!(broker.pick(PickTarget::Display), Err(PickError::Cancelled));
    portal.answer(Answer::NoStream);
    let Err(PickError::Failed(error)) = broker.pick(PickTarget::Display) else {
        panic!("picked");
    };
    assert_eq!(error.code, source_error_code::DEVICE_LOST);
    assert_eq!(portal.open_sessions(), 0);
    // The next pick is not busy.
    assert!(broker.pick(PickTarget::Display).is_ok());
}

#[test]
fn the_session_of_a_pick_is_used_once_without_a_second_start() {
    let (broker, portal) = broker(PARK);
    let id = broker.pick(PickTarget::Display).unwrap().id;
    assert!(broker.can_connect(&id, true));
    let first = connect(&broker, &id, true).unwrap();
    assert_eq!(portal.asked().len(), 1);
    drop(connect(&broker, &id, true).unwrap());
    assert_eq!(portal.asked().len(), 2);
    drop(first);
    assert_eq!(portal.open_sessions(), 0);
}

#[test]
fn another_cursor_setting_leaves_the_picked_session_waiting() {
    let (broker, portal) = broker(PARK);
    let id = broker.pick(PickTarget::Display).unwrap().id;
    drop(connect(&broker, &id, false).unwrap());
    assert_eq!(
        portal.asked()[1],
        (PickTarget::Display, false, Some("token-1".to_owned()))
    );
    drop(connect(&broker, &id, true).unwrap());
    assert_eq!(portal.asked().len(), 2);
}

/// A broker with a screen picked before, on a portal that ignores the cursor setting of a restore.
fn keeping_cursor() -> (Arc<Broker>, FakePortal) {
    let (broker, portal) = broker(PARK);
    portal.keep_cursor();
    broker
        .tokens
        .put("portal:a", Token::new("shown"), PickTarget::Display, None);
    (broker, portal)
}

fn asked(cursor: bool, token: Option<&str>) -> (PickTarget, bool, Option<String>) {
    (PickTarget::Display, cursor, token.map(str::to_owned))
}

#[test]
fn a_portal_that_keeps_the_cursor_has_a_token_for_each_setting() {
    let (broker, portal) = keeping_cursor();
    for cursor in [false, false, true, false] {
        drop(connect(&broker, "portal:a", cursor).unwrap());
    }
    assert_eq!(
        portal.asked(),
        [
            asked(false, None),
            asked(false, Some("token-1")),
            asked(true, Some("shown")),
            asked(false, Some("token-2")),
        ],
        "one dialog, then each setting restores its own"
    );
}

#[test]
fn without_the_picture_without_a_cursor_the_one_with_it_is_used_and_nobody_is_asked_again() {
    for answer in [
        Answer::Fail(PortalFailure::Cancelled),
        Answer::Fail(PortalFailure::Failed),
        Answer::NoStream,
    ] {
        let (broker, portal) = keeping_cursor();
        let no_stream = matches!(answer, Answer::NoStream);
        portal.answer(answer);
        drop(connect(&broker, "portal:a", false).unwrap());
        assert_eq!(portal.asked()[..2], [asked(false, None), asked(false, Some("shown"))]);
        drop(connect(&broker, "portal:a", false).unwrap());
        let dialogs = portal.asked().iter().filter(|asked| asked.2.is_none()).count();
        assert_eq!(dialogs, 1);
        assert_eq!(broker.tokens.get(&hidden_key("portal:a")).is_some(), no_stream);
    }
}

#[test]
fn a_dialog_without_a_token_is_not_shown_at_every_start() {
    let (broker, portal) = keeping_cursor();
    portal.answer(Answer::StartWithoutToken);
    for _ in 0..3 {
        drop(connect(&broker, "portal:a", false).unwrap());
    }
    let dialogs = portal.asked().iter().filter(|asked| asked.2.is_none()).count();
    assert_eq!((dialogs, portal.asked().len()), (1, 3));
}

#[test]
fn a_stopped_share_without_the_cursor_deletes_both_tokens() {
    let (broker, portal) = keeping_cursor();
    let connection = connect(&broker, "portal:a", false).unwrap();
    portal.stop_sharing(0);
    drop(connection);
    assert_eq!(token(&broker, "portal:a"), None);
    assert_eq!(token(&broker, &hidden_key("portal:a")), None);
    assert!(connect(&broker, "portal:a", false).is_err());
    assert_eq!(portal.asked().len(), 1);
}

#[test]
fn a_portal_without_tokens_still_serves_the_pick() {
    let (broker, portal) = broker(PARK);
    portal.answer(Answer::StartWithoutToken);
    let id = broker.pick(PickTarget::Display).unwrap().id;
    assert!(broker.can_connect(&id, true));
    drop(connect(&broker, &id, true).unwrap());
    assert_eq!(refused(&broker, &id), source_error_code::PERMISSION_DENIED);
    assert_eq!(portal.asked().len(), 1);
}

#[test]
fn an_unused_picked_session_is_closed() {
    let (broker, portal) = broker(Duration::from_millis(100));
    let id = broker.pick(PickTarget::Display).unwrap().id;
    assert_eq!(portal.open_sessions(), 1);
    wait_until(|| portal.open_sessions() == 0);
    // The token restores it.
    drop(connect(&broker, &id, true).unwrap());
    assert_eq!(portal.asked().len(), 2);
}

#[test]
fn a_stopped_share_deletes_the_token_of_a_waiting_session_too() {
    let (broker, portal) = broker(PARK);
    let id = broker.pick(PickTarget::Display).unwrap().id;
    portal.stop_sharing(0);
    assert_eq!(token(&broker, &id), None);
    assert!(!broker.can_connect(&id, true));
    assert_eq!(refused(&broker, &id), source_error_code::PERMISSION_DENIED);
    assert_eq!(portal.asked().len(), 1);
}

#[test]
fn a_listener_added_after_the_close_still_runs() {
    let closed = Closed::default();
    assert!(!closed.wait(Duration::from_millis(1)));
    closed.fire();
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    closed.on_fire(move || flag.store(true, Ordering::SeqCst));
    assert!(ran.load(Ordering::SeqCst));
    assert!(closed.wait(Duration::ZERO));
}
