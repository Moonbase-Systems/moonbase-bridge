//! Whether the browser engine can run: the installed `WebView2` runtime on Windows, the downloaded
//! engine and its helper on Linux. Without it Bridge keeps browser sources off, and each one is
//! reported once as `unsupported`.

#![cfg_attr(windows, allow(unsafe_code))]

#[cfg(not(target_os = "linux"))]
use bridge_contract::source_error_code::UNSUPPORTED;

use crate::browser::BrowserSettings;
use crate::live::LiveError;

/// `Ok` when web pages can be shown, else why not, for the log. On Linux it starts the helper for a
/// moment, so ask once.
pub fn check_browser_engine(settings: &BrowserSettings) -> Result<(), LiveError> {
    #[cfg(target_os = "linux")]
    {
        crate::linux::check_engine(settings)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = settings;
        if runtime_installed() {
            Ok(())
        } else {
            Err(LiveError {
                code: UNSUPPORTED,
                message: "no WebView2 runtime".to_owned(),
            })
        }
    }
}

/// Starts the engine in `folder` beside the one in use, and says why it does not work. It may take a
/// minute and a half.
#[cfg(target_os = "linux")]
pub fn try_browser_engine(settings: &BrowserSettings, folder: &std::path::Path) -> Result<(), LiveError> {
    crate::linux::try_engine(settings, folder)
}

/// Whether Windows has an installed `WebView2` runtime (`GetAvailableCoreWebView2BrowserVersionString`
/// with no fixed folder finds a version). Never on other systems.
#[cfg(not(target_os = "linux"))]
fn runtime_installed() -> bool {
    #[cfg(windows)]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows_core::{PCWSTR, PWSTR};

        let mut version = PWSTR::null();
        // SAFETY: `version` is a valid out pointer; a version string it receives is freed below.
        let found = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &raw mut version) };
        let present = found.is_ok() && !version.is_null();
        if !version.is_null() {
            // SAFETY: the loader allocated the string with `CoTaskMemAlloc`.
            unsafe { CoTaskMemFree(Some(version.0.cast_const().cast())) };
        }
        present
    }
    #[cfg(not(windows))]
    {
        false
    }
}
