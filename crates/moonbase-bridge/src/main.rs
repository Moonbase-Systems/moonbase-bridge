//! MoonBase Bridge: local execution engine for MoonBase Studio.
//!
//! The process has no operator window. Studio shows its state.

// Release builds on Windows start without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod cli;
mod logging;
mod shutdown;
mod stats;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use bridge_contract::{CONTRACT_VERSION, Capabilities, DevicePlatform, EncoderInfo};
use bridge_encoder::{FfmpegConfig, FfmpegOutput, ShutdownTrigger, Telemetry, shutdown_pair};
use bridge_server::{Config, Publisher, Server};
use bridge_session::{Clock, SessionApp, SimulatedOutput};
use clap::Parser;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::watch;

use crate::cli::Cli;

/// How long the simulated output takes to go live.
const SIMULATED_CONNECT: Duration = Duration::from_millis(500);

/// Feature flag Studio reads to label a simulated stream.
const FEATURE_SIMULATED_OUTPUT: &str = "simulated_output";

/// Limit for `ffmpeg -version` and each test encode of the probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `ffmpeg` gets to finish when Bridge exits.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(6);

fn rfc3339_now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// The output chosen on the command line.
enum OutputChoice {
    Simulated,
    Ffmpeg {
        config: FfmpegConfig,
        telemetry: watch::Sender<Telemetry>,
        shutdown: bridge_encoder::ShutdownSignal,
    },
}

/// The session with that output.
enum App {
    Simulated(SessionApp<SimulatedOutput>),
    Ffmpeg(SessionApp<FfmpegOutput>),
}

impl App {
    fn new(publisher: Publisher, choice: OutputChoice) -> Self {
        let clock: Clock = Arc::new(rfc3339_now);
        match choice {
            OutputChoice::Simulated => {
                let app = SessionApp::new(publisher.clone(), Arc::clone(&clock), |reporter| {
                    SimulatedOutput::new(reporter, SIMULATED_CONNECT)
                });
                let (_, telemetry) = watch::channel(Telemetry::default());
                stats::spawn(publisher, app.session_state(), telemetry, None, clock);
                Self::Simulated(app)
            }
            OutputChoice::Ffmpeg {
                config,
                telemetry,
                shutdown,
            } => {
                let receiver = telemetry.subscribe();
                let app = SessionApp::new(publisher.clone(), Arc::clone(&clock), |reporter| {
                    FfmpegOutput::new(config, reporter, telemetry, Some(shutdown))
                });
                stats::spawn(publisher, app.session_state(), receiver, None, clock);
                Self::Ffmpeg(app)
            }
        }
    }
}

impl bridge_server::Application for App {
    async fn snapshot(&self) -> bridge_server::Snapshot {
        match self {
            Self::Simulated(app) => app.snapshot().await,
            Self::Ffmpeg(app) => app.snapshot().await,
        }
    }

    async fn handle(&self, command: bridge_contract::ClientFrame) -> Result<(), bridge_contract::ErrorPayload> {
        match self {
            Self::Simulated(app) => app.handle(command).await,
            Self::Ffmpeg(app) => app.handle(command).await,
        }
    }
}

/// Finds `ffmpeg` and the encoders that work with it.
async fn discover_ffmpeg(explicit: Option<&PathBuf>) -> (Option<PathBuf>, Vec<EncoderInfo>) {
    let Some(ffmpeg) = bridge_encoder::locate(explicit.map(PathBuf::as_path)) else {
        if let Some(path) = explicit {
            tracing::warn!(path = %path.display(), "--ffmpeg is not a file; streaming is off");
        } else {
            tracing::warn!(
                "{} not found next to Bridge or on PATH; streaming is off",
                bridge_encoder::EXE_NAME
            );
        }
        return (None, Vec::new());
    };
    let Some(version) = bridge_encoder::version(&ffmpeg, PROBE_TIMEOUT).await else {
        tracing::warn!(ffmpeg = %ffmpeg.display(), "ffmpeg -version failed; streaming is off");
        return (None, Vec::new());
    };
    tracing::info!(ffmpeg = %ffmpeg.display(), %version, "ffmpeg found");
    let encoders = bridge_encoder::probe_encoders(&ffmpeg, bridge_encoder::candidates(), PROBE_TIMEOUT).await;
    if encoders.is_empty() {
        tracing::warn!("no H.264 encoder works with this ffmpeg; streaming is off");
    }
    (Some(ffmpeg), encoders)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let log_dir = cli.log_dir.clone().map_or_else(logging::default_log_dir, Ok)?;
    let _log_guard = logging::init(&log_dir, &cli.log_filter)?;
    let origins = cli.origins.len();
    let simulate = cli.simulate_output;

    let mut features = Vec::new();
    let mut encoders = Vec::new();
    let mut trigger: Option<ShutdownTrigger> = None;
    let choice = if simulate {
        features.push(FEATURE_SIMULATED_OUTPUT.to_owned());
        OutputChoice::Simulated
    } else {
        let (ffmpeg, working) = discover_ffmpeg(cli.ffmpeg.as_ref()).await;
        encoders.clone_from(&working);
        let (shutdown_trigger, shutdown) = shutdown_pair();
        trigger = Some(shutdown_trigger);
        let (telemetry, _) = watch::channel(Telemetry::default());
        OutputChoice::Ffmpeg {
            config: FfmpegConfig::new(ffmpeg, working),
            telemetry,
            shutdown,
        }
    };

    let (server, _publisher) = Server::bind(
        Config {
            port: cli.port,
            origins: cli.origins,
            bridge_version: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities: Capabilities {
                device_platform: DevicePlatform::None,
                encoders: encoders.clone(),
                features,
                project_format_versions: bridge_project::SUPPORTED_FORMAT_VERSIONS.to_vec(),
                renderer: None,
            },
        },
        move |publisher| App::new(publisher, choice),
    )
    .await?;
    let addr = server.local_addr();

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        contract = %CONTRACT_VERSION,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        %addr,
        origins,
        simulate_output = simulate,
        encoders = ?encoders.iter().map(|encoder| encoder.id.as_str()).collect::<Vec<_>>(),
        log_dir = %log_dir.display(),
        "bridge started",
    );

    server
        .serve(async {
            if let Err(error) = shutdown::wait_for_signal().await {
                tracing::error!(%error, "cannot wait for a shutdown signal");
            }
        })
        .await
        .context("http server failed")?;
    if let Some(trigger) = trigger {
        trigger.shutdown(SHUTDOWN_WAIT).await;
    }
    tracing::info!("bridge stopped");
    Ok(())
}
