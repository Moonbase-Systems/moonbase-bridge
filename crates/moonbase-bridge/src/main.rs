//! MoonBase Bridge: local execution engine for MoonBase Studio.
//!
//! The process has no operator window. Studio shows its state.

// Release builds on Windows start without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod cli;
mod logging;
mod shutdown;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use bridge_contract::{CONTRACT_VERSION, Capabilities, DevicePlatform};
use bridge_server::{Config, Publisher, Server};
use bridge_session::{Clock, NoOutput, SessionApp, SimulatedOutput};
use clap::Parser;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::cli::Cli;

/// How long the simulated output takes to go live.
const SIMULATED_CONNECT: Duration = Duration::from_millis(500);

/// Feature flag Studio reads to label a simulated stream.
const FEATURE_SIMULATED_OUTPUT: &str = "simulated_output";

fn rfc3339_now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// The session with the output chosen on the command line.
enum App {
    Simulated(SessionApp<SimulatedOutput>),
    None(SessionApp<NoOutput>),
}

impl App {
    fn new(publisher: Publisher, simulate: bool) -> Self {
        let clock: Clock = Arc::new(rfc3339_now);
        if simulate {
            Self::Simulated(SessionApp::new(publisher, clock, |reporter| {
                SimulatedOutput::new(reporter, SIMULATED_CONNECT)
            }))
        } else {
            Self::None(SessionApp::new(publisher, clock, |_| NoOutput))
        }
    }
}

impl bridge_server::Application for App {
    async fn snapshot(&self) -> bridge_server::Snapshot {
        match self {
            Self::Simulated(app) => app.snapshot().await,
            Self::None(app) => app.snapshot().await,
        }
    }

    async fn handle(&self, command: bridge_contract::ClientFrame) -> Result<(), bridge_contract::ErrorPayload> {
        match self {
            Self::Simulated(app) => app.handle(command).await,
            Self::None(app) => app.handle(command).await,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let log_dir = cli.log_dir.clone().map_or_else(logging::default_log_dir, Ok)?;
    let _log_guard = logging::init(&log_dir, &cli.log_filter)?;
    let origins = cli.origins.len();
    let simulate = cli.simulate_output;
    let features = if simulate {
        vec![FEATURE_SIMULATED_OUTPUT.to_owned()]
    } else {
        Vec::new()
    };

    let (server, _publisher) = Server::bind(
        Config {
            port: cli.port,
            origins: cli.origins,
            bridge_version: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities: Capabilities {
                device_platform: DevicePlatform::None,
                encoders: Vec::new(),
                features,
                project_format_versions: bridge_project::SUPPORTED_FORMAT_VERSIONS.to_vec(),
            },
        },
        move |publisher| App::new(publisher, simulate),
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
    tracing::info!("bridge stopped");
    Ok(())
}
