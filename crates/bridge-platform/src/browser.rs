//! What a browser source shows, as a [`BrowserKey`], and which addresses it may open.
//!
//! The address of an overlay often holds a secret (an alert box token). Nothing here prints more
//! than scheme and host: not `Debug`, not an error, not a log line.

use std::fmt;
use std::sync::{Arc, OnceLock};

use bridge_contract::SourceId;
use bridge_pages::is_page_address;
use bridge_project::{BrowserSource, Project, Scene, SourceKind};

use crate::live::LiveError;
use crate::visual_sound::VisualSounds;

pub use bridge_contract::source_error_code::{BROWSER_CRASHED, PAGE_FAILED};
pub use bridge_pages::{AddressError, MAX_ADDRESS_LEN, PageAddress, check_address, check_frame_address};

/// The longest side of a page in pixels. A key can ask for any size, and every page gets textures.
pub const MAX_PAGE_SIDE: u32 = 4096;

/// Pages that consumers show at once, at most.
pub(crate) const MAX_SHOWN_PAGES: usize = 8;

/// Pixels of all pages that consumers show, together: four 4K pages (3840 by 2160), about 400 MB of
/// shared textures.
pub(crate) const MAX_SHOWN_PIXELS: u64 = 4 * 3840 * 2160;

/// Pages nobody shows that stay open for their linger time, at most. The oldest close first.
pub(crate) const MAX_IDLE_PAGES: usize = 8;

/// Whether one more shown page of `page` pixels fits beside the pages `shown`. Idle pages are not
/// in `shown`. `unsupported` when it does not. The text never holds an address.
pub(crate) fn admit(shown: impl IntoIterator<Item = (u32, u32)>, page: (u32, u32)) -> Result<(), LiveError> {
    let area = |(width, height): (u32, u32)| u64::from(width) * u64::from(height);
    let (count, pixels) = shown.into_iter().fold((0_usize, 0_u64), |(count, pixels), size| {
        (count + 1, pixels + area(size))
    });
    let why = if count >= MAX_SHOWN_PAGES {
        format!("at most {MAX_SHOWN_PAGES} pages can be shown at once")
    } else if pixels + area(page) > MAX_SHOWN_PIXELS {
        format!("the pages shown at once may hold at most {MAX_SHOWN_PIXELS} pixels")
    } else {
        return Ok(());
    };
    Err(LiveError {
        code: bridge_contract::source_error_code::UNSUPPORTED,
        message: why,
    })
}

/// Whether one more page of `page` pixels fits beside the pages `shown`, by the limits
/// [`SourceManager`](crate::SourceManager) applies. The scene preview asks before it opens a page,
/// so that it takes no room a Program page needs.
pub fn pages_fit(shown: impl IntoIterator<Item = (u32, u32)>, page: (u32, u32)) -> bool {
    admit(shown, page).is_ok()
}

/// Where the browser engine keeps its files, and which port is Bridge's own.
#[derive(Debug, Clone)]
pub struct BrowserSettings {
    /// The browser helper, `moonbase-bridge-browser`.
    #[cfg(target_os = "linux")]
    pub program: crate::HelperProgram,
    /// The folder of the downloaded engine. It may arrive while Bridge runs.
    #[cfg(target_os = "linux")]
    pub engine: crate::EngineFolder,
    /// What came out of trying the engine. Pages wait for it.
    #[cfg(target_os = "linux")]
    pub verdict: crate::EngineVerdict,
    /// A folder for the browser's user data, used by this Bridge only (`{local data}/browser/{port}`).
    pub data_folder: std::path::PathBuf,
    /// The port Bridge listens on. The page rules (S4) keep pages away from it.
    pub bridge_port: u16,
    /// Where the sound of the pages goes. On Windows nothing writes there: `WebView2` hands no sound
    /// over.
    pub sounds: VisualSounds,
}

/// Whether pages have sound, for the mix: filled with the port Bridge listens on, which
/// [`BrowserKey::new`] needs, when the engine that hands the sound over is there. Never emptied.
/// Clones share it.
#[derive(Debug, Clone, Default)]
pub struct PageSound(Arc<OnceLock<u16>>);

impl PageSound {
    /// Pages have sound from now on.
    pub fn turn_on(&self, bridge_port: u16) {
        let _ = self.0.set(bridge_port);
    }

    /// The port of Bridge, or `None` while pages have no sound.
    pub fn port(&self) -> Option<u16> {
        self.0.get().copied()
    }
}

/// The size of the page in pixels. Studio's `browserPageViewport`: an address with the default
/// 500 by 500 uses the output size.
pub fn page_size(source: &BrowserSource, output: (u32, u32)) -> (u32, u32) {
    // Studio's `Math.max(size, 1)`; a fraction rounds, and what is no number is one pixel.
    let whole = |value: f64| -> u32 {
        if !value.is_finite() {
            return 1;
        }
        // Clamped to the range of `u32` first, so the cast is exact.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let whole = value.round().clamp(1.0, f64::from(u32::MAX)) as u32;
        whole
    };
    // Studio's own test of an address (`resolveBrowserPageUrl`), not Bridge's: the same page
    // decides the size in the editor and on Program.
    let uses_output = is_page_address(&source.url)
        && source.width.to_bits() == 500.0_f64.to_bits()
        && source.height.to_bits() == 500.0_f64.to_bits()
        && output.0 > 0
        && output.1 > 0;
    if uses_output {
        output
    } else {
        (whole(source.width), whole(source.height))
    }
}

/// What makes one page. Two sources with equal keys share one page. `audio` is left out so that
/// sound does not reload the page, and `zoom` is ignored.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BrowserKey {
    /// The address.
    pub url: PageAddress,
    /// Page width in pixels.
    pub width: u32,
    /// Page height in pixels.
    pub height: u32,
    /// Reload when the page comes back on screen.
    pub refresh_on_activate: bool,
    /// Reload every this many milliseconds, at least 1000.
    pub interval_ms: Option<u32>,
    /// Skip the cache on reload.
    pub bypass_cache: bool,
}

impl BrowserKey {
    /// The key of `source`, or why its address is refused. `None` when it has no address.
    pub fn new(source: &BrowserSource, output: (u32, u32), bridge_port: u16) -> Option<Result<Self, AddressError>> {
        if source.url.trim().is_empty() {
            return None;
        }
        let (width, height) = page_size(source, output);
        let refresh = &source.refresh_settings;
        // At least a second; no period, or one that is not positive, means never.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let interval_ms = refresh
            .interval_ms
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .map(|ms| ms.round().clamp(1000.0, f64::from(u32::MAX)) as u32);
        Some(check_address(&source.url, bridge_port).map(|url| Self {
            url,
            width,
            height,
            refresh_on_activate: refresh.refresh_on_activate,
            interval_ms,
            bypass_cache: refresh.bypass_cache,
        }))
    }
}

impl BrowserKey {
    /// `unsupported` when a side of the page is larger than [`MAX_PAGE_SIDE`].
    pub fn check_size(&self) -> Result<(), LiveError> {
        if self.width > MAX_PAGE_SIDE || self.height > MAX_PAGE_SIDE {
            return Err(LiveError {
                code: bridge_contract::source_error_code::UNSUPPORTED,
                message: format!("a page may be at most {MAX_PAGE_SIDE} pixels on a side"),
            });
        }
        Ok(())
    }
}

/// The page a browser source of `project` shows, or why it cannot be opened. `None` when it has no
/// address. The renderer and the mix both take the key from here: with a key that differed, the sound
/// would be that of another page.
pub fn page_key(project: &Project, source: &BrowserSource, bridge_port: u16) -> Option<Result<BrowserKey, LiveError>> {
    let output = &project.settings.output_profile;
    let output = (whole_pixels(output.width), whole_pixels(output.height));
    let key = BrowserKey::new(source, output, bridge_port)?;
    Some(
        key.map_err(|error| LiveError {
            code: PAGE_FAILED,
            message: error.to_string(),
        })
        // A page too large is refused here, so that no session is opened and retried every 2 s.
        .and_then(|key| key.check_size().map(|()| key)),
    )
}

/// The page of the browser source `source_id` while a visible element of `scene` shows it.
pub fn scene_page_key(
    project: &Project,
    scene: &Scene,
    source_id: &SourceId,
    bridge_port: u16,
) -> Option<Result<BrowserKey, LiveError>> {
    let SourceKind::Browser(source) = &project.source(source_id)?.kind else {
        return None;
    };
    let shown = scene
        .elements
        .iter()
        .any(|element| element.visibility && element.source_id() == Some(source_id));
    shown.then(|| page_key(project, source, bridge_port)).flatten()
}

/// A size of the output frame in whole pixels.
fn whole_pixels(value: f64) -> u32 {
    // The clamp keeps the cast exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = if value.is_finite() {
        value.round().clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        0
    };
    whole
}

/// What a `ProcessFailed` event of the browser engine means for the page. `kind` is the value of
/// `COREWEBVIEW2_PROCESS_FAILED_KIND`.
///
/// The browser process (0), the renderer of the page (1) and a renderer that does not answer (2)
/// end the page. The GPU process (6) restarts by itself and frames go on, and a utility, helper or
/// sub frame process (3, 4, 5, 7, 8, 9) leaves the page standing.
pub fn process_failure(kind: i32) -> Option<LiveError> {
    let what = match kind {
        0 => "the browser process stopped",
        1 => "the page's process stopped",
        2 => "the page's process does not answer",
        _ => return None,
    };
    Some(LiveError {
        code: BROWSER_CRASHED,
        message: what.to_owned(),
    })
}

impl fmt::Debug for BrowserKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrowserKey")
            .field("url", &self.url)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("refresh_on_activate", &self.refresh_on_activate)
            .field("interval_ms", &self.interval_ms)
            .field("bypass_cache", &self.bypass_cache)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 9473;

    fn source(url: &str, width: f64, height: f64) -> BrowserSource {
        serde_json::from_value(serde_json::json!({
            "url": url,
            "width": width,
            "height": height,
            "refreshSettings": { "intervalMs": null, "refreshOnActivate": false, "bypassCache": false }
        }))
        .expect("source")
    }

    #[test]
    fn a_default_size_page_uses_the_output_size() {
        let output = (1920, 1080);
        // The same cases as Studio's `browserPageViewport` spec.
        assert_eq!(
            page_size(&source("https://streamelements.com/overlay/a/b", 500.0, 500.0), output),
            (1920, 1080)
        );
        assert_eq!(page_size(&source("", 500.0, 500.0), output), (500, 500));
        assert_eq!(
            page_size(
                &source("https://streamlabs.com/alert-box/v3/demo", 800.0, 600.0),
                output
            ),
            (800, 600)
        );
        // An address Studio would not use, and a missing output size, keep the stored size.
        assert_eq!(page_size(&source("/overlay/lab", 500.0, 500.0), output), (500, 500));
        assert_eq!(
            page_size(&source("https://example.com", 500.0, 500.0), (0, 0)),
            (500, 500)
        );
        // Only the pair counts: 500 by 501 is a size the operator chose.
        assert_eq!(
            page_size(&source("https://example.com", 500.0, 501.0), output),
            (500, 501)
        );
        // `Math.max(x, 1)`, and no size that is not a number.
        assert_eq!(page_size(&source("https://example.com", 0.0, -5.0), output), (1, 1));
        assert_eq!(
            page_size(&source("https://example.com", 800.4, 600.6), output),
            (800, 601)
        );
        let mut broken = source("https://example.com", 800.0, 100.0);
        broken.width = f64::NAN;
        assert_eq!(page_size(&broken, output), (1, 100));
    }

    #[test]
    fn a_key_never_prints_the_address() {
        let secret = "https://user:pw@Alerts.Example.com:8443/box/SECRET?token=SECRET#SECRET";
        let source = source(secret, 800.0, 600.0);
        // The key refuses the user, so build the key from the same address without it.
        assert_eq!(
            BrowserKey::new(&source, (1920, 1080), PORT),
            Some(Err(AddressError::Credentials))
        );
        let address =
            check_address("https://Alerts.Example.com:8443/box/SECRET?token=SECRET#SECRET", PORT).expect("ok");
        let key = BrowserKey {
            url: address.clone(),
            width: 800,
            height: 600,
            refresh_on_activate: true,
            interval_ms: Some(5000),
            bypass_cache: false,
        };
        for text in [
            format!("{key:?}"),
            format!("{key:#?}"),
            format!("{address:?}"),
            format!("{:?}", Some(&key)),
            format!("{:?}", crate::SessionKey::Browser(key.clone())),
            format!("{:?}", AddressError::Credentials),
        ] {
            assert!(
                !text.contains("SECRET") && !text.contains("token") && !text.contains("8443"),
                "{text}"
            );
        }
        assert!(format!("{key:?}").contains("https://alerts.example.com"));
        for error in [
            AddressError::Empty,
            AddressError::TooLong,
            AddressError::Whitespace,
            AddressError::Scheme,
            AddressError::Credentials,
            AddressError::Host,
            AddressError::BridgeItself,
        ] {
            assert!(!error.to_string().contains("://"), "{error}");
        }
    }

    #[test]
    fn a_page_side_over_4096_is_unsupported() {
        let key = |width, height| BrowserKey {
            url: check_address("https://example.com/overlay", PORT).expect("address"),
            width,
            height,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        };
        assert!(key(4096, 4096).check_size().is_ok());
        assert!(key(1, 1).check_size().is_ok());
        for (width, height) in [(4097, 100), (100, 4097), (u32::MAX, 1)] {
            let error = key(width, height).check_size().expect_err("too large");
            assert_eq!(error.code, "unsupported");
            assert!(!error.message.contains("example.com"), "{}", error.message);
        }
    }

    #[test]
    fn only_a_lost_browser_or_page_process_fails_the_page() {
        for kind in [0, 1, 2] {
            let error = process_failure(kind).expect("the page is lost");
            assert_eq!(error.code, BROWSER_CRASHED, "kind {kind}");
        }
        // The GPU process restarts by itself: frames go on (trial: kind 6).
        for kind in [3, 4, 5, 6, 7, 8, 9, -1, 100] {
            assert!(process_failure(kind).is_none(), "kind {kind}");
        }
    }

    #[test]
    fn a_key_follows_the_page_and_nothing_else() {
        let mut source = source("https://example.com/a", 800.0, 600.0);
        let key = |source: &BrowserSource| {
            BrowserKey::new(source, (1920, 1080), PORT)
                .expect("address")
                .expect("key")
        };
        let base = key(&source);
        assert_eq!((base.width, base.height, base.interval_ms), (800, 600, None));
        // Sound and zoom do not reload the page.
        source.audio = true;
        source.zoom = 2.0;
        assert_eq!(key(&source), base);
        // An interval below a second is a second, and no interval is none.
        source.refresh_settings.interval_ms = Some(10.0);
        assert_eq!(key(&source).interval_ms, Some(1000));
        source.refresh_settings.interval_ms = Some(0.0);
        assert_eq!(key(&source).interval_ms, None);
        source.refresh_settings.interval_ms = Some(60_000.0);
        assert_eq!(key(&source).interval_ms, Some(60_000));
        source.refresh_settings.interval_ms = None;
        source.refresh_settings.refresh_on_activate = true;
        assert_ne!(key(&source), base);
        source.refresh_settings.refresh_on_activate = false;
        source.refresh_settings.bypass_cache = true;
        assert_ne!(key(&source), base);
        source.refresh_settings.bypass_cache = false;
        source.url = "  ".to_owned();
        assert!(BrowserKey::new(&source, (1920, 1080), PORT).is_none());
    }
}
