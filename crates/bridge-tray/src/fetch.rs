//! Redirects by hand, with the allow-list checked on every hop.

use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::api::{Fetch, FetchError, Head, Request};
use crate::release::{AllowList, parse_url};
use crate::update::UpdateError;

/// Most redirects followed.
pub const MAX_REDIRECTS: usize = 5;

const MIN_RETRY_SECS: u64 = 60 * 60;
const MAX_RETRY_SECS: u64 = 24 * 60 * 60;

fn map_error(err: FetchError) -> UpdateError {
    match err {
        FetchError::Network(text) => UpdateError::Network(text),
        FetchError::Timeout => UpdateError::Network("timed out".to_owned()),
        FetchError::TooLarge => UpdateError::BadResponse("response too large".to_owned()),
        FetchError::Io(err) => UpdateError::Io(err.to_string()),
    }
}

/// Resolves a `Location` against the URL that returned it: absolute URLs and absolute paths
/// only; anything else is refused.
fn resolve(base: &str, location: &str) -> Result<String, UpdateError> {
    if location.starts_with("//") {
        return Err(UpdateError::NotAllowed("scheme-relative redirect".to_owned()));
    }
    if location.starts_with("https://") || location.starts_with("http://") {
        return Ok(location.to_owned());
    }
    if location.starts_with('/') {
        let parts = parse_url(base).ok_or_else(|| UpdateError::NotAllowed(base.to_owned()))?;
        return Ok(format!("{}{location}", parts.origin));
    }
    Err(UpdateError::NotAllowed("relative redirect".to_owned()))
}

fn rate_limit_delay(head: &Head) -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let wait = head.rate_limit_reset.map_or(0, |reset| reset.saturating_sub(now));
    Duration::from_secs(wait.clamp(MIN_RETRY_SECS, MAX_RETRY_SECS))
}

/// GETs `url`, follows at most [`MAX_REDIRECTS`] allowed redirects, writes the final body to
/// `sink` and returns the last head.
///
/// Every URL, the first and each redirect target, must pass `allow`. A 403 or 429 with
/// `x-ratelimit-remaining: 0` is [`UpdateError::RateLimited`]; any other non-2xx status is an
/// error.
pub fn get_following(
    fetch: &dyn Fetch,
    allow: &AllowList,
    url: &str,
    headers: &[(&str, String)],
    sink: &mut dyn Write,
    limit: u64,
    progress: &mut dyn FnMut(u64),
) -> Result<Head, UpdateError> {
    let mut current = url.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        if !allow.allows(&current) {
            return Err(UpdateError::NotAllowed(current));
        }
        let request = Request { url: &current, headers };
        let head = fetch.get(&request, sink, limit, progress).map_err(map_error)?;
        match head.status {
            200..=299 => return Ok(head),
            301 | 302 | 303 | 307 | 308 => {
                if hop == MAX_REDIRECTS {
                    return Err(UpdateError::NotAllowed("too many redirects".to_owned()));
                }
                let location = head
                    .location
                    .as_deref()
                    .ok_or_else(|| UpdateError::BadResponse("redirect without location".to_owned()))?;
                current = resolve(&current, location)?;
            }
            403 | 429 if head.rate_limit_remaining == Some(0) => {
                return Err(UpdateError::RateLimited(rate_limit_delay(&head)));
            }
            404 => return Err(UpdateError::BadResponse("not found (404)".to_owned())),
            status => return Err(UpdateError::BadResponse(format!("status {status}"))),
        }
    }
    Err(UpdateError::NotAllowed("too many redirects".to_owned()))
}

/// A scripted [`Fetch`] for the tests of this crate.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::{HashMap, VecDeque};
    use std::io::Write;
    use std::sync::Mutex;

    use crate::api::{Fetch, FetchError, Head, Request};

    /// One answer.
    #[derive(Debug, Clone)]
    pub(crate) enum Reply {
        Ok { head: Head, body: Vec<u8> },
        Network,
        Timeout,
    }

    impl Reply {
        pub(crate) fn status(status: u16, body: &[u8]) -> Self {
            Self::Ok {
                head: Head {
                    status,
                    ..Head::default()
                },
                body: body.to_vec(),
            }
        }

        pub(crate) fn redirect(status: u16, to: &str) -> Self {
            Self::Ok {
                head: Head {
                    status,
                    location: Some(to.to_owned()),
                    ..Head::default()
                },
                body: Vec::new(),
            }
        }
    }

    /// One request seen: URL and headers.
    pub(crate) type Logged = (String, Vec<(String, String)>);

    /// Answers by URL; the last reply of a URL repeats.
    #[derive(Debug, Default)]
    pub(crate) struct FakeFetch {
        routes: Mutex<HashMap<String, VecDeque<Reply>>>,
        /// URLs asked, with their headers.
        pub(crate) log: Mutex<Vec<Logged>>,
    }

    impl FakeFetch {
        pub(crate) fn route(self, url: &str, reply: Reply) -> Self {
            self.routes
                .lock()
                .expect("lock")
                .entry(url.to_owned())
                .or_default()
                .push_back(reply);
            self
        }

        pub(crate) fn urls(&self) -> Vec<String> {
            self.log.lock().expect("lock").iter().map(|(u, _)| u.clone()).collect()
        }
    }

    impl Fetch for FakeFetch {
        fn get(
            &self,
            req: &Request<'_>,
            body: &mut dyn Write,
            limit: u64,
            progress: &mut dyn FnMut(u64),
        ) -> Result<Head, FetchError> {
            self.log.lock().expect("lock").push((
                req.url.to_owned(),
                req.headers.iter().map(|(n, v)| ((*n).to_owned(), v.clone())).collect(),
            ));
            let reply = {
                let mut routes = self.routes.lock().expect("lock");
                let queue = routes
                    .get_mut(req.url)
                    .ok_or_else(|| FetchError::Network(format!("no route to {}", req.url)))?;
                if queue.len() > 1 {
                    queue.pop_front().expect("non-empty")
                } else {
                    queue.front().cloned().expect("non-empty")
                }
            };
            match reply {
                Reply::Network => Err(FetchError::Network("offline".to_owned())),
                Reply::Timeout => Err(FetchError::Timeout),
                Reply::Ok { head, body: data } => {
                    if (200..300).contains(&head.status) {
                        if data.len() as u64 > limit {
                            return Err(FetchError::TooLarge);
                        }
                        let mut done = 0_u64;
                        for chunk in data.chunks(1000) {
                            body.write_all(chunk)?;
                            done += chunk.len() as u64;
                            progress(done);
                        }
                    }
                    Ok(head)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeFetch, Reply};
    use super::*;

    const START: &str = "https://github.com/Moonbase-Systems/moonbase-bridge/releases/download/v1/a.exe";
    const CDN: &str = "https://release-assets.githubusercontent.com/x/1?sig=abc";

    fn run(fetch: &FakeFetch, allow: &AllowList, url: &str) -> Result<(Head, Vec<u8>), UpdateError> {
        let mut sink = Vec::new();
        let head = get_following(fetch, allow, url, &[], &mut sink, 1000, &mut |_| {})?;
        Ok((head, sink))
    }

    #[test]
    fn follows_allowed_redirects() {
        let fetch = FakeFetch::default()
            .route(START, Reply::redirect(302, CDN))
            .route(CDN, Reply::status(200, b"data"));
        let (head, body) = run(&fetch, &AllowList::github(), START).expect("ok");
        assert_eq!(head.status, 200);
        assert_eq!(body, b"data");
        assert_eq!(fetch.urls(), [START, CDN]);
    }

    #[test]
    fn follows_absolute_path_redirects_on_the_same_origin() {
        let to = "/Moonbase-Systems/moonbase-bridge/releases/download/v1/b.exe";
        let fetch = FakeFetch::default()
            .route(START, Reply::redirect(301, to))
            .route(&format!("https://github.com{to}"), Reply::status(200, b"b"));
        let (_, body) = run(&fetch, &AllowList::github(), START).expect("ok");
        assert_eq!(body, b"b");
    }

    #[test]
    fn refuses_bad_redirect_targets() {
        for target in [
            "http://release-assets.githubusercontent.com/x",
            "https://evil.example/x",
            "https://user@release-assets.githubusercontent.com/x",
            "https://release-assets.githubusercontent.com:444/x",
            "https://github.com/Other/repo/releases/download/v1/a.exe",
            "//evil.example/x",
            "relative/path",
            "/other/path",
        ] {
            let fetch = FakeFetch::default()
                .route(START, Reply::redirect(302, target))
                .route(target, Reply::status(200, b"data"));
            let err = run(&fetch, &AllowList::github(), START).expect_err(target);
            assert!(matches!(err, UpdateError::NotAllowed(_)), "{target}: {err:?}");
            assert_eq!(fetch.urls(), [START], "{target}: nothing fetched from the bad hop");
        }
    }

    #[test]
    fn first_url_is_checked_too() {
        let fetch = FakeFetch::default();
        let err = run(&fetch, &AllowList::github(), "https://evil.example/").expect_err("refused");
        assert!(matches!(err, UpdateError::NotAllowed(_)));
        assert!(fetch.urls().is_empty());
    }

    #[test]
    fn at_most_five_redirects() {
        let hop = |n: usize| format!("https://release-assets.githubusercontent.com/{n}");
        let mut fetch = FakeFetch::default().route(START, Reply::redirect(302, &hop(1)));
        for n in 1..=5 {
            fetch = fetch.route(&hop(n), Reply::redirect(302, &hop(n + 1)));
        }
        fetch = fetch.route(&hop(6), Reply::status(200, b"x"));
        let err = run(&fetch, &AllowList::github(), START).expect_err("six redirects");
        assert_eq!(err, UpdateError::NotAllowed("too many redirects".to_owned()));
        assert_eq!(fetch.urls().len(), 6);

        // Exactly five redirects is fine.
        let mut fetch = FakeFetch::default().route(START, Reply::redirect(302, &hop(1)));
        for n in 1..5 {
            fetch = fetch.route(&hop(n), Reply::redirect(302, &hop(n + 1)));
        }
        fetch = fetch.route(&hop(5), Reply::status(200, b"x"));
        assert!(run(&fetch, &AllowList::github(), START).is_ok());
    }

    #[test]
    fn redirect_loop_ends() {
        let fetch = FakeFetch::default().route(CDN, Reply::redirect(302, CDN));
        assert!(run(&fetch, &AllowList::github(), CDN).is_err());
    }

    #[test]
    fn redirect_without_location_is_an_error() {
        let fetch = FakeFetch::default().route(START, Reply::status(302, b""));
        assert!(matches!(
            run(&fetch, &AllowList::github(), START),
            Err(UpdateError::BadResponse(_))
        ));
    }

    #[test]
    fn rate_limit_waits_at_least_an_hour() {
        let head = Head {
            status: 403,
            rate_limit_remaining: Some(0),
            rate_limit_reset: Some(1),
            ..Head::default()
        };
        let fetch = FakeFetch::default().route(
            START,
            Reply::Ok {
                head: head.clone(),
                body: vec![],
            },
        );
        let err = run(&fetch, &AllowList::github(), START).expect_err("limited");
        assert_eq!(err, UpdateError::RateLimited(Duration::from_secs(3600)));

        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs();
        let later = Head {
            status: 429,
            rate_limit_reset: Some(now + 2 * 3600),
            ..head.clone()
        };
        let fetch = FakeFetch::default().route(
            START,
            Reply::Ok {
                head: later,
                body: vec![],
            },
        );
        let Err(UpdateError::RateLimited(wait)) = run(&fetch, &AllowList::github(), START) else {
            panic!("not limited");
        };
        assert!(wait > Duration::from_mins(119) && wait <= Duration::from_hours(2));

        let far = Head {
            rate_limit_reset: Some(now + 90 * 24 * 3600),
            ..head
        };
        let fetch = FakeFetch::default().route(
            START,
            Reply::Ok {
                head: far,
                body: vec![],
            },
        );
        let err = run(&fetch, &AllowList::github(), START).expect_err("limited");
        assert_eq!(err, UpdateError::RateLimited(Duration::from_hours(24)));
    }

    #[test]
    fn forbidden_with_quota_left_is_a_plain_error() {
        let head = Head {
            status: 403,
            rate_limit_remaining: Some(7),
            ..Head::default()
        };
        let fetch = FakeFetch::default().route(START, Reply::Ok { head, body: vec![] });
        assert!(matches!(
            run(&fetch, &AllowList::github(), START),
            Err(UpdateError::BadResponse(_))
        ));
    }

    #[test]
    fn not_found_and_server_errors() {
        let fetch = FakeFetch::default().route(START, Reply::status(404, b""));
        assert_eq!(
            run(&fetch, &AllowList::github(), START).expect_err("404"),
            UpdateError::BadResponse("not found (404)".to_owned())
        );
        let fetch = FakeFetch::default().route(START, Reply::status(503, b""));
        assert!(matches!(
            run(&fetch, &AllowList::github(), START),
            Err(UpdateError::BadResponse(_))
        ));
    }

    #[test]
    fn transport_errors_are_mapped() {
        let fetch = FakeFetch::default().route(START, Reply::Network);
        assert!(matches!(
            run(&fetch, &AllowList::github(), START),
            Err(UpdateError::Network(_))
        ));
        let fetch = FakeFetch::default().route(START, Reply::Timeout);
        assert!(matches!(
            run(&fetch, &AllowList::github(), START),
            Err(UpdateError::Network(_))
        ));
        let fetch = FakeFetch::default().route(START, Reply::status(200, &[0; 2000]));
        assert!(matches!(
            run(&fetch, &AllowList::github(), START),
            Err(UpdateError::BadResponse(_))
        ));
    }

    #[test]
    fn loopback_hops_work_for_tests() {
        let url = "http://127.0.0.1:5000/a";
        let fetch = FakeFetch::default().route(url, Reply::status(200, b"ok"));
        assert!(run(&fetch, &AllowList::with_loopback(&[5000]), url).is_ok());
        assert!(run(&fetch, &AllowList::github(), url).is_err());
    }
}
