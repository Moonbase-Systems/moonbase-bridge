//! Whether the `WebView2` runtime is installed. Without it Bridge keeps the browser engine off, so a
//! browser source is reported once as `unsupported`.

#![cfg_attr(windows, allow(unsafe_code))]

/// `true` when Windows has an installed `WebView2` runtime (`GetAvailableCoreWebView2BrowserVersionString`
/// with no fixed folder finds a version). Always `false` off Windows.
#[must_use]
pub fn browser_runtime_installed() -> bool {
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
