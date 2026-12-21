//! `project.sources[]`: what elements draw.

use bridge_contract::{DeviceId, SourceId};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::ids::AssetId;
use crate::tagged::{nested, tagged_union};

/// One source. Elements in many scenes may draw the same source.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// Source id.
    pub id: SourceId,
    /// Name in the source list.
    pub name: String,
    /// Source type and its settings.
    pub kind: SourceKind,
}

#[derive(Deserialize)]
struct SourceBase {
    id: SourceId,
    name: String,
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let base: SourceBase = nested(&value)?;
        Ok(Self {
            id: base.id,
            name: base.name,
            kind: nested(&value)?,
        })
    }
}

/// Source type and its settings.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceKind {
    /// `browser`.
    Browser(BrowserSource),
    /// `camera`.
    Camera(CameraSource),
    /// `screen`.
    Screen(ScreenSource),
    /// `image`.
    Image(AssetSource),
    /// `video`.
    Video(VideoSource),
    /// `text`.
    Text(TextSource),
    /// `shape`.
    Shape(ShapeSource),
    /// `audio`.
    Audio(AudioSource),
    /// `animation`.
    Animation(AnimationSource),
    /// A type this Bridge does not know. Elements that draw it are skipped.
    Unknown {
        /// The `type` string.
        kind: String,
    },
}

tagged_union!(SourceKind, "type", {
    "browser" => Browser(BrowserSource),
    "camera" => Camera(CameraSource),
    "screen" => Screen(ScreenSource),
    "image" => Image(AssetSource),
    "video" => Video(VideoSource),
    "text" => Text(TextSource),
    "shape" => Shape(ShapeSource),
    "audio" => Audio(AudioSource),
    "animation" => Animation(AnimationSource),
});

/// `browser` source.
///
/// `Debug` prints the address as scheme and host only: a page address often holds a secret (an
/// alert box token), and a log line or a panic must never carry it.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSource {
    /// Page address.
    pub url: String,
    /// Page width in pixels.
    pub width: f64,
    /// Page height in pixels.
    pub height: f64,
    /// Page zoom. Studio no longer writes it, and the default is 1.
    #[serde(default = "one")]
    pub zoom: f64,
    /// Mix the page audio.
    #[serde(default)]
    pub audio: bool,
    /// When the page reloads.
    pub refresh_settings: BrowserRefresh,
}

impl std::fmt::Debug for BrowserSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrowserSource")
            .field("url", &address_origin(&self.url))
            .field("width", &self.width)
            .field("height", &self.height)
            .field("zoom", &self.zoom)
            .field("audio", &self.audio)
            .field("refresh_settings", &self.refresh_settings)
            .finish()
    }
}

/// The scheme and host of a page address, for logs: `https://example.com`. User, password, port,
/// path, query and fragment are never part of it, and an address that has no `scheme://host` shape
/// gives `<address>`.
#[must_use]
pub fn address_origin(address: &str) -> String {
    let address = address.trim();
    let Some((scheme, rest)) = address.split_once("://") else {
        return "<address>".to_owned();
    };
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    {
        return "<address>".to_owned();
    }
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    // Everything up to the last `@` is the user and the password.
    let host_and_port = authority.rsplit('@').next().unwrap_or_default();
    let host = if host_and_port.starts_with('[') {
        host_and_port.split_inclusive(']').next().unwrap_or_default()
    } else {
        host_and_port.split(':').next().unwrap_or_default()
    };
    let plain = !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._[]:".contains(&byte));
    if plain {
        format!("{}://{}", scheme.to_ascii_lowercase(), host.to_ascii_lowercase())
    } else {
        "<address>".to_owned()
    }
}

/// `browser.refreshSettings`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserRefresh {
    /// Reload period. Absent means never.
    pub interval_ms: Option<f64>,
    /// Reload when the scene becomes active.
    pub refresh_on_activate: bool,
    /// Skip the cache on reload.
    pub bypass_cache: bool,
}

/// `camera` source.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSource {
    /// Device id from `devices.changed`. Absent until the operator picks a camera.
    pub device_id: Option<DeviceId>,
    /// Capture format the operator asked for.
    pub settings: Option<CameraSourceSettings>,
}

/// `camera.settings`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSourceSettings {
    /// Capture width.
    pub width: Option<f64>,
    /// Capture height.
    pub height: Option<f64>,
    /// Capture frame rate.
    pub frame_rate: Option<f64>,
    /// Microphone tied to the camera.
    pub audio_input_device_id: Option<DeviceId>,
}

/// `screen` source.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenSource {
    /// Display id from `devices.changed`.
    pub display_id: Option<String>,
    /// Capture width.
    pub width: Option<f64>,
    /// Capture height.
    pub height: Option<f64>,
    /// Display or window.
    pub settings: Option<ScreenSourceSettings>,
}

/// `screen.settings`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenSourceSettings {
    /// What is captured.
    pub capture_target: Option<CaptureTarget>,
    /// Title of the window when the operator picked it, for `captureTarget: window`.
    ///
    /// Bridge uses it to find the window again after its application restarted. Absent from
    /// documents written before contract 1.5.
    pub window_title: Option<String>,
}

/// `screen.settings.captureTarget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureTarget {
    /// A whole display.
    Display,
    /// One window.
    Window,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `image` source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSource {
    /// Asset with the picture.
    pub asset_id: AssetId,
}

/// `video` source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoSource {
    /// Asset with the file.
    pub asset_id: AssetId,
    /// Start again at the end.
    #[serde(rename = "loop")]
    pub looping: Option<bool>,
}

/// `text` source.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSource {
    /// Source text. Elements carry their own text in settings.
    pub content: String,
    /// Free-form typography hints.
    pub typography: Option<Map<String, Value>>,
}

/// `shape` source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapeSource {
    /// Shape name, for example `rect`.
    pub shape_kind: String,
    /// CSS fill color.
    pub fill: Option<String>,
    /// CSS outline color.
    pub stroke: Option<String>,
}

/// `audio` source: a file or an input device.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSource {
    /// Audio file.
    pub asset_id: Option<AssetId>,
    /// Input device id from `devices.changed`.
    pub device_id: Option<DeviceId>,
}

/// `animation` source: a GIF, WebP, APNG, or short video played on a trigger.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub struct AnimationSource {
    /// Picture sequence or video.
    pub media_kind: MediaKind,
    /// File format.
    pub format: Option<AnimationFormat>,
    /// Asset with the file.
    pub asset_id: Option<AssetId>,
    /// First frame.
    pub start_frame: u64,
    /// Delay before playback.
    pub start_offset_ms: u64,
    /// Position playback starts from.
    #[serde(default)]
    pub start_position_ms: u64,
    /// Play length. Absent means the whole file.
    pub duration_ms: Option<u64>,
    /// What starts playback.
    pub trigger: AnimationTrigger,
    /// Period for the `interval` trigger.
    pub interval_ms: Option<u64>,
    /// Once or loop.
    #[serde(default)]
    pub playback_mode: PlaybackMode,
    /// Repeats. Absent field means 1, `null` means without end.
    #[serde(default = "one_repeat")]
    pub repeat_count: Option<u32>,
    /// 1 is normal speed.
    #[serde(default = "one")]
    pub playback_rate: f64,
    /// Pause while the element is hidden.
    #[serde(default = "yes")]
    pub pause_on_hide: bool,
    /// Restart when the scene starts.
    #[serde(default)]
    pub reset_on_scene_start: bool,
    /// What the last frame does.
    #[serde(default)]
    pub end_behavior: EndBehavior,
    /// 0 to 1. Bridge does not read it: the sound of an animation has its own mixer channel, and
    /// its volume is the channel's.
    #[serde(default = "one")]
    pub volume: f64,
}

/// `animation.mediaKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaKind {
    /// Picture sequence.
    Gif,
    /// Video file.
    Video,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `animation.format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnimationFormat {
    /// GIF.
    Gif,
    /// Animated WebP.
    Webp,
    /// Animated PNG.
    Apng,
    /// `WebM` video.
    Webm,
    /// MP4 video.
    Mp4,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `animation.trigger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnimationTrigger {
    /// Started by the operator.
    Manual,
    /// When the element becomes active.
    OnActivate,
    /// When the scene starts.
    OnSceneStart,
    /// When the element appears.
    OnAppear,
    /// On a click in Studio.
    OnClick,
    /// After `startOffsetMs`.
    AfterDelay,
    /// Every `intervalMs`.
    Interval,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `animation.playbackMode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaybackMode {
    /// Play `repeatCount` times. Studio's default.
    #[default]
    Once,
    /// Loop until stopped.
    Loop,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `animation.endBehavior`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EndBehavior {
    /// Keep the last frame. Studio's default.
    #[default]
    Hold,
    /// Go back to the first frame.
    Reset,
    /// Hide the element.
    Hide,
    /// Stop on the current frame.
    Stop,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

const fn one() -> f64 {
    1.0
}

#[allow(clippy::unnecessary_wraps)]
const fn one_repeat() -> Option<u32> {
    Some(1)
}

const fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser(url: &str) -> BrowserSource {
        BrowserSource {
            url: url.to_owned(),
            width: 800.0,
            height: 600.0,
            zoom: 1.0,
            audio: false,
            refresh_settings: BrowserRefresh {
                interval_ms: None,
                refresh_on_activate: false,
                bypass_cache: false,
            },
        }
    }

    #[test]
    fn a_browser_source_debug_holds_scheme_and_host_only() {
        let source = browser("https://user:pw@Alerts.Example.com:8443/box/SECRET?token=SECRET#SECRET");
        let text = format!("{source:?}");
        assert!(text.contains("https://alerts.example.com"), "{text}");
        assert!(
            !text.contains("SECRET") && !text.contains("user") && !text.contains("8443"),
            "{text}"
        );
        // The kind that holds it, and the source around it, print the same way.
        let kind = format!("{:?}", SourceKind::Browser(source));
        assert!(!kind.contains("SECRET"), "{kind}");
    }

    #[test]
    fn the_origin_of_an_address_is_scheme_and_host_or_nothing() {
        assert_eq!(address_origin("http://[::1]:9473/x?y"), "http://[::1]");
        assert_eq!(address_origin("not a url SECRET"), "<address>");
        assert_eq!(address_origin("https://exa mple.com/SECRET"), "<address>");
        assert_eq!(address_origin("https://%73ecret.example/"), "<address>");
        assert_eq!(address_origin("https://a@b@host.example/"), "https://host.example");
    }
}
