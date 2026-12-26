//! The engine of browser sources: whether there is one, and since when.
//!
//! On Windows it is a part of the system, asked for once at start. On Linux it is the package
//! `browser` (ADR-022): it is on the disk at start, or Studio asks for it while Bridge runs. A package
//! whose files are all there turns `browser_source` on at once, and pages wait until the engine passed
//! its check. One that comes later turns the feature on for later connections.

use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::Arc;

use bridge_contract::director_module;
#[cfg(target_os = "linux")]
use bridge_contract::{FEATURE_BROWSER_AUDIO, FEATURE_BROWSER_SOURCE, module_error};
#[cfg(target_os = "linux")]
use bridge_modules::Runtime;
use bridge_modules::{EngineTrial, Installer, ModulesHandle};
use bridge_platform::{BrowserSettings, PageSound, VisualSounds, check_browser_engine};
#[cfg(target_os = "linux")]
use bridge_platform::{EngineFolder, EngineVerdict, HelperProgram, try_browser_engine};
use bridge_render::{BrowserEngine, BrowserEngineSlot};
use bridge_server::LateFeatures;

use crate::cli::Cli;
use crate::logging;

/// The browser engine's settings, or `None` when this Bridge can never have one: another system or
/// processor, no `WebView2` runtime, no helper program, or no folder for the data of the pages. Then
/// a browser source is reported once as `unsupported`. `engine` is the folder of the engine package.
pub(crate) fn settings(cli: &Cli, engine: Option<PathBuf>) -> Option<BrowserSettings> {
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
        let Some(engine) = engine else {
            unsupported("there is no browser engine for this processor");
            return None;
        };
        // Held open from here on: an upgrade puts another file in its place while this Bridge runs.
        let program = std::env::current_exe().and_then(|bridge| HelperProgram::open(bridge.with_file_name(HELPER)));
        let Ok(program) = program else {
            unsupported(&format!("{HELPER} is not beside Bridge"));
            return None;
        };
        Some(BrowserSettings {
            program,
            engine: EngineFolder::new(engine),
            verdict: EngineVerdict::default(),
            data_folder,
            bridge_port: cli.port,
            sounds: VisualSounds::default(),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        drop(engine);
        let settings = BrowserSettings {
            data_folder,
            bridge_port: cli.port,
            sounds: VisualSounds::default(),
        };
        check_browser_engine(&settings)
            .inspect_err(|error| unsupported(&error.message))
            .ok()
            .map(|()| settings)
    }
}

/// The trial of a package that wants to change to another version of the engine.
#[cfg(target_os = "linux")]
#[expect(clippy::unnecessary_wraps, reason = "other systems have none")]
pub(crate) fn trial(settings: BrowserSettings) -> Option<EngineTrial> {
    Some(Arc::new(move |installed| {
        try_browser_engine(&settings, &installed.dir).map_err(|error| error.message)
    }))
}

/// The engine of another system is no package.
#[cfg(not(target_os = "linux"))]
pub(crate) fn trial(settings: BrowserSettings) -> Option<EngineTrial> {
    drop(settings);
    None
}

/// The program that runs the engine, beside Bridge.
#[cfg(target_os = "linux")]
const HELPER: &str = "moonbase-bridge-browser";

/// Where the renderer and the mix learn that the engine is there. Filled when it is, so that the first
/// `bridge.hello` says so.
///
/// On Linux this looks at the names and sizes of the files only. Reading the 330 MB and trying the
/// engine takes a second or more and may hang, so [`follow`] does it beside the start of Bridge.
pub(crate) fn slots(settings: &BrowserSettings, installers: &[Installer]) -> (BrowserEngineSlot, PageSound) {
    let (slot, sound) = (BrowserEngineSlot::default(), PageSound::default());
    let there = !cfg!(target_os = "linux")
        || installers
            .iter()
            .any(|installer| installer.package().id == director_module::BROWSER && installer.looks_complete());
    if there {
        fill(&slot, &sound, settings);
    }
    (slot, sound)
}

fn fill(slot: &BrowserEngineSlot, sound: &PageSound, settings: &BrowserSettings) {
    // `WebView2` of Windows hands no sound over.
    if cfg!(target_os = "linux") {
        sound.turn_on(settings.bridge_port);
    }
    let _ = slot.set(BrowserEngine {
        bridge_port: settings.bridge_port,
    });
}

/// What waits for the package while Bridge runs.
pub(crate) struct Waiting {
    pub settings: BrowserSettings,
    pub slot: BrowserEngineSlot,
    /// Whether pages have sound, for the mix.
    pub sound: PageSound,
    /// Whether Bridge advertises the mix that plays it.
    pub mixed: bool,
    pub late: LateFeatures,
}

/// Follows the package `browser`: tries the engine once Bridge runs and each time it is installed,
/// tells the pages and the package's state what came out, and turns browser sources on. `modules` is
/// `None` when nothing can say whether the package is right.
#[cfg(target_os = "linux")]
pub(crate) fn follow(waiting: Waiting, modules: Option<ModulesHandle>) {
    let Some(modules) = modules else {
        waiting.settings.verdict.fails("the browser engine cannot be checked");
        return;
    };
    tokio::spawn(async move {
        modules.checked().await;
        let mut package = modules.installed(director_module::BROWSER);
        loop {
            let installed = package.borrow_and_update().clone();
            if let Some(installed) = installed {
                // Another version: the pages move to it.
                waiting.settings.engine.set(installed.dir);
                let runtime = turn_on(&waiting).await;
                modules.set_runtime(director_module::BROWSER, runtime);
            } else {
                waiting.settings.verdict.fails("the browser engine is not downloaded");
            }
            if package.changed().await.is_err() {
                return;
            }
        }
    });
}

/// The engine is a part of the system: it was there at start, or never.
#[cfg(not(target_os = "linux"))]
pub(crate) fn follow(waiting: Waiting, modules: Option<ModulesHandle>) {
    drop((waiting, modules));
}

#[cfg(target_os = "linux")]
async fn turn_on(waiting: &Waiting) -> Runtime {
    let verdict = &waiting.settings.verdict;
    let settings = waiting.settings.clone();
    let checked = tokio::task::spawn_blocking(move || check_browser_engine(&settings)).await;
    let why = match checked {
        Ok(Ok(())) => {
            verdict.runs();
            // The feature first: a source that recovers belongs to a Bridge that can show pages.
            waiting.late.add(FEATURE_BROWSER_SOURCE);
            if waiting.mixed {
                waiting.late.add(FEATURE_BROWSER_AUDIO);
            }
            fill(&waiting.slot, &waiting.sound, &waiting.settings);
            tracing::info!("the browser engine runs; browser sources are on");
            return Runtime::Running;
        }
        Ok(Err(error)) => error.message,
        Err(error) => error.to_string(),
    };
    tracing::error!("the browser engine does not run: {why}; browser sources are unsupported");
    verdict.fails(why.clone());
    Runtime::Failed {
        code: module_error::LOAD_FAILED,
        message: why,
    }
}
