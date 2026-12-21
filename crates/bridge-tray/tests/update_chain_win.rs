//! The whole update chain on Windows: the controller checks, downloads and verifies through
//! `WinFetch` against a loopback server, then hands the installer to a fake system.
//!
//! No real installer is ever started: `FakeSystem::start_installer` only records its arguments.
#![cfg(windows)]

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use bridge_tray::api::{
    Command, Control, Exit, Fetch, FetchError, Head, InstallKind, Live, Notice, Request, RunEntry, Status, System,
    TrayView, Ui, UpdateView,
};
use bridge_tray::controller::{Controller, ControllerConfig};
use bridge_tray::release::{self, AllowList};
use bridge_tray::win::http::WinFetch;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

const NAME: &str = "moonbase-bridge-0.2.0-windows-x64-setup.exe";
const INSTALL_DIR: &str = r"C:\Users\kidi\AppData\Local\Programs\MoonBase Bridge";

fn payload() -> Vec<u8> {
    (0..200_000_u32).map(|n| u8::try_from(n % 251).expect("fits")).collect()
}

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(data).iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Serves the release JSON, the installer and its checksum on 127.0.0.1, one request per
/// connection, until the process ends. Returns the port.
fn serve(payload: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let release = serde_json::json!({
        "tag_name": "v0.2.0",
        "draft": false,
        "prerelease": false,
        "html_url": format!("https://github.com/{}/releases/tag/v0.2.0", release::repo_path()),
        "assets": [
            {
                "name": NAME,
                "size": payload.len(),
                "state": "uploaded",
                "browser_download_url": format!("http://127.0.0.1:{port}/asset/{NAME}"),
            },
            {
                "name": format!("{NAME}.sha256"),
                "size": 110,
                "state": "uploaded",
                "browser_download_url": format!("http://127.0.0.1:{port}/asset/{NAME}.sha256"),
            },
        ],
    })
    .to_string()
    .into_bytes();
    let checksum = format!("{}  {NAME}\n", hex(&payload)).into_bytes();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = answer(stream, &release, &payload, &checksum);
        }
    });
    port
}

fn answer(mut stream: TcpStream, release: &[u8], payload: &[u8], checksum: &[u8]) -> io::Result<()> {
    let mut request = Vec::new();
    let mut byte = [0_u8; 1];
    while !request.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            return Ok(());
        }
        request.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&request);
    let path = text.split_whitespace().nth(1).unwrap_or("");
    let (status, body): (&str, &[u8]) = if path == "/release" {
        ("200 OK", release)
    } else if path == format!("/asset/{NAME}") {
        ("200 OK", payload)
    } else if path == format!("/asset/{NAME}.sha256") {
        ("200 OK", checksum)
    } else {
        ("404 Not Found", b"")
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

/// `WinFetch`, with the GitHub API address of the check pointed at the loopback server.
struct Rewrite {
    inner: WinFetch,
    to: String,
    seen: Mutex<Vec<String>>,
}

impl Fetch for Rewrite {
    fn get(
        &self,
        req: &Request<'_>,
        body: &mut dyn Write,
        limit: u64,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Head, FetchError> {
        self.seen.lock().expect("lock").push(req.url.to_owned());
        let url = if req.url == release::latest_url() {
            self.to.as_str()
        } else {
            req.url
        };
        self.inner.get(
            &Request {
                url,
                headers: req.headers,
            },
            body,
            limit,
            progress,
        )
    }
}

#[derive(Default)]
struct FakeUi {
    views: Mutex<Vec<TrayView>>,
    notices: Mutex<Vec<Notice>>,
}

impl Ui for FakeUi {
    fn set_view(&self, view: TrayView) {
        self.views.lock().expect("lock").push(view);
    }

    fn notify(&self, notice: Notice) {
        self.notices.lock().expect("lock").push(notice);
    }
}

#[derive(Default)]
struct FakeSystem {
    installers: Mutex<Vec<(PathBuf, String)>>,
}

impl System for FakeSystem {
    fn open_url(&self, _url: &str) -> io::Result<()> {
        Ok(())
    }

    fn open_folder(&self, _dir: &Path) -> io::Result<()> {
        Ok(())
    }

    fn install_kind(&self) -> InstallKind {
        InstallKind::Installed {
            app_id: "MoonBaseBridge".to_owned(),
            dir: PathBuf::from(INSTALL_DIR),
            run: RunEntry {
                name: "MoonBase Bridge".to_owned(),
                command: format!("\"{INSTALL_DIR}\\moonbase-bridge.exe\""),
            },
            updatable: true,
        }
    }

    fn autostart(&self, _run: &RunEntry) -> io::Result<bool> {
        Ok(false)
    }

    fn set_autostart(&self, _run: &RunEntry, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn start_installer(&self, setup: &Path, args: &str) -> io::Result<()> {
        self.installers
            .lock()
            .expect("lock")
            .push((setup.to_path_buf(), args.to_owned()));
        Ok(())
    }

    fn relaunch(&self) -> io::Result<()> {
        Ok(())
    }
}

struct NoControl;

impl Control for NoControl {
    fn stop_stream(&self) {}
    fn stop_recording(&self) {}
}

#[tokio::test]
async fn check_download_verify_and_hand_over_the_installer() {
    let payload = payload();
    let port = serve(payload.clone());
    let dir = tempfile::tempdir().expect("tempdir");
    let update_dir = dir.path().join("updates");
    let fetch = Arc::new(Rewrite {
        inner: WinFetch::new(),
        to: format!("http://127.0.0.1:{port}/release"),
        seen: Mutex::default(),
    });
    let ui = Arc::new(FakeUi::default());
    let system = Arc::new(FakeSystem::default());
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (_live_tx, live_rx) = watch::channel(Live::default());
    let (_status_tx, status_rx) = watch::channel(Status::Running {
        port: 9473,
        studio_connected: false,
    });
    let handle = Controller::spawn(
        ControllerConfig {
            version: "0.1.0".to_owned(),
            studio_url: None,
            log_dir: dir.path().join("logs"),
            update_dir: update_dir.clone(),
            // The automatic check, a moment after the start.
            auto_check: true,
            first_check_after: Duration::from_millis(100),
            pid: 777,
            arch: "x64".to_owned(),
            allow: AllowList::with_loopback(&[port]),
        },
        ui.clone(),
        system.clone(),
        fetch.clone(),
        Arc::new(NoControl),
        command_rx,
        live_rx,
        status_rx,
    );

    let found = async {
        loop {
            let found = ui
                .views
                .lock()
                .expect("lock")
                .iter()
                .any(|view| matches!(view.update, UpdateView::Available { install: true, .. }));
            if found {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), found)
        .await
        .expect("the automatic check found the update");
    assert_eq!(
        *ui.notices.lock().expect("lock"),
        [Notice::UpdateFound {
            version: "0.2.0".to_owned()
        }]
    );

    commands.send(Command::InstallUpdate).expect("send");
    let mut exit = handle.exit();
    tokio::time::timeout(Duration::from_secs(30), exit.wait_for(Option::is_some))
        .await
        .expect("the controller asked to exit")
        .expect("the controller is alive");
    assert_eq!(*exit.borrow(), Some(Exit::Update));

    let setup = update_dir.join(NAME);
    assert_eq!(
        *system.installers.lock().expect("lock"),
        [(setup.clone(), format!("/S /LAUNCH=1 /WAITPID=777 /D={INSTALL_DIR}"))]
    );
    assert_eq!(std::fs::read(&setup).expect("the installer file"), payload);
    assert!(!update_dir.join(format!("{NAME}.part")).exists());
    let seen = fetch.seen.lock().expect("lock").clone();
    assert_eq!(seen[0], release::latest_url());
    assert!(seen.iter().any(|url| url.ends_with(&format!("/asset/{NAME}"))));
}
