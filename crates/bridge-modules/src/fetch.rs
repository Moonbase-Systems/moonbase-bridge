//! Downloading one pinned address over HTTPS.

use std::io;

use crate::catalog::ALLOWED_HOSTS;

/// Why a download failed.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// Not `https`, or a host that is not on the list.
    #[error("refused address {0}")]
    Refused(String),
    /// The server did not answer, answered with an error, or the connection broke.
    #[error("network: {0}")]
    Network(String),
    /// The body is longer than the pinned size.
    #[error("the body is longer than {0} bytes")]
    TooLong(u64),
    /// The sink could not take the bytes.
    #[error("write: {0}")]
    Write(#[from] io::Error),
}

/// Downloads one URL into `sink`, at most `max_bytes`. Tests inject a fake.
pub trait Fetcher: Send + Sync {
    /// Calls `sink` with every chunk of the body, in order.
    fn fetch(&self, url: &str, max_bytes: u64, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>)
    -> Result<(), FetchError>;
}

/// `https://` and a host from [`ALLOWED_HOSTS`], with no user info and no port other than 443.
pub fn allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = match authority.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return false,
        None => authority,
    };
    ALLOWED_HOSTS.contains(&host)
}

#[cfg(target_arch = "x86_64")]
pub use https::HttpsFetcher;

#[cfg(target_arch = "x86_64")]
mod https {
    use std::io::{self, Read};
    use std::sync::Arc;
    use std::time::Duration;

    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

    use super::{FetchError, Fetcher, allowed};

    const CHUNK: usize = 64 * 1024;

    /// The real fetcher: `ureq` over rustls with `ring` and the certificates of the system.
    #[derive(Debug)]
    pub struct HttpsFetcher {
        agent: ureq::Agent,
    }

    impl HttpsFetcher {
        /// Builds the client. `bridge_version` goes into the `User-Agent`, nothing else about
        /// the user does.
        #[allow(deprecated)] // The post-quantum key exchange rustls now prefers is not needed to fetch pinned files.
        pub fn new(bridge_version: &str) -> Self {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            // The process may already have a provider; then this fails and that is fine.
            let _ = rustls::crypto::ring::default_provider().install_default();
            let tls = TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(RootCerts::PlatformVerifier)
                .unversioned_rustls_crypto_provider(provider)
                .build();
            let config = ureq::Agent::config_builder()
                .https_only(true)
                .max_redirects(5)
                .tls_config(tls)
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_recv_response(Some(Duration::from_secs(30)))
                // The browser engine is 340 MB: 760 kbit/s are enough.
                .timeout_global(Some(Duration::from_hours(1)))
                .user_agent(format!("moonbase-bridge/{bridge_version}"))
                .build();
            Self {
                agent: ureq::Agent::new_with_config(config),
            }
        }
    }

    impl Fetcher for HttpsFetcher {
        fn fetch(
            &self,
            url: &str,
            max_bytes: u64,
            sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
        ) -> Result<(), FetchError> {
            if !allowed(url) {
                return Err(FetchError::Refused(url.to_owned()));
            }
            let mut response = self
                .agent
                .get(url)
                .call()
                .map_err(|e| FetchError::Network(e.to_string()))?;
            let mut reader = response.body_mut().as_reader();
            let mut buffer = vec![0_u8; CHUNK];
            let mut total = 0_u64;
            loop {
                let read = reader
                    .read(&mut buffer)
                    .map_err(|e| FetchError::Network(e.to_string()))?;
                if read == 0 {
                    return Ok(());
                }
                total += read as u64;
                if total > max_bytes {
                    return Err(FetchError::TooLong(max_bytes));
                }
                sink(&buffer[..read])?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Platform, packages};

    #[test]
    fn only_https_on_the_listed_hosts_is_allowed() {
        assert!(!allowed("http://github.com/x"));
        assert!(!allowed("https://example.com/x"));
        assert!(!allowed("https://github.com.evil.com/x"));
        assert!(!allowed("https://user@github.com/x"));
        assert!(!allowed("https://github.com:8443/x"));
        assert!(!allowed("https://evil.com/?github.com"));
        assert!(allowed("https://github.com:443/x"));
        assert!(allowed("https://github.com/x"));
    }

    #[test]
    fn every_address_of_the_catalog_is_allowed() {
        for platform in [Platform::WindowsX64, Platform::LinuxX64] {
            for package in packages(platform) {
                let plain = package.plain.iter().map(|(_, pinned)| pinned.url);
                for url in plain.chain([package.archive.url]) {
                    assert!(allowed(url), "{url}");
                }
            }
        }
    }
}
