//! `Fetch` on `WinRT` `HttpClient`.

use std::io::Write;
use std::time::Duration;

use crate::api::{Fetch, FetchError, Head, Request};

/// HTTP client with Windows TLS, certificate store and proxy settings.
#[derive(Debug, Clone, Copy)]
pub struct WinFetch {
    /// Time to the headers.
    pub api_timeout: Duration,
    /// Longest silence while the body streams.
    pub stall_timeout: Duration,
}

impl WinFetch {
    /// 20 s for the headers, 60 s of stall.
    pub fn new() -> Self {
        Self {
            api_timeout: Duration::from_secs(20),
            stall_timeout: Duration::from_secs(60),
        }
    }
}

impl Default for WinFetch {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetch for WinFetch {
    fn get(
        &self,
        req: &Request<'_>,
        body: &mut dyn Write,
        limit: u64,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Head, FetchError> {
        let _ = (req, body, limit, progress);
        Err(FetchError::Network("not implemented".to_owned()))
    }
}
