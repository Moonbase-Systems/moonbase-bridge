//! Linux: cameras through V4L2, screens and windows through the desktop portal and PipeWire,
//! audio through PipeWire.
//!
//! This module only routes. Each area is one submodule that says in its own `*supported`
//! functions whether it is built; until then it answers like a system without it: an empty list,
//! or an `unsupported` [`LiveError`].

mod audio_capture;
mod audio_list;
mod audio_render;
mod browser;
#[cfg(test)]
mod browser_rig;
#[cfg(test)]
mod browser_rules_tests;
#[cfg(test)]
mod browser_tests;
mod camera;
mod cameras;
mod helper_program;
pub(crate) mod hotkeys;
mod page_sound;
mod pipewire_video;
mod portal;
mod portal_dbus;
mod pw_audio;
mod screen;
mod tokens;

pub use browser::{EngineFolder, EngineVerdict};
pub use helper_program::HelperProgram;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

pub(crate) use pw_audio::RealtimeThread;

use bridge_contract::{Device, source_error_code};

use crate::tone_check::OutputVolume;
use crate::{
    AudioKey, AudioOutput, AudioOutputFactory, AudioSession, AudioSessionFactory, AudioSink, BrowserSettings,
    CaptureSupport, DeviceBackend, DeviceError, FeedBuilder, LiveError, LiveSink, LoopbackSource, LoopbackState,
    OutputTarget, ScreenPicker, Session, SessionFactory, SessionKey,
};

/// Where Bridge keeps its files of this system, set by [`configure_state_dir`].
static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps the screen capture permissions in `dir`, and starts asking for the portal, so that a
/// slow one is waited for while Bridge does the rest of its start. Only the first call counts,
/// and only before the first screen is asked for.
pub(crate) fn configure_state_dir(dir: PathBuf) {
    if STATE_DIR.set(dir).is_err() {
        return;
    }
    let asked = std::thread::Builder::new()
        .name("portal-probe".to_owned())
        .spawn(|| broker().info());
    if let Err(error) = asked {
        // The first question for a capture feature asks then.
        tracing::debug!(%error, "cannot ask for the portal ahead of time");
    }
}

/// The one portal of the process, with its tokens.
fn broker() -> &'static Arc<portal::Broker> {
    static BROKER: OnceLock<Arc<portal::Broker>> = OnceLock::new();
    BROKER.get_or_init(|| {
        let file = STATE_DIR.get().map(|dir| dir.join(tokens::FILE_NAME));
        portal::Broker::new(
            Box::new(portal_dbus::DbusPortal::default()),
            tokens::TokenStore::open(file),
            portal::PARK,
        )
    })
}

/// The system's dialog, when there is a portal.
pub(crate) fn screen_picker() -> Option<Arc<dyn ScreenPicker>> {
    screen::pick_supported().then(|| Arc::new(portal::Picker(Arc::clone(broker()))) as Arc<dyn ScreenPicker>)
}

/// What each area can do.
pub(crate) fn capture_support() -> CaptureSupport {
    CaptureSupport {
        screen: screen::screen_supported(),
        window: screen::window_supported(),
        pick: screen::pick_supported(),
        camera: camera::supported(),
        audio: audio_capture::supported(),
    }
}

/// Whether cameras are captured, for [`crate::device_platform`].
pub(crate) const fn cameras_supported() -> bool {
    camera::supported()
}

fn unsupported(message: &str) -> LiveError {
    LiveError {
        code: source_error_code::UNSUPPORTED,
        message: message.to_owned(),
    }
}

/// The device lists of a Linux machine. Displays are not listed: the portal picks them.
#[derive(Debug, Default)]
pub(crate) struct LinuxDevices {
    camera_list: cameras::Cameras,
    audio_list: audio_list::AudioList,
    cameras: Vec<Device>,
    audio: Vec<Device>,
}

impl DeviceBackend for LinuxDevices {
    fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        let cameras = self.camera_list.list();
        let audio = self.audio_list.list();
        self.merge(cameras, audio)
    }
}

impl LinuxDevices {
    /// Joins what each kind answered. A failing kind keeps its previous entries.
    fn merge(
        &mut self,
        cameras: Result<Vec<Device>, DeviceError>,
        audio: Result<Vec<Device>, DeviceError>,
    ) -> Result<Vec<Device>, DeviceError> {
        let mut failures = Vec::new();
        keep("cameras", cameras, &mut self.cameras, &mut failures);
        keep("audio", audio, &mut self.audio, &mut failures);
        // Report only when nothing at all could be read.
        if failures.len() == 2 {
            return Err(DeviceError(failures.join("; ")));
        }
        for failure in &failures {
            tracing::debug!(%failure, "one device kind kept its previous list");
        }
        Ok(self.cameras.iter().chain(&self.audio).cloned().collect())
    }
}

fn keep(what: &str, result: Result<Vec<Device>, DeviceError>, slot: &mut Vec<Device>, failures: &mut Vec<String>) {
    match result {
        Ok(devices) => *slot = devices,
        Err(error) => failures.push(format!("{what}: {}", error.0)),
    }
}

/// Capture sessions of screens, windows and cameras, and web pages.
///
/// The renderer's GPU share is not used: every Linux frame goes through memory. Video files are
/// decoded by the `ffmpeg` factory in front of this one, as on Windows.
#[derive(Debug, Default)]
pub(crate) struct LinuxSessions {
    browser: Option<browser::BrowserHost>,
}

impl LinuxSessions {
    /// Opens web pages too. Without its thread they are unsupported, and the rest works.
    pub(crate) fn with_browser(mut self, settings: BrowserSettings) -> Self {
        match browser::BrowserHost::start(settings, browser::Timing::default()) {
            Ok(host) => self.browser = Some(host),
            Err(error) => tracing::warn!(%error, "the browser thread did not start; no web pages"),
        }
        self
    }
}

pub(crate) use browser::{check_engine, try_engine};

impl SessionFactory for LinuxSessions {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        match key {
            SessionKey::Display { id, cursor } | SessionKey::Window { id, cursor, .. } => {
                screen::open(id, *cursor, &sink)
            }
            SessionKey::Camera { id, request } => camera::open(id, *request, &sink),
            SessionKey::Video(_) => Err(unsupported("video files are not devices")),
            SessionKey::Browser(page) => match &self.browser {
                Some(browser) => browser.open(page, sink),
                None => Err(unsupported("this Bridge has no browser engine")),
            },
        }
    }
}

/// Audio capture sessions: microphones and system audio.
#[derive(Debug)]
pub(crate) struct LinuxAudioSessions {
    state: LoopbackState,
}

impl LinuxAudioSessions {
    pub(crate) fn new(state: LoopbackState) -> Self {
        Self { state }
    }
}

impl AudioSessionFactory for LinuxAudioSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        match key {
            AudioKey::Input { endpoint } => audio_capture::open_input(endpoint, sink),
            AudioKey::System => audio_capture::open_system(sink, &self.state),
            // Files, films and pages have their own factories in front of this one.
            AudioKey::File { .. } | AudioKey::Video(_) | AudioKey::Page(_) => {
                Err(unsupported("this Bridge cannot capture audio yet"))
            }
        }
    }
}

/// Audio outputs.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct LinuxAudioOutputs;

impl AudioOutputFactory for LinuxAudioOutputs {
    fn open(&self, target: &OutputTarget, feed: FeedBuilder) -> Result<Box<dyn AudioOutput>, LiveError> {
        audio_render::open(target, feed)
    }
}

/// Captures what an output plays, for [`crate::open_loopback`].
pub(crate) fn open_loopback(source: LoopbackSource, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
    audio_capture::open_loopback(source, sink)
}

/// The volume of an output, for [`crate::output_volume`].
pub(crate) fn output_volume(endpoint: &str, pid: u32) -> Result<OutputVolume, LiveError> {
    audio_render::volume(endpoint, pid)
}

#[cfg(test)]
mod tests {
    use bridge_contract::DeviceKind;

    use super::*;
    use crate::{BrowserKey, VideoKey};

    fn device(kind: DeviceKind, id: &str) -> Device {
        Device {
            id: id.to_owned().into(),
            kind,
            name: id.to_owned(),
            is_default: false,
            video: None,
            formats: None,
        }
    }

    fn broken() -> Result<Vec<Device>, DeviceError> {
        Err(DeviceError("broken".to_owned()))
    }

    #[test]
    fn a_failing_kind_keeps_its_previous_entries() {
        let mut devices = LinuxDevices::default();
        let camera = device(DeviceKind::Camera, "cam");
        let mic = device(DeviceKind::AudioInput, "mic");
        let first = devices.merge(Ok(vec![camera.clone()]), Ok(vec![mic.clone()])).unwrap();
        assert_eq!(first, vec![camera.clone(), mic.clone()]);
        assert_eq!(devices.merge(broken(), Ok(Vec::new())).unwrap(), vec![camera.clone()]);
        assert_eq!(devices.merge(Ok(Vec::new()), broken()).unwrap(), Vec::new());
    }

    #[test]
    fn the_list_fails_only_when_no_kind_could_be_read() {
        let error = LinuxDevices::default().merge(broken(), broken()).unwrap_err();
        assert_eq!(error.0, "cameras: broken; audio: broken");
    }

    fn video_key() -> VideoKey {
        VideoKey {
            sha256: "ab".repeat(32),
            start_ms: 0,
            end_ms: None,
            looping: false,
            rate_milli: 1000,
            fps: bridge_project::Rate::from_fps(30.0),
            restart_on_activate: false,
            autoplay: true,
            sound: false,
            preview: false,
        }
    }

    fn refusal(key: &SessionKey) -> LiveError {
        let (sink, _source) = LiveSink::new();
        let Err(error) = LinuxSessions::default().open(key, sink) else {
            panic!("opened {key:?}");
        };
        assert_eq!(error.code, source_error_code::UNSUPPORTED, "{key:?}");
        error
    }

    #[test]
    fn a_video_file_is_left_to_the_decoder_in_front() {
        assert_eq!(
            refusal(&SessionKey::Video(video_key())).message,
            "video files are not devices"
        );
    }

    #[test]
    fn a_web_page_is_unsupported() {
        let settings = serde_json::from_value(serde_json::json!({
            "url": "https://example.org",
            "width": 800.0,
            "height": 600.0,
            "refreshSettings": { "intervalMs": null, "refreshOnActivate": false, "bypassCache": false }
        }))
        .unwrap();
        let page = BrowserKey::new(&settings, (1920, 1080), 9473).unwrap().unwrap();
        refusal(&SessionKey::Browser(page));
    }
}
