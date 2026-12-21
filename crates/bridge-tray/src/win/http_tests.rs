//! Tests of the http module: `WinFetch` against a loopback server.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::http::WinFetch;
use crate::api::{Fetch, FetchError, Request};

/// What the test server answers.
#[derive(Clone)]
enum Reply {
    Raw(Vec<u8>),
    /// Headers of a body of `len` bytes, then `sent` bytes, then silence for 20 s.
    Stall {
        len: usize,
        sent: usize,
    },
    Big(usize),
}

/// Serves `reply` once; returns the URL and the request text.
fn serve(reply: Reply) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/x", listener.local_addr().unwrap().port());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut byte = [0_u8; 1];
        while !request.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).unwrap_or(0) == 0 {
                break;
            }
            request.push(byte[0]);
        }
        let _ = tx.send(String::from_utf8_lossy(&request).into_owned());
        let _ = answer(&mut stream, &reply);
    });
    (url, rx)
}

fn answer(stream: &mut TcpStream, reply: &Reply) -> std::io::Result<()> {
    match reply {
        Reply::Raw(bytes) => stream.write_all(bytes),
        Reply::Stall { len, sent } => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
            )?;
            stream.write_all(&vec![b'a'; *sent])?;
            stream.flush()?;
            thread::sleep(Duration::from_secs(20));
            Ok(())
        }
        Reply::Big(len) => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
            )?;
            let chunk = vec![b'z'; 100_000];
            let mut left = *len;
            while left > 0 {
                let n = left.min(chunk.len());
                stream.write_all(&chunk[..n])?;
                left -= n;
            }
            Ok(())
        }
    }
}

fn fetch(url: &str, limit: u64) -> (Result<crate::api::Head, FetchError>, Vec<u8>, Vec<u64>) {
    let mut body = Vec::new();
    let mut seen = Vec::new();
    let client = WinFetch {
        api_timeout: Duration::from_secs(10),
        stall_timeout: Duration::from_secs(10),
    };
    let headers = [
        ("User-Agent", "MoonBase-Test/1".to_owned()),
        ("Accept", "application/json".to_owned()),
    ];
    let result = client.get(&Request { url, headers: &headers }, &mut body, limit, &mut |n| {
        seen.push(n);
    });
    (result, body, seen)
}

#[test]
fn json_200_with_headers() {
    let json = br#"{"ok":true}"#;
    let mut raw = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"abc\"\r\nx-ratelimit-remaining: 42\r\n\
         x-ratelimit-reset: 1700000000\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        json.len()
    )
    .into_bytes();
    raw.extend_from_slice(json);
    let (url, request) = serve(Reply::Raw(raw));
    let (head, body, seen) = fetch(&url, 1024);
    let head = head.unwrap();
    assert_eq!(head.status, 200);
    assert_eq!(head.etag.as_deref(), Some("\"abc\""));
    assert_eq!(head.content_length, Some(json.len() as u64));
    assert_eq!(head.rate_limit_remaining, Some(42));
    assert_eq!(head.rate_limit_reset, Some(1_700_000_000));
    assert_eq!(head.location, None);
    assert_eq!(body, json);
    assert_eq!(seen.last().copied(), Some(json.len() as u64));
    let request = request
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .to_ascii_lowercase();
    assert!(request.starts_with("get /x http/1.1"), "{request}");
    assert!(request.contains("user-agent: moonbase-test/1"), "{request}");
    assert!(request.contains("accept: application/json"), "{request}");
    assert!(!request.contains("cookie"), "{request}");
}

#[test]
fn redirect_is_not_followed() {
    let raw = b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let (url, _) = serve(Reply::Raw(raw.to_vec()));
    let (head, body, seen) = fetch(&url, 1024);
    let head = head.unwrap();
    assert_eq!(head.status, 302);
    assert_eq!(head.location.as_deref(), Some("http://127.0.0.1:1/elsewhere"));
    assert!(body.is_empty());
    assert!(seen.is_empty());
}

#[test]
fn not_found_has_no_body_read() {
    let raw = b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope";
    let (url, _) = serve(Reply::Raw(raw.to_vec()));
    let (head, body, _) = fetch(&url, 1024);
    assert_eq!(head.unwrap().status, 404);
    assert!(body.is_empty());
}

#[test]
fn five_megabytes_with_progress() {
    let len = 5_000_000;
    let (url, _) = serve(Reply::Big(len));
    let (head, body, seen) = fetch(&url, 10_000_000);
    assert_eq!(head.unwrap().status, 200);
    assert_eq!(body.len(), len);
    assert!(body.iter().all(|&b| b == b'z'));
    assert!(seen.len() > 5, "progress calls: {}", seen.len());
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(seen.last().copied(), Some(len as u64));
}

#[test]
fn stalled_body_is_cancelled() {
    let (url, _) = serve(Reply::Stall { len: 1000, sent: 100 });
    let client = WinFetch {
        api_timeout: Duration::from_secs(10),
        stall_timeout: Duration::from_secs(1),
    };
    let mut body = Vec::new();
    let start = Instant::now();
    let result = client.get(
        &Request {
            url: &url,
            headers: &[],
        },
        &mut body,
        1 << 20,
        &mut |_| {},
    );
    let elapsed = start.elapsed();
    assert!(matches!(result, Err(FetchError::Timeout)), "{result:?}");
    assert!(
        elapsed >= Duration::from_millis(900) && elapsed < Duration::from_secs(8),
        "{elapsed:?}"
    );
}

#[test]
fn silent_server_hits_api_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let client = WinFetch {
        api_timeout: Duration::from_secs(1),
        stall_timeout: Duration::from_secs(10),
    };
    let result = client.get(
        &Request {
            url: &url,
            headers: &[],
        },
        &mut Vec::new(),
        10,
        &mut |_| {},
    );
    assert!(matches!(result, Err(FetchError::Timeout)), "{result:?}");
    drop(listener);
}

#[test]
fn too_large_by_header_and_by_stream() {
    let (url, _) = serve(Reply::Big(2000));
    let (result, body, _) = fetch(&url, 1000);
    assert!(matches!(result, Err(FetchError::TooLarge)), "{result:?}");
    assert!(body.is_empty());

    // No Content-Length: only the stream can tell.
    let mut raw = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
    raw.extend(std::iter::repeat_n(b'q', 3000));
    let (url, _) = serve(Reply::Raw(raw));
    let (result, _, _) = fetch(&url, 1000);
    assert!(matches!(result, Err(FetchError::TooLarge)), "{result:?}");
}

#[test]
fn refused_connection_is_a_network_error() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (result, _, _) = fetch(&format!("http://127.0.0.1:{port}/"), 10);
    assert!(matches!(result, Err(FetchError::Network(_))), "{result:?}");
}
