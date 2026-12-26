//! A director plugin the tests of the host drive (`tests/host.rs`). It is an example target, so
//! `cargo test` builds it and no release package has it.
//!
//! In the plugin folder it keeps `received.jsonl` (every line of stdin), `starts` (one line per
//! start, the process id) and `eof` (written when stdin ended). What the test appends to
//! `outbox.jsonl` goes to stdout; lines that start with `!` are commands. Arguments change its
//! manners: `no-ready`, `api=2`, `deaf` (never reads stdin), `stubborn` (does not exit).

use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
    if deaf {
        say(&json!({ "type": "ready", "api": ready }).to_string());
    } else {
        let received = dir.join("received.jsonl");
        let eof = dir.join("eof");
        thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                append(&received, &line);
                let kind = serde_json::from_str::<Value>(&line).ok();
                if !no_ready && kind.is_some_and(|message| message["type"] == "hello") {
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
