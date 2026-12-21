//! `Fetch` on `WinRT` `HttpClient`.

use std::cell::Cell;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use windows::Foundation::Uri;
use windows::Storage::Streams::{Buffer, DataReader, IBuffer, IInputStream, InputStreamOptions};
use windows::Web::Http::Filters::{
    HttpBaseProtocolFilter, HttpCacheReadBehavior, HttpCacheWriteBehavior, HttpCookieUsageBehavior,
};
use windows::Web::Http::{HttpClient, HttpCompletionOption, HttpMethod, HttpRequestMessage, HttpResponseMessage};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{HSTRING, Interface};

use crate::api::{Fetch, FetchError, Head, Request};

/// Size of one read from the network.
const CHUNK: u32 = 64 * 1024;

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

thread_local! {
    /// `RoInitialize` was called on this thread.
    static WINRT_READY: Cell<bool> = const { Cell::new(false) };
}

/// Joins the multithreaded `WinRT` apartment; a thread that is already in another apartment
/// (or already initialized) keeps working, so the result is ignored.
fn init_winrt() {
    WINRT_READY.with(|ready| {
        if !ready.get() {
            ready.set(true);
            // SAFETY: no pointers; the call only changes the apartment state of this thread.
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        }
    });
}

fn net(error: &windows::core::Error) -> FetchError {
    FetchError::Network(error.message())
}

/// Waits for the async operation `op` (the type is not nameable here, so this is a macro);
/// cancels it when it does not finish within `timeout`.
macro_rules! wait {
    ($op:expr, $timeout:expr) => {{
        let op = &$op;
        let timeout: Duration = $timeout;
        let timed_out = AtomicBool::new(false);
        let (done, watch) = mpsc::channel::<()>();
        let result = std::thread::scope(|scope| {
            let timed_out = &timed_out;
            scope.spawn(move || {
                if watch.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                    timed_out.store(true, Ordering::SeqCst);
                    let _ = op.Cancel();
                }
            });
            let result = op.join();
            drop(done);
            result
        });
        match result {
            Ok(value) => Ok(value),
            Err(_) if timed_out.load(Ordering::SeqCst) => Err(FetchError::Timeout),
            Err(error) => Err(net(&error)),
        }
    }};
}

fn header(lookup: impl Fn(&HSTRING) -> Option<String>, name: &str) -> Option<String> {
    lookup(&HSTRING::from(name)).map(|value| value.trim().to_owned())
}

/// Status and headers of `response`.
fn head_of(response: &HttpResponseMessage) -> Result<Head, FetchError> {
    let status = response.StatusCode().map_err(|e| net(&e))?;
    let headers = response.Headers().map_err(|e| net(&e))?;
    let lookup = |name: &HSTRING| {
        if headers.HasKey(name).ok()? {
            headers.Lookup(name).ok().map(|value| value.to_string())
        } else {
            None
        }
    };
    let content_length = response
        .Content()
        .ok()
        .and_then(|content| content.Headers().ok())
        .and_then(|headers| headers.ContentLength().ok())
        .and_then(|length| length.Value().ok());
    Ok(Head {
        status: u16::try_from(status.0).unwrap_or(0),
        location: header(lookup, "Location"),
        etag: header(lookup, "ETag"),
        content_length,
        rate_limit_remaining: header(lookup, "x-ratelimit-remaining").and_then(|v| v.parse().ok()),
        rate_limit_reset: header(lookup, "x-ratelimit-reset").and_then(|v| v.parse().ok()),
    })
}

/// Copies the body of `response` to `body`.
fn stream_body(
    response: &HttpResponseMessage,
    stall: Duration,
    body: &mut dyn Write,
    limit: u64,
    progress: &mut dyn FnMut(u64),
) -> Result<(), FetchError> {
    let content = response.Content().map_err(|e| net(&e))?;
    let opened = content.ReadAsInputStreamAsync().map_err(|e| net(&e))?;
    let stream: IInputStream = wait!(opened, stall)?;
    let buffer: IBuffer = Buffer::Create(CHUNK)
        .map_err(|e| net(&e))?
        .cast()
        .map_err(|e| net(&e))?;
    let mut total: u64 = 0;
    let mut bytes = vec![0_u8; CHUNK as usize];
    loop {
        let read = stream
            .ReadAsync(&buffer, CHUNK, InputStreamOptions::Partial)
            .map_err(|e| net(&e))?;
        let filled: IBuffer = wait!(read, stall)?;
        let count = filled.Length().map_err(|e| net(&e))?;
        if count == 0 {
            return Ok(());
        }
        total += u64::from(count);
        if total > limit {
            return Err(FetchError::TooLarge);
        }
        let slice = &mut bytes[..count as usize];
        DataReader::FromBuffer(&filled)
            .and_then(|reader| reader.ReadBytes(slice))
            .map_err(|e| net(&e))?;
        body.write_all(slice)?;
        progress(total);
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
        init_winrt();
        let filter = HttpBaseProtocolFilter::new().map_err(|e| net(&e))?;
        filter.SetAllowAutoRedirect(false).map_err(|e| net(&e))?;
        filter.SetAllowUI(false).map_err(|e| net(&e))?;
        filter.SetAutomaticDecompression(true).map_err(|e| net(&e))?;
        filter
            .SetCookieUsageBehavior(HttpCookieUsageBehavior::NoCookies)
            .map_err(|e| net(&e))?;
        let cache = filter.CacheControl().map_err(|e| net(&e))?;
        cache
            .SetReadBehavior(HttpCacheReadBehavior::NoCache)
            .map_err(|e| net(&e))?;
        cache
            .SetWriteBehavior(HttpCacheWriteBehavior::NoCache)
            .map_err(|e| net(&e))?;
        let client = HttpClient::Create(&filter).map_err(|e| net(&e))?;

        let uri = Uri::CreateUri(&HSTRING::from(req.url)).map_err(|e| net(&e))?;
        let message =
            HttpRequestMessage::Create(&HttpMethod::Get().map_err(|e| net(&e))?, &uri).map_err(|e| net(&e))?;
        let headers = message.Headers().map_err(|e| net(&e))?;
        for (name, value) in req.headers {
            let added = headers
                .TryAppendWithoutValidation(&HSTRING::from(*name), &HSTRING::from(value.as_str()))
                .map_err(|e| net(&e))?;
            if !added {
                return Err(FetchError::Network(format!("header {name} was refused")));
            }
        }

        let sending = client
            .SendRequestWithOptionAsync(&message, HttpCompletionOption::ResponseHeadersRead)
            .map_err(|e| net(&e))?;
        let response: HttpResponseMessage = wait!(sending, self.api_timeout)?;
        let head = head_of(&response)?;
        if (200..300).contains(&head.status) {
            if head.content_length.is_some_and(|length| length > limit) {
                return Err(FetchError::TooLarge);
            }
            stream_body(&response, self.stall_timeout, body, limit, progress)?;
        }
        Ok(head)
    }
}
