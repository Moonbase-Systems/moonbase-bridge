//! The rules for a page (docs/stage-10-browser.md, "Rules for the page"): what it may do and may not.
//!
//! The same rules as `browser_guard.rs` sets on Windows. Handlers only cancel or deny, and never
//! hand an address on: Bridge's log gets the scheme and the host (`address_origin`).
//!
//! | Rule | Set by |
//! | --- | --- |
//! | main address, also after a redirect | [`Requests`]: `on_before_browse` with `check_address` |
//! | frames | the same with `check_frame_address` |
//! | Bridge's port | [`Resources`], for every request of a page, a frame or a worker, and `host-resolver-rules` below it, which also stops a `WebSocket` |
//! | new windows | `on_before_popup` in `page.rs`, `on_open_urlfrom_tab` |
//! | downloads | [`Downloads`] |
//! | permissions, screen capture | [`Permissions`] |
//! | other programs | `on_protocol_execution` |
//! | script dialogs, file dialogs, printing, menus, keys | [`ScriptDialogs`], [`FileDialogs`], [`Printing`], [`ContextMenus`], [`Keys`], [`Commands`] |
//! | logins and certificates | [`Requests`] |
//! | user data | a private profile (`engine.rs`), and Bridge empties the folder before the start |

use std::sync::Arc;

use bridge_pages::wire::{LoadFailure, Report};
use bridge_pages::{check_address, check_frame_address, points_at_bridge};
// The macros of `cef` need its traits, and every handler most of its types.
#[allow(clippy::wildcard_imports, reason = "the crate is made to be used like this")]
use cef::*;

use crate::engine::Shared;
use crate::page::Page;

/// Features of Chromium that are off.
const FEATURES_OFF: [&str; 9] = [
    // A page brought back from memory, or loaded ahead, has no `DOMContentLoaded` of its own.
    "BackForwardCache",
    "Prerender2",
    "SpeculationRulesPrefetchFuture",
    // The keys and the notification of the desktop's media player.
    "HardwareMediaKeyHandling",
    "MediaSessionService",
    // Searches the local network for screens to cast to.
    "MediaRouter",
    // Services of Google that a page source has no use for.
    "Translate",
    "OptimizationHints",
    "AutofillServerCommunication",
];

/// What the engine is started with.
pub(crate) fn switches(bridge_port: u16) -> Vec<(&'static str, Option<String>)> {
    let mut switches: Vec<(&'static str, Option<String>)> = [
        // No audio device is opened. The engine plays into nothing, and Bridge gets the sound before
        // that (`Ear` in `page.rs`). `mute-audio` would silence that too.
        "disable-audio-output",
        // The CPU draws the pages. The graphics card belongs to the renderer of Bridge.
        "disable-gpu",
        "disable-gpu-compositing",
        // No calls home, no reports.
        "disable-background-networking",
        "disable-breakpad",
        "disable-component-update",
        "disable-default-apps",
        "disable-domain-reliability",
        "disable-extensions",
        "disable-sync",
        "no-first-run",
        "no-pings",
        "disable-notifications",
        // Refused without a question, and without a window of Chromium's own. A login goes to
        // [`Requests`] instead.
        "deny-permission-prompts",
        "disable-chrome-login-prompt",
        "disable-spell-checking",
    ]
    .into_iter()
    .map(|name| (name, None))
    .collect();
    switches.extend([
        ("autoplay-policy", Some("no-user-gesture-required".to_owned())),
        // No display server: the engine cannot open a window.
        ("ozone-platform", Some("headless".to_owned())),
        // The key ring of the desktop would ask the user for its password.
        ("password-store", Some("basic".to_owned())),
        ("disable-features", Some(FEATURES_OFF.join(","))),
        ("host-resolver-rules", Some(resolver_rules(bridge_port))),
    ]);
    switches
}

/// More switches for a test, from the environment: one that takes a defence of Chromium away shows
/// that the rule behind it holds. A release build has none.
pub(crate) fn test_switches() -> Vec<String> {
    let mut switches = test_words();
    switches.retain(|word| !word.starts_with(MAP_NAME));
    switches
}

/// A word of the tests that is no switch: a name that leads to this computer, as if a name server said so.
const MAP_NAME: &str = "map-name=";

fn test_words() -> Vec<String> {
    if cfg!(debug_assertions) {
        std::env::var("MOONBASE_BROWSER_SWITCHES")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    }
}

/// Below every request of the engine, whatever makes it: no connection to Bridge's port on this
/// computer under a name or a number that means it. A foreign name whose name server says `127.0.0.1` is
/// not seen here: Bridge refuses the host of such a request. The engine writes a host in one form before it looks here, so `127.1` is `127.0.0.1`.
fn resolver_rules(port: u16) -> String {
    [
        "127.*",
        "0.0.0.0",
        "localhost",
        "localhost.",
        "*.localhost",
        "*.localhost.",
        "[::1]",
        "[::]",
        "[::ffff:7f*]",
        "[::ffff:0:0]",
    ]
    .map(|host| format!("MAP {host}:{port} ~NOTFOUND"))
    .into_iter()
    .chain(
        test_words()
            .iter()
            .filter_map(|word| word.strip_prefix(MAP_NAME))
            .map(|name| format!("MAP {name} 127.0.0.1")),
    )
    .collect::<Vec<_>>()
    .join(",")
}

fn address_of(request: Option<&mut Request>) -> String {
    request
        .map(|request| CefString::from(&request.url()).to_string())
        .unwrap_or_default()
}

fn text_of(text: Option<&CefString>) -> String {
    text.map(ToString::to_string).unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------
// Addresses.

// Where a page and its frames go, logins, certificates, and the end of the page's process.
wrap_request_handler! {
    pub(crate) struct Requests {
        page: Arc<Page>,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: i32,
            _is_redirect: i32,
        ) -> i32 {
            let shared = &self.page.shared;
            let address = address_of(request);
            if frame.is_none_or(|frame| frame.is_main() == 1) {
                if check_address(&address, shared.bridge_port).is_err() {
                    shared.refused("a navigation of the page", &address);
                    self.page.failed(LoadFailure::Blocked);
                    return 1;
                }
            } else if !check_frame_address(&address) || points_at_bridge(&address, shared.bridge_port) {
                shared.refused("a navigation of a frame", &address);
                return 1;
            }
            0
        }

        /// A link that asks for another tab.
        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
        ) -> i32 {
            self.page.shared.refused("a new window", &text_of(target_url));
            1
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: i32,
            _is_download: i32,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            Some(Resources::new(self.page.shared.clone()))
        }

        /// No login window, and no login: the request ends with the answer of the server.
        fn auth_credentials(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            _is_proxy: i32,
            _host: Option<&CefString>,
            _port: i32,
            _realm: Option<&CefString>,
            _scheme: Option<&CefString>,
            _callback: Option<&mut AuthCallback>,
        ) -> i32 {
            self.page.shared.refused("a login", &text_of(origin_url));
            0
        }

        /// A wrong certificate ends the request.
        fn on_certificate_error(
            &self,
            _browser: Option<&mut Browser>,
            _cert_error: Errorcode,
            request_url: Option<&CefString>,
            _ssl_info: Option<&mut Sslinfo>,
            _callback: Option<&mut Callback>,
        ) -> i32 {
            self.page.shared.refused("a wrong certificate", &text_of(request_url));
            0
        }

        /// Goes on without one. Not handling this would send the first certificate of the user.
        fn on_select_client_certificate(
            &self,
            _browser: Option<&mut Browser>,
            _is_proxy: i32,
            _host: Option<&CefString>,
            _port: i32,
            _certificates: Option<&[Option<X509Certificate>]>,
            callback: Option<&mut SelectClientCertificateCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.select(None);
            }
            1
        }

        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            _status: TerminationStatus,
            _error_code: i32,
            _error_string: Option<&CefString>,
        ) {
            self.page.tell(&Report::PageGone { page: self.page.id });
        }
    }
}

// The requests that belong to no page: those of service workers. `announce` is for the private
// profile, the last thing a page needs.
wrap_request_context_handler! {
    pub(crate) struct ContextRules {
        shared: Shared,
        announce: bool,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, _request_context: Option<&mut RequestContext>) {
            if self.announce {
                self.shared.out.tell(&Report::Ready);
            }
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: i32,
            _is_download: i32,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            Some(Resources::new(self.shared.clone()))
        }
    }
}

// Every request, on CEF's IO thread, also each step of a redirect.
wrap_resource_request_handler! {
    struct Resources {
        shared: Shared,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let address = address_of(request);
            if points_at_bridge(&address, self.shared.bridge_port) {
                self.shared.refused("a request to Bridge's own port", &address);
                return ReturnValue::CANCEL;
            }
            ReturnValue::CONTINUE
        }

        /// No other program.
        fn on_protocol_execution(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            allow_os_execution: Option<&mut i32>,
        ) {
            self.shared.refused("a link to another program", &address_of(request));
            if let Some(allow) = allow_os_execution {
                *allow = 0;
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Everything that would need a user.

wrap_download_handler! {
    pub(crate) struct Downloads {
        shared: Shared,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> i32 {
            self.shared.refused("a download", &text_of(url));
            0
        }
    }
}

// Everything is denied. Starting a film is not asked for here: `autoplay-policy` allows it.
wrap_permission_handler! {
    pub(crate) struct Permissions {
        shared: Shared,
    }

    impl PermissionHandler {
        /// Camera, microphone and screen.
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            _requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            self.shared
                .refused("the camera, the microphone or the screen", &text_of(requesting_origin));
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }

        fn on_show_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            _prompt_id: u64,
            requesting_origin: Option<&CefString>,
            _requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            self.shared.refused("a permission", &text_of(requesting_origin));
            if let Some(callback) = callback {
                callback.cont(PermissionRequestResult::DENY);
            }
            1
        }
    }
}

wrap_jsdialog_handler! {
    pub(crate) struct ScriptDialogs {
        shared: Shared,
    }

    impl JsdialogHandler {
        /// `alert`, `confirm` and `prompt` return at once, as if the user had closed them.
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            _dialog_type: JsdialogType,
            _message_text: Option<&CefString>,
            _default_prompt_text: Option<&CefString>,
            _callback: Option<&mut JsdialogCallback>,
            suppress_message: Option<&mut i32>,
        ) -> i32 {
            self.shared.refused("a script dialog", &text_of(origin_url));
            if let Some(suppress) = suppress_message {
                *suppress = 1;
            }
            0
        }

        /// A page cannot keep itself open.
        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _message_text: Option<&CefString>,
            _is_reload: i32,
            callback: Option<&mut JsdialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.cont(1, None);
            }
            1
        }
    }
}

wrap_dialog_handler! {
    pub(crate) struct FileDialogs;

    impl DialogHandler {
        fn on_file_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _mode: FileDialogMode,
            _title: Option<&CefString>,
            _default_file_path: Option<&CefString>,
            _accept_filters: Option<&mut CefStringList>,
            _accept_extensions: Option<&mut CefStringList>,
            _accept_descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }
    }
}

wrap_print_handler! {
    pub(crate) struct Printing;

    impl PrintHandler {
        fn on_print_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _has_selection: i32,
            _callback: Option<&mut PrintDialogCallback>,
        ) -> i32 {
            0
        }
    }
}

wrap_context_menu_handler! {
    pub(crate) struct ContextMenus;

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            if let Some(model) = model {
                model.clear();
            }
        }

        fn run_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            _model: Option<&mut MenuModel>,
            _callback: Option<&mut RunContextMenuCallback>,
        ) -> i32 {
            1
        }

        fn on_context_menu_command(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            _command_id: i32,
            _event_flags: EventFlags,
        ) -> i32 {
            1
        }
    }
}

// No keys of the browser. Bridge sends none; this is for keys a page makes up.
wrap_keyboard_handler! {
    pub(crate) struct Keys;

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            _event: Option<&KeyEvent>,
            _os_event: Option<&mut sys::XEvent>,
            _is_keyboard_shortcut: Option<&mut i32>,
        ) -> i32 {
            1
        }
    }
}

// No commands of the browser, developer tools included.
wrap_command_handler! {
    pub(crate) struct Commands;

    impl CommandHandler {
        fn on_chrome_command(
            &self,
            _browser: Option<&mut Browser>,
            _command_id: i32,
            _disposition: WindowOpenDisposition,
        ) -> i32 {
            1
        }
    }
}

// What a page writes to its console goes nowhere: it can hold anything, addresses included.
wrap_display_handler! {
    pub(crate) struct Console;

    impl DisplayHandler {
        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            _message: Option<&CefString>,
            _source: Option<&CefString>,
            _line: i32,
        ) -> i32 {
            1
        }

        fn on_tooltip(&self, _browser: Option<&mut Browser>, _text: Option<&mut CefString>) -> i32 {
            1
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: std::os::raw::c_ulong,
            _type_: CursorType,
            _custom_cursor_info: Option<&CursorInfo>,
        ) -> i32 {
            1
        }
    }
}
