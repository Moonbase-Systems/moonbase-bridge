use std::thread;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code;

use super::super::portal::fake::{Answer, FakePortal};
use super::super::portal::{PARK, PortalFailure};
use super::super::tokens::{Token, TokenStore};
use super::*;
use crate::{LiveSource, PickTarget, SessionFactory, SessionKey, SourceManager};

mod source;

fn broker() -> (Arc<Broker>, FakePortal, Arc<TokenStore>) {
    let portal = FakePortal::default();
    let tokens = TokenStore::open(None);
    let broker = Broker::new(Box::new(portal.clone()), tokens, PARK);
    let tokens = broker.tokens();
    (broker, portal, tokens)
}

fn remember(tokens: &TokenStore, id: &str) {
    tokens.put(id, Token::new("old"), PickTarget::Display, None);
}

fn code(result: Result<Box<dyn Session>, LiveError>) -> &'static str {
    match result {
        Ok(_) => panic!("opened"),
        Err(error) => error.code,
    }
}

fn wait_until(what: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !what() {
        assert!(Instant::now() < end, "timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

fn failure_of(source: &LiveSource) -> &'static str {
    wait_until(|| matches!(*source.status.borrow(), LiveStatus::Failed(_)));
    match &*source.status.borrow() {
        LiveStatus::Failed(error) => error.code,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_id_from_another_system_says_to_pick_again() {
    let (broker, portal, _) = broker();
    let (sink, _source) = LiveSink::new();
    let id = r"\\?\DISPLAY#GSM5B08#5&1234";
    let Err(error) = open_with(&broker, id, true, &sink) else {
        panic!("opened");
    };
    assert_eq!(error.code, source_error_code::DEVICE_LOST);
    assert!(
        error.message.contains("pick it again on this computer"),
        "{}",
        error.message
    );
    assert_eq!(portal.asked(), []);
}

/// The retry of the manager must not turn into a dialog every two seconds.
#[test]
fn a_source_without_a_token_is_retried_without_asking_the_portal() {
    struct Factory(Arc<Broker>);
    impl SessionFactory for Factory {
        fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            let SessionKey::Display { id, cursor } = key else {
                panic!("{key:?}");
            };
            open_with(&self.0, id, *cursor, &sink)
        }
    }
    let (broker, portal, _) = broker();
    let retry = Duration::from_secs(2);
    let manager = SourceManager::manual(Box::new(Factory(broker)), retry, retry);
    let subscription = manager.acquire(SessionKey::Display {
        id: "portal:unknown".to_owned(),
        cursor: true,
    });
    let start = Instant::now();
    for tries in 0..10 {
        manager.sweep(start + retry * 2 * tries);
    }
    assert_eq!(failure_of(subscription.source()), source_error_code::PERMISSION_DENIED);
    assert_eq!(portal.asked(), []);
}

#[test]
fn open_does_not_wait_for_a_dialog_and_nothing_arrives_after_the_drop() {
    let (broker, portal, tokens) = broker();
    remember(&tokens, "portal:a");
    portal.hold(true);
    let (sink, source) = LiveSink::new();
    let session = open_with(&broker, "portal:a", true, &sink).unwrap();
    assert_eq!(*source.status.borrow(), LiveStatus::Starting);
    wait_until(|| portal.asked().len() == 1);
    drop(session);
    portal.answer(Answer::Fail(PortalFailure::Failed));
    portal.hold(false);
    wait_until(|| Arc::strong_count(&broker) == 1);
    assert_eq!(*source.status.borrow(), LiveStatus::Starting);
}

#[test]
fn a_dialog_answered_after_the_drop_still_stores_the_token() {
    let (broker, portal, tokens) = broker();
    remember(&tokens, "portal:a");
    portal.hold(true);
    let (sink, _source) = LiveSink::new();
    let session = open_with(&broker, "portal:a", true, &sink).unwrap();
    wait_until(|| portal.asked().len() == 1);
    drop(session);
    portal.hold(false);
    wait_until(|| Arc::strong_count(&broker) == 1);
    assert_eq!(tokens.get("portal:a").unwrap().token.reveal(), "token-1");
    assert_eq!(portal.open_sessions(), 0);
}

#[test]
fn a_cancelled_restore_fails_the_source_and_the_next_open_asks_nothing() {
    let (broker, portal, tokens) = broker();
    remember(&tokens, "portal:a");
    portal.answer(Answer::Fail(PortalFailure::Cancelled));
    let (sink, source) = LiveSink::new();
    let session = open_with(&broker, "portal:a", true, &sink).unwrap();
    assert_eq!(failure_of(&source), source_error_code::PERMISSION_DENIED);
    drop(session);
    assert_eq!(
        code(open_with(&broker, "portal:a", true, &sink)),
        source_error_code::PERMISSION_DENIED
    );
    assert_eq!(portal.asked().len(), 1);
}
