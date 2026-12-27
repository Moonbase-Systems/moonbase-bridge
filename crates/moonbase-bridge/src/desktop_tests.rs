//! The desktop part on Windows, with a hidden tray (no icon, no balloon, no browser).

use std::time::Duration;

use bridge_contract::{ClientFrame, Empty, ProjectBlob, RequestId, SessionLoad};
use bridge_tray::api::{Command, Exit, Language, Live, Status};
use clap::Parser as _;
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::timeout;

use super::imp::{Desktop, Settings};
use crate::cli::Cli;
use crate::{SessionSlot, run};

/// An unusual port: the owner's Bridge is on 9473 and smoke-win uses 9673 and 9674.
const PORT: u16 = 39517;
const WAIT: Duration = Duration::from_secs(20);

fn document() -> Value {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../bridge-project/tests/fixtures/studio/transitions.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    doc["project"]["settings"]["output"]["destination"] =
        serde_json::json!({ "service": "custom", "url": "rtmp://127.0.0.1:1935/live", "streamKey": "moonbase" });
    doc
}

async fn until<T: Copy>(rx: &mut watch::Receiver<T>, what: &str, test: impl Fn(T) -> bool) {
    timeout(WAIT, rx.wait_for(|value| test(*value)))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .expect("the watch is open");
}

fn test_cli(dir: &std::path::Path) -> Cli {
    let path = |name: &str| dir.join(name).display().to_string();
    Cli::try_parse_from([
        "moonbase-bridge",
        "--simulate-output",
        "--no-monitor",
        "--no-tray",
        "--no-hotkeys",
        "--port",
        &PORT.to_string(),
        "--log-dir",
        &path("logs"),
        "--asset-dir",
        &path("assets"),
        "--recording-dir",
        &path("recordings"),
    ])
    .expect("valid arguments")
}

/// Stop stream from the tray menu reaches a real (simulated-output) session through the same
/// `Session::handle` Studio's commands use, and the live watch goes back to idle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_stream_from_the_tray_reaches_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let slot = SessionSlot::default();
    let desktop = Desktop::create(
        Settings {
            port: PORT,
            hidden: true,
            language: Some(Language::English),
            studio_url: None,
            log_dir: dir.path().join("logs"),
            update_dir: dir.path().join("updates"),
            auto_check: false,
        },
        &slot,
    )
    .expect("a hidden tray starts");

    let log_dir = dir.path().join("logs");
    let serving = run(cli, &log_dir, Some(&desktop), &slot);
    let driving = async {
        let mut status = desktop.status();
        timeout(
            WAIT,
            status.wait_for(|status| {
                matches!(
                    status,
                    Status::Running {
                        port: PORT,
                        studio_connected: false
                    }
                )
            }),
        )
        .await
        .expect("status Running in time")
        .expect("open");

        let session = timeout(WAIT, async {
            loop {
                if let Some(session) = slot.lock().unwrap().clone() {
                    return session;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the session is in the slot");

        let Value::Object(map) = document() else {
            panic!("object")
        };
        session
            .handle(ClientFrame::SessionLoad {
                id: RequestId::from("t-1"),
                payload: SessionLoad {
                    revision: 1,
                    project: ProjectBlob(map),
                },
            })
            .await
            .expect("load");
        session
            .handle(ClientFrame::StreamStart {
                id: RequestId::from("t-2"),
                payload: Empty {},
            })
            .await
            .expect("start");

        let mut live = desktop.live();
        until(&mut live, "the stream to be live", |live: Live| live.streaming).await;
        assert_eq!(
            *live.borrow(),
            Live {
                streaming: true,
                recording: false
            }
        );

        desktop.command(Command::StopStream);
        until(&mut live, "the stream to stop", |live: Live| !live.streaming).await;
        assert_eq!(*live.borrow(), Live::default());

        desktop.command(Command::Quit);
    };
    let (result, ()) = Box::pin(timeout(Duration::from_secs(90), async {
        tokio::join!(serving, driving)
    }))
    .await
    .expect("the whole run finishes");
    assert_eq!(result.expect("run ends well"), Exit::Quit);
    desktop.finish(Exit::Quit);
}
