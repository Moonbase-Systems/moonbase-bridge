//! Read-only model of the Moonbase Studio project file (`ProjectFile`).
//!
//! Studio owns the document (ADR-004). Bridge receives it in `session.load` and
//! `project.update` and reads it with [`parse`]. Nothing here writes it back.
//!
//! - Unknown fields are ignored. Studio adds fields faster than Bridge.
//! - An unknown `type` of an element, source, effect, or transition, an unknown background or
//!   asset location `kind`, and an unknown value of a plain string enum all read as `Unknown`.
//!   The document is accepted.
//! - A known `type` with a bad field rejects the whole document with the path of that field.
//! - Format 4, 5 and 6 read the same way. Format 5 adds `project.studio`, `scene.settings.director`
//!   and `project.settings.director`, all optional. Format 6 changes `project.settings.director`
//!   to `{ plugin, values }` (a director plugin); in format 4 and 5 there is no plugin.
//! - Duplicate ids are rejected. A project without scenes is valid. A dangling reference is a
//!   [`ProjectIssue`].

mod asset;
mod audio;
mod effect;
mod element;
mod element_settings;
mod error;
mod ids;
mod project;
mod rate;
mod scene;
mod settings;
mod source;
mod studio;
mod tagged;
mod transition;
mod validate;

use bridge_contract::ProjectBlob;
use serde_json::Value;

pub use asset::{Asset, AssetKind, AssetLocation, AssetMetadata, Availability, RemoteUrl, StorageKey};
pub use audio::{
    AudioChannel, AudioEffect, AudioEffectKind, AudioMixer, Compressor, EqBand, EqFilter, HighPass, Limiter, MasterBus,
    Monitoring, NoiseGate, OverlayBus, OverlaySound,
};
pub use effect::{
    BackdropBlur, Blur, ChromaKey, ChromaKeyMode, ColorCorrection, Duotone, EffectKind, ElementEffect, Feather, Glow,
    LumaKey, Lut, Mask, MaskMode, Outline, Pixelate, Shadow, Sharpen, Vignette,
};
pub use element::{
    Appearance, BlendMode, ChannelRef, Crop, ElementKind, OverlayElement, SceneElement, SourceBacked, SourceRef,
    Transform2D,
};
pub use element_settings::{
    CameraSettings, FitMode, FontStyle, FontWeight, Gradient, GradientKind, GradientStop, ImageSettings,
    ScreenSettings, ShapeSettings, ShapeType, TextAlign, TextOverflow, TextSettings, TextShadow, TextSizing,
    VerticalAlign, VideoSettings, VisualFit,
};
pub use error::{IdKind, ParseError};
pub use ids::{
    AssetId, ChannelId, EffectId, ElementId, GroupId, MicrophoneId, OverlaySoundId, PersonId, ProjectId,
    StudioCameraId, TransitionId,
};
pub use project::Project;
pub use rate::Rate;
pub use scene::{ColorBackground, ImageBackground, Scene, SceneBackground, SceneDirector, SceneGroup, SceneSettings};
pub use settings::{
    AUTO_ENCODER, AnalysisSetting, AudioSettings, CaptureSettings, DEFAULT_AUDIO_BITRATE_KBPS,
    DEFAULT_KEYFRAME_INTERVAL_SEC, DEFAULT_MIN_SHOT_MS, DEFAULT_SPEAKER_HOLD_MS, DEFAULT_SPEECH_THRESHOLD_DB,
    DEFAULT_SWITCH_MARGIN, DEFAULT_VIDEO_BITRATE_KBPS, DirectorSettings, OutputProfile, OutputSettings,
    ProjectSettings, StreamAudioSettings, StreamDestination, StreamService, StreamVideoSettings,
    VideoSettings as ProjectVideo,
};
pub use source::{
    AnimationFormat, AnimationSource, AnimationTrigger, AssetSource, AudioSource, BrowserRefresh, BrowserSource,
    CameraSource, CameraSourceSettings, CaptureTarget, EndBehavior, MediaKind, PlaybackMode, ScreenSource,
    ScreenSourceSettings, ShapeSource, Source, SourceKind, TextSource, VideoSource, address_origin,
};
pub use studio::{
    CameraShot, CameraTarget, FloorPoint, Microphone, Person, Room, StudioCamera, TargetMode, VirtualStudio,
};
pub use transition::{Dissolve, Fade, FadeCurve, Slide, SlideDirection, Transition, TransitionKind, Zoom};
pub use validate::{MissingRef, ProjectIssue};

/// `formatVersion` values this Bridge reads. Bridge advertises them in `bridge.hello`.
pub const SUPPORTED_FORMAT_VERSIONS: [u32; 3] = [4, 5, 6];

/// A document that passed [`parse`].
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    /// The project.
    pub project: Project,
    /// Dangling references. The project is usable. Log each one.
    pub issues: Vec<ProjectIssue>,
}

/// Reads a project file sent by Studio.
pub fn parse(blob: &ProjectBlob) -> Result<Parsed, ParseError> {
    let format = blob.0.get("formatVersion");
    let supported = format.and_then(Value::as_u64).is_some_and(|version| {
        SUPPORTED_FORMAT_VERSIONS
            .iter()
            .any(|&known| u64::from(known) == version)
    });
    if !supported {
        return Err(ParseError::UnsupportedFormat {
            found: format.cloned().unwrap_or(Value::Null),
        });
    }

    let Some(value) = blob.0.get("project") else {
        return Err(ParseError::Structure {
            path: "project".to_owned(),
            message: "missing field `project`".to_owned(),
        });
    };
    let mut project: Project =
        serde_path_to_error::deserialize(value).map_err(|error| ParseError::structure("project", error))?;
    // Format 6 introduced the plugin. An older document has none, whatever it carries.
    if format.and_then(Value::as_u64) < Some(6) {
        project.settings.director.plugin = None;
        project.settings.director.values.clear();
    }
    let issues = validate::check(&mut project)?;
    Ok(Parsed { project, issues })
}
