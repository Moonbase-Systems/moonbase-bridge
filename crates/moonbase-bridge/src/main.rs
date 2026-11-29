//! MoonBase Bridge: local execution engine for MoonBase Studio.
//!
//! The process has no operator window. Studio shows its state.

// Release builds on Windows start without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod cli;
mod logging;
mod shutdown;

use anyhow::{Context, Result};
use bridge_contract::{CONTRACT_VERSION, Capabilities, DevicePlatform};
use bridge_server::{Config, Server};
use clap::Parser;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::app::StubApp;
use crate::cli::Cli;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let log_dir = cli.log_dir.clone().map_or_else(logging::default_log_dir, Ok)?;
    let _log_guard = logging::init(&log_dir, &cli.log_filter)?;
    let since = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .context("cannot format the process start time")?;
    let origins = cli.origins.len();

    let (server, _publisher) = Server::bind(
        Config {
            port: cli.port,
            origins: cli.origins,
            bridge_version: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities: Capabilities {
                device_platform: DevicePlatform::None,
                encoders: Vec::new(),
                features: Vec::new(),
                project_format_versions: Vec::new(),
            },
        },
        move |_publisher| StubApp::new(since),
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
