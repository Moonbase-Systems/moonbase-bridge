//! The rules for a page (docs/stage-10-browser.md): what a page may do and may not do.
//!
//! [`protect`] is called once for every page, before it navigates, on the browser thread. A rule
//! that cannot be set fails it, and a page that fails here does not open: popups, downloads,
//! permissions, navigation and the request filter are all needed. `SmartScreen` is not touched.
//!
//! Handlers only cancel or deny, and they never print an address: a log line holds the scheme and
//! the host (`bridge_project::address_origin`).
//!
//! What a page may do:
//!
//! | Rule | Set by |
//! | --- | --- |
//! | main address | `NavigationStarting`: `check_address`, so redirects count too |
//! | frames | `FrameNavigationStarting`: `http(s)`, `about:`, `data:`, `blob:` |
//! | popups | `NewWindowRequested`: handled, no window |
//! | downloads | `DownloadStarting`: cancelled and handled |
//! | permissions | `PermissionRequested`: deny, except autoplay |
//! | frames | their own permission and screen capture events, also in frames of frames |
//! | screen capture | `ScreenCaptureStarting`: cancelled |
//! | other programs | `LaunchingExternalUriScheme`: cancelled |
//! | script dialogs | `AreDefaultScriptDialogsEnabled` off |
//! | logins and certificates | basic login, client certificate, server certificate error: cancelled |
//! | Bridge's port | `WebResourceRequested` for every address and source kind: 403 |
//! | other features | dev tools, host objects, web messages, context menu, browser keys, autofill, password saving, error page: off |
//! | user data | InPrivate controller, folder emptied at the start of the browser thread |
//! | crash dumps | `IsCustomCrashReportingEnabled`: kept on this PC |

use std::rc::Rc;
#[cfg(test)]
use std::sync::{Arc, Mutex};

use bridge_project::address_origin;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, COREWEBVIEW2_PERMISSION_STATE_ALLOW,
    COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL, ICoreWebView2,
    ICoreWebView2_4, ICoreWebView2_5, ICoreWebView2_10, ICoreWebView2_14, ICoreWebView2_18, ICoreWebView2_22,
    ICoreWebView2_27, ICoreWebView2CreateCoreWebView2CompositionControllerCompletedHandler, ICoreWebView2Environment,
    ICoreWebView2Environment10, ICoreWebView2EnvironmentOptions, ICoreWebView2Frame, ICoreWebView2Frame3,
    ICoreWebView2Frame6, ICoreWebView2Frame7, ICoreWebView2Settings3, ICoreWebView2Settings4,
};
use webview2_com::{
    BasicAuthenticationRequestedEventHandler, ClientCertificateRequestedEventHandler, CoreWebView2EnvironmentOptions,
    DownloadStartingEventHandler, FrameChildFrameCreatedEventHandler, FrameCreatedEventHandler,
    FramePermissionRequestedEventHandler, FrameScreenCaptureStartingEventHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ScreenCaptureStartingEventHandler, ServerCertificateErrorDetectedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::IStream;
use windows::core::{PWSTR, w};

use bridge_pages::points_at_bridge;

use crate::browser::{check_address, check_frame_address};

/// What the rules need to know about the page and about Bridge.
pub(super) struct Rules {
    /// The port Bridge listens on: no page may reach it.
    pub(super) bridge_port: u16,
    /// Called when a navigation of the main page is refused. A page that cannot navigate to its
    /// own address has nothing to show.
    pub(super) main_blocked: Rc<dyn Fn()>,
}

/// The options of the environment: the arguments of the browser, and crash dumps that stay on
/// this PC.
pub(super) fn environment_options(arguments: &str) -> ICoreWebView2EnvironmentOptions {
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: the options object is not shared yet.
    unsafe {
        options.set_additional_browser_arguments(arguments.to_owned());
        options.set_is_custom_crash_reporting_enabled(true);
    }
    options.into()
}

/// Asks for the controller of a page, in private mode: no cookies, logins or history are kept.
pub(super) fn request_controller(
    environment: &ICoreWebView2Environment,
    window: HWND,
    handler: &ICoreWebView2CreateCoreWebView2CompositionControllerCompletedHandler,
) -> windows::core::Result<()> {
    use windows::core::Interface;
    let environment: ICoreWebView2Environment10 = environment.cast()?;
    // SAFETY: plain calls; the window is ours and the handler is kept by the runtime.
    unsafe {
        let options = environment.CreateCoreWebView2ControllerOptions()?;
        options.SetIsInPrivateModeEnabled(true)?;
        environment.CreateCoreWebView2CompositionControllerWithOptions(window, &options, handler)
    }
}

// ------------------------------------------------------------------------------------------------
// The rules of one page.

/// Sets every rule on one page. Any that cannot be set fails the call.
pub(super) fn protect(
    webview: &ICoreWebView2,
    environment: &ICoreWebView2Environment,
    rules: &Rules,
) -> windows::core::Result<()> {
    features_off(webview)?;
    navigation(webview, rules)?;
    popups_and_downloads(webview)?;
    permissions(webview)?;
    frames(webview)?;
    programs_and_screens(webview)?;
    logins_and_certificates(webview)?;
    bridges_port(webview, environment, rules.bridge_port)
}

/// The text of a string the runtime gives.
fn read(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut value = PWSTR::null();
    let _ = get(&raw mut value);
    if value.is_null() {
        String::new()
    } else {
        take_pwstr(value)
    }
}

/// Dev tools, host objects, web messages, context menu, browser keys, autofill, password saving, the
/// built in error page and script dialogs: off.
fn features_off(webview: &ICoreWebView2) -> windows::core::Result<()> {
    use windows::core::Interface;
    // SAFETY: plain calls on the settings of this page.
    unsafe {
        let settings = webview.Settings()?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings
            .cast::<ICoreWebView2Settings3>()?
            .SetAreBrowserAcceleratorKeysEnabled(false)?;
        let more = settings.cast::<ICoreWebView2Settings4>()?;
        more.SetIsGeneralAutofillEnabled(false)?;
        more.SetIsPasswordAutosaveEnabled(false)?;
    }
    Ok(())
}

/// The main page and its frames.
fn navigation(webview: &ICoreWebView2, rules: &Rules) -> windows::core::Result<()> {
    let mut token = 0_i64;
    let (port, blocked) = (rules.bridge_port, Rc::clone(&rules.main_blocked));
    let main = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        // SAFETY: plain calls on the event arguments.
        unsafe {
            let uri = read(|value| args.Uri(value));
            if check_address(&uri, port).is_err() {
                tracing::warn!(address = %address_origin(&uri), "a navigation of the page was refused");
                args.SetCancel(true)?;
                blocked();
            }
        }
        Ok(())
    }));
    let frames = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        // SAFETY: plain calls on the event arguments.
        unsafe {
            let uri = read(|value| args.Uri(value));
            if !check_frame_address(&uri) || points_at_bridge(&uri, port) {
                tracing::warn!(address = %address_origin(&uri), "a navigation of a frame was refused");
                args.SetCancel(true)?;
            }
        }
        Ok(())
    }));
    // SAFETY: the handlers are kept by the runtime, and the token is valid for writes.
    unsafe {
        webview.add_NavigationStarting(&main, &raw mut token)?;
        webview.add_FrameNavigationStarting(&frames, &raw mut token)?;
    }
    Ok(())
}

fn popups_and_downloads(webview: &ICoreWebView2) -> windows::core::Result<()> {
    use windows::core::Interface;
    let mut token = 0_i64;
    let popups = NewWindowRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain call on the event arguments.
            unsafe { args.SetHandled(true)? };
        }
        Ok(())
    }));
    let downloads = DownloadStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain calls on the event arguments.
            unsafe {
                args.SetCancel(true)?;
                args.SetHandled(true)?;
            }
        }
        Ok(())
    }));
    // SAFETY: the handlers are kept by the runtime, and the token is valid for writes.
    unsafe {
        webview.add_NewWindowRequested(&popups, &raw mut token)?;
        webview
            .cast::<ICoreWebView2_4>()?
            .add_DownloadStarting(&downloads, &raw mut token)?;
    }
    Ok(())
}

/// Everything is denied but autoplay.
fn permissions(webview: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = 0_i64;
    let handler = PermissionRequestedEventHandler::create(Box::new(|_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
        // SAFETY: plain calls on the event arguments.
        unsafe {
            args.PermissionKind(&raw mut kind)?;
            args.SetState(if kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
                COREWEBVIEW2_PERMISSION_STATE_ALLOW
            } else {
                COREWEBVIEW2_PERMISSION_STATE_DENY
            })?;
        }
        Ok(())
    }));
    // SAFETY: the handler is kept by the runtime, and the token is valid for writes.
    unsafe { webview.add_PermissionRequested(&handler, &raw mut token) }
}

/// A frame asks for permissions and for the screen on its own events, and only a frame that has no
/// handler of its own leaves the question to the page. Every frame, and every frame in a frame, gets
/// the same answers as the page.
fn frames(webview: &ICoreWebView2) -> windows::core::Result<()> {
    use windows::core::Interface;
    // The first one that needs a recent runtime: the rest of the frame events come with it.
    let webview = webview.cast::<ICoreWebView2_4>()?;
    let mut token = 0_i64;
    let created = FrameCreatedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain call on the event arguments.
            hook_frame(&unsafe { args.Frame()? })?;
        }
        Ok(())
    }));
    // SAFETY: the handler is kept by the runtime, and the token is valid for writes.
    unsafe { webview.add_FrameCreated(&created, &raw mut token) }
}

fn hook_frame(frame: &ICoreWebView2Frame) -> windows::core::Result<()> {
    use windows::core::Interface;
    let mut token = 0_i64;
    let permissions = FramePermissionRequestedEventHandler::create(Box::new(|_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
        // SAFETY: plain calls on the event arguments.
        unsafe {
            args.PermissionKind(&raw mut kind)?;
            args.SetState(if kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
                COREWEBVIEW2_PERMISSION_STATE_ALLOW
            } else {
                COREWEBVIEW2_PERMISSION_STATE_DENY
            })?;
        }
        Ok(())
    }));
    let screens = FrameScreenCaptureStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain calls on the event arguments.
            unsafe {
                args.SetCancel(true)?;
                args.SetHandled(true)?;
            }
        }
        Ok(())
    }));
    let children = FrameChildFrameCreatedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain call on the event arguments.
            hook_frame(&unsafe { args.Frame()? })?;
        }
        Ok(())
    }));
    // SAFETY: the handlers are kept by the runtime, and the token is valid for writes.
    unsafe {
        frame
            .cast::<ICoreWebView2Frame3>()?
            .add_PermissionRequested(&permissions, &raw mut token)?;
        frame
            .cast::<ICoreWebView2Frame6>()?
            .add_ScreenCaptureStarting(&screens, &raw mut token)?;
        frame
            .cast::<ICoreWebView2Frame7>()?
            .add_FrameCreated(&children, &raw mut token)?;
    }
    Ok(())
}

/// Screen capture and other programs.
fn programs_and_screens(webview: &ICoreWebView2) -> windows::core::Result<()> {
    use windows::core::Interface;
    let mut token = 0_i64;
    let screens = ScreenCaptureStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain calls on the event arguments.
            unsafe {
                args.SetCancel(true)?;
                args.SetHandled(true)?;
            }
        }
        Ok(())
    }));
    let programs = LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain call on the event arguments.
            unsafe { args.SetCancel(true)? };
        }
        Ok(())
    }));
    // SAFETY: the handlers are kept by the runtime, and the token is valid for writes.
    unsafe {
        webview
            .cast::<ICoreWebView2_27>()?
            .add_ScreenCaptureStarting(&screens, &raw mut token)?;
        webview
            .cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(&programs, &raw mut token)?;
    }
    Ok(())
}

/// Logins, client certificates and bad certificates.
fn logins_and_certificates(webview: &ICoreWebView2) -> windows::core::Result<()> {
    use windows::core::Interface;
    let mut token = 0_i64;
    let logins = BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain call on the event arguments.
            unsafe { args.SetCancel(true)? };
        }
        Ok(())
    }));
    let client = ClientCertificateRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain calls on the event arguments.
            unsafe {
                args.SetCancel(true)?;
                args.SetHandled(true)?;
            }
        }
        Ok(())
    }));
    let server = ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: plain call on the event arguments.
            unsafe { args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)? };
        }
        Ok(())
    }));
    // SAFETY: the handlers are kept by the runtime, and the token is valid for writes.
    unsafe {
        webview
            .cast::<ICoreWebView2_10>()?
            .add_BasicAuthenticationRequested(&logins, &raw mut token)?;
        webview
            .cast::<ICoreWebView2_5>()?
            .add_ClientCertificateRequested(&client, &raw mut token)?;
        webview
            .cast::<ICoreWebView2_14>()?
            .add_ServerCertificateErrorDetected(&server, &raw mut token)?;
    }
    Ok(())
}

/// Every request of the page, of every kind (a document, a frame, a worker) and to every address,
/// is looked at, and one to Bridge's port gets a 403. The filter is wider than "loopback names":
/// the check reads the host the way a browser does, so `127.1` and `2130706433` count.
fn bridges_port(
    webview: &ICoreWebView2,
    environment: &ICoreWebView2Environment,
    port: u16,
) -> windows::core::Result<()> {
    use windows::core::Interface;
    let environment = environment.clone();
    let mut token = 0_i64;
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        // SAFETY: plain calls on the event arguments and the environment.
        unsafe {
            let uri = read(|value| args.Request()?.Uri(value));
            if points_at_bridge(&uri, port) {
                tracing::warn!(address = %address_origin(&uri), "a request to Bridge's own port was refused");
                let response = environment.CreateWebResourceResponse(None::<&IStream>, 403, w!("Forbidden"), w!(""))?;
                args.SetResponse(&response)?;
            }
        }
        Ok(())
    }));
    // SAFETY: the handler is kept by the runtime, and the token is valid for writes.
    unsafe {
        webview.add_WebResourceRequested(&handler, &raw mut token)?;
        webview
            .cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------------
// For the tests.

/// A hook of the tests, run right after [`protect`] on the browser thread.
#[cfg(test)]
pub(super) type Backstop = Arc<dyn Fn(&ICoreWebView2) -> windows::core::Result<()> + Send + Sync>;

#[cfg(test)]
pub(super) static BACKSTOP: Mutex<Option<Backstop>> = Mutex::new(None);

#[cfg(test)]
pub(super) fn backstop(webview: &ICoreWebView2) -> windows::core::Result<()> {
    let hook = BACKSTOP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match hook {
        Some(hook) => hook(webview),
        None => Ok(()),
    }
}
