//! The engine of browser sources: whether there is one, and since when.
//!
//! On Windows it is a part of the system, asked for once at start. On Linux it is the package
//! `browser` (ADR-022): it is there at start, or Studio asks for it while Bridge runs. Then pages draw
//! as soon as it passed its check, and `bridge.hello` of later connections has `browser_source`.

use std::path::Path;
use std::sync::Arc;

use bridge_contract::{FEATURE_BROWSER_SOURCE, director_module, module_error};
use bridge_modules::{Installer, ModulesHandle, Runtime};
use bridge_platform::{BrowserSettings, check_browser_engine};
use bridge_render::{BrowserEngine, BrowserEngineSlot};
use bridge_server::LateFeatures;

use crate::cli::Cli;
use crate::logging;

/// The browser engine's settings, or `None` when this Bridge can never have one: another system or
/// processor, no `WebView2` runtime, no helper program, or no folder for the data of the pages. Then
/// a browser source is reported once as `unsupported`.
pub(crate) fn settings(cli: &Cli, modules: &Path) -> Option<BrowserSettings> {
    let unsupported = |why: &str| tracing::info!("{why}; browser sources are unsupported");
    let data_folder = match logging::browser_data_dir(cli.port) {
        Ok(folder) => folder,
        Err(error) => {
            unsupported(&format!("no folder for the browser: {error:#}"));
            return None;
        }
    };
    #[cfg(target_os = "linux")]
    {
        let Some(package) = bridge_modules::Platform::current().and_then(bridge_modules::browser_package) else {
            unsupported("there is no browser engine for this processor");
            return None;
        };
        let program = std::env::current_exe().map(|bridge| bridge.with_file_name(HELPER));
        let Some(program) = program.ok().filter(|program| program.is_file()) else {
            unsupported(&format!("{HELPER} is not beside Bridge"));
            return None;
        };
        Some(BrowserSettings {
            program,
            engine: bridge_modules::target(modules, &package),
            data_folder,
            bridge_port: cli.port,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = modules;
        let settings = BrowserSettings {
            data_folder,
            bridge_port: cli.port,
        };
        check_browser_engine(&settings)
            .inspect_err(|error| unsupported(&error.message))
            .ok()
            .map(|()| settings)
    }
}

/// The program that runs the engine, beside Bridge.
#[cfg(target_os = "linux")]
const HELPER: &str = "moonbase-bridge-browser";

/// Where the renderer learns that the engine is there. Filled when it is there already, so that the
/// first `bridge.hello` says so.
///
/// On Linux this reads the package once (it is 330 MB, so a second at most) and starts the helper for
/// a moment. [`follow`] says what is wrong with an engine that does not pass.
pub(crate) fn slot(settings: &BrowserSettings, installers: &[Installer]) -> BrowserEngineSlot {
    let slot = BrowserEngineSlot::default();
    let there = if cfg!(target_os = "linux") {
        installers
            .iter()
            .find(|installer| installer.package().id == director_module::BROWSER)
            .is_some_and(|installer| installer.check().is_some())
            && check_browser_engine(settings).is_ok()
    } else {
        true
    };
    if there {
        fill(&slot, settings);
    } else {
        tracing::info!("no browser engine yet; browser sources are unsupported until its package is installed");
    }
    slot
}

fn fill(slot: &BrowserEngineSlot, settings: &BrowserSettings) {
    let _ = slot.set(BrowserEngine {
        bridge_port: settings.bridge_port,
    });
}

/// What waits for the package while Bridge runs.
pub(crate) struct Waiting {
    pub settings: BrowserSettings,
    pub slot: BrowserEngineSlot,
    pub late: LateFeatures,
}

/// Follows the package `browser`: checks the engine each time it is installed, tells the package's
/// state, and turns browser sources on. Nothing turns them off again: only a package that failed its
/// check is ever replaced.
pub(crate) fn follow(waiting: Waiting, modules: ModulesHandle) {
    if !cfg!(target_os = "linux") {
        return;
    }
    tokio::spawn(async move {
        let mut package = modules.installed(director_module::BROWSER);
        let waiting = Arc::new(waiting);
        loop {
            if package.borrow_and_update().is_some() {
                let runtime = turn_on(&waiting).await;
                modules.set_runtime(director_module::BROWSER, runtime);
            }
            if package.changed().await.is_err() {
                return;
            }
        }
    });
}

async fn turn_on(waiting: &Arc<Waiting>) -> Runtime {
    if waiting.slot.get().is_some() {
        return Runtime::Running;
    }
    let settings = waiting.settings.clone();
    let checked = tokio::task::spawn_blocking(move || check_browser_engine(&settings)).await;
    let why = match checked {
        Ok(Ok(())) => {
            // The feature first: a source that recovers belongs to a Bridge that can show pages.
            waiting.late.add(FEATURE_BROWSER_SOURCE);
            fill(&waiting.slot, &waiting.settings);
            tracing::info!("the browser engine runs; browser sources are on");
            return Runtime::Running;
        }
        Ok(Err(error)) => error.message,
        Err(error) => error.to_string(),
    };
    tracing::error!("the browser engine does not run: {why}; browser sources are unsupported");
    Runtime::Failed {
        code: module_error::LOAD_FAILED,
        message: why,
    }
}
