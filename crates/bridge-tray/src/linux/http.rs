//! `Fetch` on `ureq` with rustls and the certificates of the system. Only the update check uses
//! it: Bridge never downloads an update on Linux. Proxies come from the usual variables.

use std::io::{self, Read as _, Write};
use std::sync::Arc;
use std::time::Duration;

use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::api::{Fetch, FetchError, Head, Request};

/// Size of one read from the network.
const CHUNK: usize = 64 * 1024;

/// The client.
#[derive(Debug)]
pub struct LinuxFetch {
    agent: ureq::Agent,
}

impl LinuxFetch {
    /// 20 s to connect and for the headers, 60 s for the body. Redirects are not followed: the
    /// caller checks every address.
    #[expect(
        deprecated,
        reason = "the post-quantum exchange of the default provider is not needed"
    )]
    pub fn new() -> Self {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        let config = ureq::Agent::config_builder()
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .tls_config(tls)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_recv_body(Some(Duration::from_secs(60)))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Default for LinuxFetch {
    fn default() -> Self {
        Self::new()
    }
}

fn map(error: ureq::Error) -> FetchError {
    match error {
        ureq::Error::Timeout(_) => FetchError::Timeout,
        ureq::Error::Io(error) if error.kind() == io::ErrorKind::TimedOut => FetchError::Timeout,
        other => FetchError::Network(other.to_string()),
    }
}

impl Fetch for LinuxFetch {
    fn get(
        &self,
        req: &Request<'_>,
        body: &mut dyn Write,
        limit: u64,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Head, FetchError> {
        let mut request = self.agent.get(req.url);
        for (name, value) in req.headers {
            request = request.header(*name, value);
        }
        let mut response = request.call().map_err(map)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.trim().to_owned())
        };
        let head = Head {
            status: response.status().as_u16(),
            location: header("location"),
            etag: header("etag"),
            content_length: response.body().content_length(),
            rate_limit_remaining: header("x-ratelimit-remaining").and_then(|v| v.parse().ok()),
            rate_limit_reset: header("x-ratelimit-reset").and_then(|v| v.parse().ok()),
        };
        if !(200..300).contains(&head.status) {
            return Ok(head);
        }
        if head.content_length.is_some_and(|length| length > limit) {
            return Err(FetchError::TooLarge);
        }
        let mut reader = response.body_mut().as_reader();
        let mut chunk = vec![0_u8; CHUNK];
        let mut total = 0_u64;
        loop {
            let count = match reader.read(&mut chunk) {
                Ok(0) => return Ok(head),
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(FetchError::Network(error.to_string())),
            };
            total += count as u64;
            if total > limit {
                return Err(FetchError::TooLarge);
            }
            body.write_all(&chunk[..count])?;
            progress(total);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;

    use super::*;
    use crate::fetch::get_following;
    use crate::release::AllowList;
    use crate::update::UpdateError;

    /// Answers one request per connection with `replies`, in order.
    fn serve(replies: Vec<&'static str>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut lines = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while lines.read_line(&mut line).expect("read") > 2 {
                    line.clear();
                }
                stream.write_all(reply.as_bytes()).expect("reply");
            }
        });
        port
    }

    fn get(port: u16, allow: &AllowList, limit: u64) -> Result<(Head, Vec<u8>), UpdateError> {
        let mut body = Vec::new();
        let url = format!("http://127.0.0.1:{port}/a");
        let head = get_following(&LinuxFetch::new(), allow, &url, &[], &mut body, limit, &mut |_| {})?;
        Ok((head, body))
    }

    #[test]
    fn a_redirect_is_returned_and_followed_only_inside_the_list() {
        let port = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: /b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        ]);
        let allow = AllowList::with_loopback(&[port]);
        assert_eq!(get(port, &allow, 10).expect("followed").1, b"ok");
        let port = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: http://example.com/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ]);
        let error = get(port, &AllowList::with_loopback(&[port]), 10).expect_err("not allowed");
        assert!(matches!(error, UpdateError::NotAllowed(_)), "{error}");
    }

    #[test]
    fn the_limit_and_the_rate_limit_are_reported() {
        let port = serve(vec!["HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nfar too long"]);
        assert!(get(port, &AllowList::with_loopback(&[port]), 3).is_err());
        let port = serve(vec![
            "HTTP/1.1 403 Forbidden\r\nx-ratelimit-remaining: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ]);
        let error = get(port, &AllowList::with_loopback(&[port]), 10).expect_err("limited");
        assert!(matches!(error, UpdateError::RateLimited(_)), "{error}");
    }
}
