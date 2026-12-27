//! One page: a browser without a window, its pictures and its documents.
//!
//! The engine draws into its own memory and calls [`RenderHandler::on_paint`] with the whole
//! picture: BGRA, colours already multiplied by alpha, which is what the renderer of Bridge blends.
//! The picture goes into a free slot of the shared memory. With no slot free the picture is dropped,
//! and the page is drawn again when Bridge gives one back, so the last picture of a page that stands
//! still is never lost.
//!
//! What the page plays is taken from the engine before any audio device: [`AudioHandler`] gets it also
//! from a page that is muted, and every page is. It goes to Bridge in packets of 10 ms. The engine
//! begins to hand it over when the page is heard, up to 0.1 s late, and stops two seconds after it fell
//! silent. [`crate::signal`] keeps it going while the mix listens.
//!
//! What a document does is read from the developer tools protocol, inside this process: no port is
//! opened. The messages of one page arrive in one order, so `DOMContentLoaded` always belongs to the
//! document announced last.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bridge_pages::frames::{FrameStore, SLOTS};
use bridge_pages::wire::{
    Level, LoadFailure, MAX_SOUND_FRAMES, PageId, Question, Report, SOUND_CHANNELS, SOUND_RATE, Sound, interleaved,
};
use cef::sys::{cef_channel_layout_t, cef_errorcode_t};
// The macros of `cef` need its traits, and every handler most of its types.
#[allow(clippy::wildcard_imports, reason = "the crate is made to be used like this")]
use cef::*;
use serde_json::Value;

use crate::engine::{Shared, page_closed, private_profile};
use crate::rules;
use crate::signal::{self, Signal};

/// The most pictures a second the engine draws of one page.
const FRAME_RATE: i32 = 60;

/// Frames of one packet of sound: 10 ms.
const SOUND_FRAMES: i32 = 480;

/// Resolves when the page has drawn two frames.
const PAINTED: &str = "new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))";

/// What the handlers of a page share.
#[derive(Debug)]
pub(crate) struct Page {
    pub(crate) id: PageId,
    pub(crate) shared: Shared,
    size: (u32, u32),
    store: FrameStore,
    slots: Mutex<Slots>,
    documents: Mutex<Documents>,
    /// Channels of the sound the engine hands over now.
    channels: AtomicUsize,
    signal: Mutex<Signal>,
}

#[derive(Debug)]
struct Slots {
    free: [bool; SLOTS as usize],
    /// A picture was dropped for want of a slot.
    dropped: bool,
}

#[derive(Debug, Default)]
struct Documents {
    /// Documents of the page so far.
    navigation: u64,
    /// A document was asked for and has not begun.
    awaited: bool,
    /// The engine shows its error page.
    broken: bool,
    /// The message that switches the events on; the address is opened after its answer.
    setup: Option<(i32, String)>,
    asked: HashMap<i32, Question>,
    listening: Listening,
}

/// The script that plays the signal of [`crate::signal`] in every document of the page.
#[derive(Debug, Default)]
struct Listening {
    on: bool,
    /// The message that added the script.
    asked: Option<i32>,
    /// What the engine calls the script.
    script: Option<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Page {
    pub(crate) fn tell(&self, report: &Report) {
        self.shared.out.tell(report);
    }

    pub(crate) fn failed(&self, why: LoadFailure) {
        self.tell(&Report::LoadFailed { page: self.id, why });
    }

    fn paint(&self, picture: &[u8]) {
        let slot = {
            let mut slots = lock(&self.slots);
            let Some(slot) = slots.free.iter().position(|free| *free) else {
                slots.dropped = true;
                return;
            };
            slots.free[slot] = false;
            slot
        };
        // At most `SLOTS`.
        #[allow(clippy::cast_possible_truncation)]
        let number = slot as u8;
        let sent = self.store.write(number, picture).is_ok()
            && self.shared.out.try_tell(&Report::Frame {
                page: self.id,
                slot: number,
            });
        if !sent {
            let mut slots = lock(&self.slots);
            slots.free[slot] = true;
            slots.dropped = true;
        }
    }

    /// A new document of the main frame began.
    fn navigated(&self, error_page: bool) {
        let navigation = {
            let mut documents = lock(&self.documents);
            documents.broken = error_page;
            documents.navigation += 1;
            documents.navigation
        };
        if error_page {
            self.failed(LoadFailure::ErrorPage);
        } else {
            self.tell(&Report::Navigated {
                page: self.id,
                navigation,
            });
        }
    }

    fn dom_loaded(&self) {
        let (navigation, broken) = {
            let documents = lock(&self.documents);
            (documents.navigation, documents.broken)
        };
        if navigation > 0 && !broken {
            self.tell(&Report::DomLoaded {
                page: self.id,
                navigation,
            });
        }
    }
}

/// An open page, on the main thread.
#[derive(Clone)]
pub(crate) struct OpenPage {
    page: Arc<Page>,
    browser: Browser,
    /// Keeps the observer of the developer tools protocol.
    _observer: Option<Registration>,
}

impl OpenPage {
    /// Makes the browser. The address is opened when the events of its documents are switched on.
    pub(crate) fn open(id: PageId, url: String, size: (u32, u32), store: FrameStore, shared: &Shared) -> Option<Self> {
        let page = Arc::new(Page {
            id,
            shared: shared.clone(),
            size,
            store,
            slots: Mutex::new(Slots {
                free: [true; SLOTS as usize],
                dropped: false,
            }),
            documents: Mutex::default(),
            channels: AtomicUsize::new(0),
            signal: Mutex::default(),
        });
        let window = WindowInfo {
            bounds: whole(size),
            ..WindowInfo::default().set_as_windowless(0)
        };
        let settings = BrowserSettings {
            windowless_frame_rate: FRAME_RATE,
            // Transparent where the page draws nothing.
            background_color: 0,
            javascript_close_windows: State::DISABLED,
            javascript_access_clipboard: State::DISABLED,
            javascript_dom_paste: State::DISABLED,
            ..Default::default()
        };
        // Never without: the engine would take its profile on disk.
        let mut profile = private_profile()?;
        let browser = cef::browser_host_create_browser_sync(
            Some(&window),
            Some(&mut PageClient::new(Arc::clone(&page))),
            Some(&CefString::from("about:blank")),
            Some(&settings),
            None,
            Some(&mut profile),
        )?;
        let host = browser.host()?;
        // Its sound reaches Bridge all the same ([`Ear`]).
        host.set_audio_muted(1);
        let observer = host.add_dev_tools_message_observer(Some(&mut Observer::new(Arc::clone(&page))));
        let message = host.execute_dev_tools_method(0, Some(&CefString::from("Page.enable")), None);
        if message == 0 {
            host.close_browser(1);
            return None;
        }
        lock(&page.documents).setup = Some((message, url));
        Some(Self {
            page,
            browser,
            _observer: observer,
        })
    }

    pub(crate) fn reload(&self, bypass_cache: bool) {
        lock(&self.page.documents).awaited = true;
        if bypass_cache {
            self.browser.reload_ignore_cache();
        } else {
            self.browser.reload();
        }
    }

    pub(crate) fn close(&self) {
        if let Some(host) = self.browser.host() {
            host.close_browser(1);
        }
    }

    pub(crate) fn release(&self, slot: u8) {
        let draw = {
            let mut slots = lock(&self.page.slots);
            if let Some(free) = slots.free.get_mut(usize::from(slot)) {
                *free = true;
            }
            std::mem::take(&mut slots.dropped)
        };
        if draw {
            self.repaint();
        }
    }

    pub(crate) fn repaint(&self) {
        if let Some(host) = self.browser.host() {
            host.invalidate(PaintElementType::VIEW);
        }
    }

    /// Starts or ends the signal that keeps the sound of the page coming, in this document and in
    /// every later one.
    pub(crate) fn listen(&self, on: bool) {
        let old = {
            let listening = &mut lock(&self.page.documents).listening;
            if listening.on == on {
                return;
            }
            listening.on = on;
            listening.asked = None;
            listening.script.take()
        };
        if let Some(script) = old {
            self.forget_script(&script);
        }
        let message = self.add_script(if on { signal::START } else { signal::STOP });
        lock(&self.page.documents).listening.asked = message;
    }

    /// Runs `script` now and at the beginning of every later document, in a world of its own: the page
    /// sees nothing of it.
    fn add_script(&self, script: &str) -> Option<i32> {
        let mut parameters = cef::dictionary_value_create()?;
        parameters.set_string(Some(&"source".into()), Some(&script.into()));
        parameters.set_string(Some(&"worldName".into()), Some(&signal::WORLD.into()));
        parameters.set_bool(Some(&"runImmediately".into()), 1);
        self.execute("Page.addScriptToEvaluateOnNewDocument", &mut parameters)
    }

    fn forget_script(&self, script: &str) {
        if let Some(mut parameters) = cef::dictionary_value_create() {
            parameters.set_string(Some(&"identifier".into()), Some(&script.into()));
            self.execute("Page.removeScriptToEvaluateOnNewDocument", &mut parameters);
        }
    }

    pub(crate) fn ask(&self, question: Question) {
        let script = match question {
            Question::Script => "0",
            Question::Painted => PAINTED,
        };
        let message = cef::dictionary_value_create().and_then(|mut parameters| {
            parameters.set_string(Some(&"expression".into()), Some(&script.into()));
            parameters.set_bool(Some(&"awaitPromise".into()), 1);
            parameters.set_bool(Some(&"returnByValue".into()), 1);
            self.execute("Runtime.evaluate", &mut parameters)
        });
        match message {
            Some(message) => {
                lock(&self.page.documents).asked.insert(message, question);
            }
            None => self.page.tell(&Report::Answer {
                page: self.page.id,
                question,
                done: false,
            }),
        }
    }

    /// The number of the message, or `None` when it was not sent. The answer never comes before this
    /// returns: it needs the main thread.
    fn execute(&self, method: &str, parameters: &mut DictionaryValue) -> Option<i32> {
        let host = self.browser.host()?;
        let message = host.execute_dev_tools_method(0, Some(&method.into()), Some(parameters));
        (message != 0).then_some(message)
    }
}

fn whole((width, height): (u32, u32)) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: i32::try_from(width).unwrap_or(i32::MAX),
        height: i32::try_from(height).unwrap_or(i32::MAX),
    }
}

// ------------------------------------------------------------------------------------------------
// The handlers, as CEF sees them.

wrap_client! {
    struct PageClient {
        page: Arc<Page>,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(Painter::new(Arc::clone(&self.page)))
        }

        fn audio_handler(&self) -> Option<AudioHandler> {
            Some(Ear::new(Arc::clone(&self.page)))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(Life::new(Arc::clone(&self.page)))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(Loads::new(Arc::clone(&self.page)))
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(rules::Requests::new(Arc::clone(&self.page)))
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(rules::Downloads::new(self.page.shared.clone()))
        }

        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(rules::Permissions::new(self.page.shared.clone()))
        }

        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(rules::ScriptDialogs::new(self.page.shared.clone()))
        }

        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(rules::FileDialogs::new())
        }

        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(rules::ContextMenus::new())
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(rules::Keys::new())
        }

        fn command_handler(&self) -> Option<CommandHandler> {
            Some(rules::Commands::new())
        }

        fn print_handler(&self) -> Option<PrintHandler> {
            Some(rules::Printing::new())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(rules::Console::new())
        }
    }
}

wrap_render_handler! {
    struct Painter {
        page: Arc<Page>,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                *rect = whole(self.page.size);
            }
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, screen_info: Option<&mut ScreenInfo>) -> i32 {
            let Some(info) = screen_info else {
                return 0;
            };
            // One pixel of the page is one pixel of the picture, whatever the desktop's scale is.
            info.device_scale_factor = 1.0;
            info.depth = 24;
            info.depth_per_component = 8;
            info.is_monochrome = 0;
            info.rect = whole(self.page.size);
            info.available_rect = whole(self.page.size);
            1
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            let size = whole(self.page.size);
            // An open drop-down list is drawn on its own; a page nobody can click has none.
            if type_ != PaintElementType::VIEW || buffer.is_null() || (width, height) != (size.width, size.height) {
                return;
            }
            let bytes = self.page.size.0 as usize * self.page.size.1 as usize * 4;
            // SAFETY: the engine gives `width * height * 4` bytes, valid until this call returns, and
            // the size was compared with the page's just now.
            let picture = unsafe { std::slice::from_raw_parts(buffer, bytes) };
            self.page.paint(picture);
        }
    }
}

wrap_audio_handler! {
    struct Ear {
        page: Arc<Page>,
    }

    impl AudioHandler {
        fn audio_parameters(&self, _browser: Option<&mut Browser>, params: Option<&mut AudioParameters>) -> i32 {
            let Some(params) = params else {
                return 0;
            };
            params.channel_layout = cef_channel_layout_t::CEF_CHANNEL_LAYOUT_STEREO.into();
            params.sample_rate = SOUND_RATE.cast_signed();
            params.frames_per_buffer = SOUND_FRAMES;
            1
        }

        fn on_audio_stream_started(
            &self,
            _browser: Option<&mut Browser>,
            _params: Option<&AudioParameters>,
            channels: i32,
        ) {
            self.page
                .channels
                .store(usize::try_from(channels).unwrap_or(0), Ordering::Relaxed);
            let out = &self.page.shared.out;
            out.log(Level::Debug, format!("the sound of page {} begins", self.page.id));
        }

        fn on_audio_stream_stopped(&self, _browser: Option<&mut Browser>) {
            let out = &self.page.shared.out;
            out.log(Level::Debug, format!("the sound of page {} pauses", self.page.id));
        }

        fn on_audio_stream_packet(
            &self,
            _browser: Option<&mut Browser>,
            data: *mut *const f32,
            frames: i32,
            _pts: i64,
        ) {
            let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
            let channels = self.page.channels.load(Ordering::Relaxed).min(SOUND_CHANNELS);
            let frames = usize::try_from(frames).unwrap_or(0);
            if data.is_null() || channels == 0 || frames == 0 || frames > MAX_SOUND_FRAMES {
                return;
            }
            // SAFETY: the engine gives one pointer for each channel it announced, `channels` or more of
            // them, each to `frames` samples, all valid until this call returns.
            let planes: Vec<&[f32]> = unsafe {
                std::slice::from_raw_parts(data, channels)
                    .iter()
                    .filter(|plane| !plane.is_null())
                    .map(|plane| std::slice::from_raw_parts(*plane, frames))
                    .collect()
            };
            // The packet is full now, so its first frame played its own length ago.
            let now_ns = u64::try_from(std::time::Duration::try_from(now).unwrap_or_default().as_nanos()).unwrap_or(0);
            let length_ns = frames as u64 * 1_000_000_000 / u64::from(SOUND_RATE);
            let mut samples = interleaved(&planes);
            lock(&self.page.signal).remove(&mut samples);
            self.page.shared.out.sound(&Sound {
                page: self.page.id,
                played_ns: now_ns.saturating_sub(length_ns),
                samples,
            });
        }

        fn on_audio_stream_error(&self, _browser: Option<&mut Browser>, message: Option<&CefString>) {
            // Also the ordinary end, when the page closes.
            let why = message.map(ToString::to_string).unwrap_or_default();
            self.page
                .shared
                .out
                .log(Level::Debug, format!("the sound of a page ended: {why}"));
        }
    }
}

wrap_life_span_handler! {
    struct Life {
        page: Arc<Page>,
    }

    impl LifeSpanHandler {
        /// No new windows.
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut i32>,
        ) -> i32 {
            let address = target_url.map(ToString::to_string).unwrap_or_default();
            self.page.shared.refused("a new window", &address);
            1
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            page_closed(self.page.id);
        }
    }
}

wrap_load_handler! {
    struct Loads {
        page: Arc<Page>,
    }

    impl LoadHandler {
        fn on_load_start(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            if frame.is_some_and(|frame| frame.is_main() == 1) {
                lock(&self.page.documents).awaited = false;
            }
        }

        /// The end of a load that brought no document: a download, or an answer without a page.
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: i32,
            _can_go_back: i32,
            _can_go_forward: i32,
        ) {
            if is_loading == 0 && std::mem::take(&mut lock(&self.page.documents).awaited) {
                self.page.failed(LoadFailure::Network);
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            _error_text: Option<&CefString>,
            _failed_url: Option<&CefString>,
        ) {
            // A navigation that another one replaced is no failure.
            let replaced = error_code == Errorcode::from(cef_errorcode_t::ERR_ABORTED);
            if !replaced && frame.is_some_and(|frame| frame.is_main() == 1) {
                self.page.shared.out.log(
                    Level::Debug,
                    format!("a page did not load, code {}", error_code.get_raw()),
                );
                self.page.failed(LoadFailure::Network);
            }
        }
    }
}

wrap_task! {
    struct GoTo {
        frame: Frame,
        address: String,
    }

    impl Task {
        fn execute(&self) {
            self.frame.load_url(Some(&CefString::from(self.address.as_str())));
        }
    }
}

wrap_dev_tools_message_observer! {
    struct Observer {
        page: Arc<Page>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            browser: Option<&mut Browser>,
            message_id: i32,
            success: i32,
            result: Option<&[u8]>,
        ) {
            let (address, question) = {
                let mut documents = lock(&self.page.documents);
                let address = documents
                    .setup
                    .take_if(|(message, _)| *message == message_id)
                    .map(|(_, address)| address);
                documents.awaited |= address.is_some();
                if documents.listening.asked.take_if(|asked| *asked == message_id).is_some() {
                    documents.listening.script = result
                        .and_then(|result| serde_json::from_slice::<Value>(result).ok())
                        .and_then(|result| Some(result.get("identifier")?.as_str()?.to_owned()));
                }
                (address, documents.asked.remove(&message_id))
            };
            if let Some(address) = address {
                match browser.and_then(|browser| browser.main_frame()) {
                    // Later: the engine does not take a navigation from inside this handler.
                    Some(frame) if success == 1 => {
                        post_task(ThreadId::UI, Some(&mut GoTo::new(frame, address)));
                    }
                    _ => self.page.failed(LoadFailure::Create),
                }
            }
            if let Some(question) = question {
                let threw = result
                    .and_then(|result| serde_json::from_slice::<Value>(result).ok())
                    .is_none_or(|result| result.get("exceptionDetails").is_some());
                self.page.tell(&Report::Answer {
                    page: self.page.id,
                    question,
                    done: success == 1 && !threw,
                });
            }
        }

        fn on_dev_tools_event(
            &self,
            _browser: Option<&mut Browser>,
            method: Option<&CefString>,
            params: Option<&[u8]>,
        ) {
            match method.map(ToString::to_string).as_deref() {
                Some("Page.frameNavigated") => {
                    let event = params.and_then(|params| serde_json::from_slice::<Value>(params).ok());
                    let frame = event.as_ref().and_then(|event| event.get("frame"));
                    if let Some(frame) = frame
                        && frame.get("parentId").is_none()
                        && lock(&self.page.documents).setup.is_none()
                    {
                        self.page.navigated(frame.get("unreachableUrl").is_some());
                    }
                }
                Some("Page.domContentEventFired") => self.page.dom_loaded(),
                _ => {}
            }
        }
    }
}
