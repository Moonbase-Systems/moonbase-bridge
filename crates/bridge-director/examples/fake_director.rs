//! A director plugin the tests of the host drive (`tests/host.rs`). It is an example target, so
//! `cargo test` builds it and no release package has it.
//!
//! In the plugin folder it keeps `received.jsonl` (every line of stdin), `starts` (one line per
//! start, the process id) and `eof` (written when stdin ended). What the test appends to
//! `outbox.jsonl` goes to stdout; lines that start with `!` are commands. Arguments change its
//! manners: `no-ready`, `api=2`, `deaf` (never reads stdin), `stubborn` (does not exit).
//!
//! With `listen` it reads the sound of every microphone that has an `audioUrl`, 10 times a second,
//! and appends one line per answer to `heard.jsonl`. The manifest has to ask for audio.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

fn append(path: &PathBuf, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// The status, the headers in lower case and the body of an answer.
type Answer = (u16, Vec<(String, String)>, Vec<u8>);

/// One `GET` over a new connection.
fn get(url: &str) -> Option<Answer> {
    let (host, path) = url.strip_prefix("http://")?.split_once('/')?;
    let mut stream = TcpStream::connect(host).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        stream,
        "GET /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).ok()?;
    let split = answer.windows(4).position(|at| at == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&answer[..split]).to_ascii_lowercase();
    let mut lines = head.lines();
    let status = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    Some((status, headers, answer.split_off(split + 4)))
}

/// Reads every microphone of `microphones` (id, address) and reports what came.
fn listen(dir: &std::path::Path, microphones: &Mutex<Vec<(String, String)>>) {
    let report = dir.join("heard.jsonl");
    let mut next: Vec<(String, u64)> = Vec::new();
    loop {
        thread::sleep(Duration::from_millis(100));
        let wanted = microphones.lock().map(|list| list.clone()).unwrap_or_default();
        for (id, url) in wanted {
            let from = next.iter().find(|(known, _)| *known == id).map(|(_, next)| *next);
            let url = from.map_or_else(|| url.clone(), |from| format!("{url}?from={from}"));
            let Some((status, headers, body)) = get(&url) else {
                continue;
            };
            let header = |name: &str| {
                headers
                    .iter()
                    .find(|(known, _)| known == name)
                    .and_then(|(_, value)| value.parse::<u64>().ok())
            };
            if let Some(after) = header("x-moonbase-next-sample") {
                next.retain(|(known, _)| *known != id);
                next.push((id.clone(), after));
            }
            let loudest = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| i16::from_le_bytes(pair).unsigned_abs())
                .max();
            append(
                &report,
                &json!({
                    "microphone": id, "status": status, "from": from, "bytes": body.len(), "peak": loudest,
                    "rate": header("x-moonbase-sample-rate"), "first": header("x-moonbase-first-sample"),
                    "next": header("x-moonbase-next-sample"),
                })
                .to_string(),
            );
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |name: &str| args.iter().any(|arg| arg == name);
    let dir = PathBuf::from(std::env::var_os("MOONBASE_DIRECTOR_PLUGIN_DIR").unwrap_or_default());
    let data = std::env::var("MOONBASE_DIRECTOR_DATA_DIR").unwrap_or_default();
    let api = std::env::var("MOONBASE_DIRECTOR_API").unwrap_or_default();
    append(&dir.join("starts"), &std::process::id().to_string());
    let _ = fs::write(dir.join("env.json"), json!({ "api": api, "data": data }).to_string());
    let _ = writeln!(std::io::stderr(), "fake director started");

    let ready = if has("api=2") { 2 } else { 1 };
    let (no_ready, deaf, stubborn) = (has("no-ready"), has("deaf"), has("stubborn"));
    let alive = Arc::new(AtomicBool::new(true));
    let microphones = Arc::new(Mutex::new(Vec::new()));
    if has("listen") {
        let (dir, microphones) = (dir.clone(), Arc::clone(&microphones));
        thread::spawn(move || listen(&dir, &microphones));
    }
    if deaf {
        say(&json!({ "type": "ready", "api": ready }).to_string());
    } else {
        let received = dir.join("received.jsonl");
        let eof = dir.join("eof");
        let microphones = Arc::clone(&microphones);
        thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                append(&received, &line);
                let message = serde_json::from_str::<Value>(&line).ok().unwrap_or_default();
                if message["type"] == "stage"
                    && let Ok(mut list) = microphones.lock()
                {
                    *list = message["microphones"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|mic| Some((mic["id"].as_str()?.to_owned(), mic["audioUrl"].as_str()?.to_owned())))
                        .collect();
                }
                if !no_ready && message["type"] == "hello" {
                    say(&json!({ "type": "ready", "api": ready }).to_string());
                }
            }
            let _ = fs::write(eof, "");
            if !stubborn {
                std::process::exit(0);
            }
        });
    }
    let heartbeat = Arc::clone(&alive);
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_millis(100));
            if heartbeat.load(Ordering::Relaxed) {
                say(r#"{"type":"later.message","note":"an unknown type is a sign of life"}"#);
            }
        }
    });

    let outbox = dir.join("outbox.jsonl");
    // What was written for an earlier start is not said again.
    let mut done = fs::read_to_string(&outbox).map_or(0, |text| text.len());
    loop {
        thread::sleep(Duration::from_millis(10));
        let text = fs::read_to_string(&outbox).unwrap_or_default();
        let Some(end) = text.rfind('\n').filter(|&end| end >= done) else {
            continue;
        };
        for line in text[done..end].lines() {
            match line {
                "!exit" => std::process::exit(3),
                "!quiet" => alive.store(false, Ordering::Relaxed),
                "!garbage" => (0..20).for_each(|_| say("this is not a message")),
                "!long" => say(&"x".repeat(2 * 1024 * 1024)),
                line => say(line),
            }
        }
        done = end + 1;
    }
}
