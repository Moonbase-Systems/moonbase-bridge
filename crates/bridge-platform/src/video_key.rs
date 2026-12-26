//! What a video or an animation source plays, as a [`VideoKey`].
//!
//! The renderer and the mixer both build the key from these functions: the renderer to subscribe
//! to the picture, the mixer to subscribe to the sound of the same decoder. A key that differed
//! by one field would be another session, and the sound would never reach the mix.

use bridge_contract::{SourceId, source_error_code};
use bridge_project::{
    AnimationSource, AssetId, AssetLocation, ElementKind, MediaKind, PlaybackMode, Project, Rate, Scene, SceneElement,
    Source, SourceKind, VideoSettings, VideoSource,
};

use crate::live::LiveError;
use crate::video::VideoKey;

/// The digest of the stored file `asset_id` names, or why there is none. `what` names the source
/// in the message.
fn stored_file<'a>(project: &'a Project, asset_id: Option<&AssetId>, what: &str) -> Result<&'a str, LiveError> {
    let error = |code, message: String| LiveError { code, message };
    let Some(asset) = asset_id.and_then(|id| project.asset(id)) else {
        return Err(error(
            source_error_code::ASSET_MISSING,
            format!("the {what} source has no file"),
        ));
    };
    if !matches!(asset.location, AssetLocation::StorageKey(_)) {
        return Err(error(
            source_error_code::UNSUPPORTED,
            format!("asset {} is not a stored file", asset.id),
        ));
    }
    asset.sha256().ok_or_else(|| {
        error(
            source_error_code::ASSET_MISSING,
            format!("asset {} has no digest yet", asset.id),
        )
    })
}

/// What a video element plays, or why it cannot. The settings of the element count, as in Studio,
/// not the `loop` of the source.
fn video(project: &Project, source: &VideoSource, settings: &VideoSettings) -> Result<VideoKey, LiveError> {
    let sha256 = stored_file(project, Some(&source.asset_id), "video")?;
    // A day is far beyond any clip and keeps the cast exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let millis = |seconds: f64| (seconds.clamp(0.0, 86_400.0) * 1000.0).round() as u64;
    let start_ms = millis(settings.start_time);
    let rate = if settings.playback_rate.is_finite() && settings.playback_rate > 0.0 {
        settings.playback_rate.clamp(0.25, 4.0)
    } else {
        1.0
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rate_milli = (rate * 1000.0).round() as u32;
    Ok(VideoKey {
        sha256: sha256.to_owned(),
        start_ms,
        // An end before the start is no end.
        end_ms: settings.end_time.map(millis).filter(|end| *end > start_ms),
        looping: settings.looping,
        rate_milli,
        fps: Rate::from_fps(project.settings.output_profile.frame_rate),
        restart_on_activate: settings.restart_on_scene_activate,
        autoplay: settings.autoplay,
        sound: false,
        preview: false,
    })
}

/// What an animation that is a video file plays. Studio's composition engine reads only
/// `playbackMode`: it plays at once, from the start, at normal speed, and a clip that does not
/// loop stays on its last frame. The other fields belong to the inspector preview.
pub fn animation_key(source: &AnimationSource, sha256: &str, fps: Rate) -> VideoKey {
    VideoKey {
        sha256: sha256.to_owned(),
        start_ms: 0,
        end_ms: None,
        looping: source.playback_mode == PlaybackMode::Loop,
        rate_milli: 1000,
        fps,
        restart_on_activate: false,
        autoplay: true,
        sound: false,
        preview: false,
    }
}

/// What an animation that is a video file plays, or why it cannot.
fn animation(project: &Project, source: &AnimationSource) -> Result<VideoKey, LiveError> {
    let sha256 = stored_file(project, source.asset_id.as_ref(), "animation")?;
    Ok(animation_key(
        source,
        sha256,
        Rate::from_fps(project.settings.output_profile.frame_rate),
    ))
}

/// The film `source` plays, or `None` when it is not an animation that is a video file with a
/// stored file. This is what `media.control` acts on: the key without `sound`, so it is the same
/// whether or not a mixer channel lists the source.
pub fn film_key(project: &Project, source: &Source) -> Option<VideoKey> {
    match &source.kind {
        SourceKind::Animation(animation_source) if animation_source.media_kind == MediaKind::Video => {
            animation(project, animation_source).ok()
        }
        _ => None,
    }
}

/// Whether a mixer channel can carry the sound of what the source shows: a video, an animation that is a
/// video file, or a web page.
/// A picture sequence (GIF, WebP, APNG) has no sound.
pub fn is_visual_source(source: &Source) -> bool {
    match &source.kind {
        SourceKind::Video(_) | SourceKind::Browser(_) => true,
        SourceKind::Animation(animation) => animation.media_kind == MediaKind::Video,
        _ => false,
    }
}

/// Whether a mixer channel lists the source. Then its decoder also decodes the sound.
pub fn has_sound_channel(project: &Project, source_id: &SourceId) -> bool {
    project
        .audio_mixer
        .channels
        .iter()
        .any(|channel| channel.source_ids.contains(source_id))
}

/// What `element` plays from `source`, or why it cannot. `None` when the pair is no video: another
/// kind of source, a picture sequence, or an element of another kind.
pub fn element_video_key(
    project: &Project,
    element: &SceneElement,
    source: &Source,
) -> Option<Result<VideoKey, LiveError>> {
    let key = match (&source.kind, &element.kind) {
        (SourceKind::Video(source), ElementKind::Video(element)) => video(project, source, &element.settings),
        (SourceKind::Animation(source), ElementKind::Animation(_)) if source.media_kind == MediaKind::Video => {
            animation(project, source)
        }
        _ => return None,
    };
    let sound = has_sound_channel(project, &source.id);
    Some(key.map(|key| VideoKey { sound, ..key }))
}

/// The key of the visual source in `scene`: the one the first visible element that shows it
/// plays. `None` when no visible element shows it.
///
/// The renderer draws the same element, so the mixer plays the sound of the picture on the
/// screen.
pub fn scene_video_key(project: &Project, scene: &Scene, source_id: &SourceId) -> Option<Result<VideoKey, LiveError>> {
    let source = project.source(source_id)?;
    scene
        .elements
        .iter()
        .filter(|element| element.visibility && element.source_id() == Some(source_id))
        .find_map(|element| element_video_key(project, element, source))
}

#[cfg(test)]
mod tests {
    use bridge_contract::ProjectBlob;
    use serde_json::{Value, json};

    use super::*;

    const VIDEO_ASSET: &str = "00000000-0000-4000-8000-000000000004";
    const VIDEO_SOURCE: &str = "00000000-0000-4000-8000-000000000011";
    const ANIMATION_SOURCE: &str = "00000000-0000-4000-8000-000000000022";
    const IMAGE_SOURCE: &str = "00000000-0000-4000-8000-000000000009";

    /// The Studio fixture with the video asset stored, and `edit` applied to the document.
    fn project(edit: impl FnOnce(&mut Value)) -> Project {
        let mut document: Value = serde_json::from_str(include_str!(
            "../../bridge-project/tests/fixtures/studio/elements-all.json"
        ))
        .expect("json");
        let asset = document["project"]["assets"]
            .as_array_mut()
            .expect("assets")
            .iter_mut()
            .find(|asset| asset["id"] == VIDEO_ASSET)
            .expect("video asset");
        asset["location"] = json!({ "kind": "storageKey", "key": "video" });
        asset["metadata"]["sha256"] = json!("a".repeat(64));
        edit(&mut document["project"]);
        let Value::Object(map) = document else { unreachable!() };
        bridge_project::parse(&ProjectBlob(map)).expect("project").project
    }

    fn source_of(project: &mut Value, id: &str) -> Value {
        project["sources"]
            .as_array()
            .expect("sources")
            .iter()
            .find(|source| source["id"] == id)
            .expect("source")
            .clone()
    }

    fn id(text: &str) -> SourceId {
        SourceId::from(text)
    }

    fn channel_with(project: &mut Value, sources: &[&str]) {
        project["audioMixer"]["channels"][0]["sourceIds"] = json!(sources);
    }

    fn make_video_animation(project: &mut Value) {
        let source = project["sources"]
            .as_array_mut()
            .expect("sources")
            .iter_mut()
            .find(|source| source["id"] == ANIMATION_SOURCE)
            .expect("animation");
        source["mediaKind"] = json!("video");
        source["assetId"] = json!(VIDEO_ASSET);
    }

    #[test]
    fn a_source_in_a_channel_has_sound_in_its_key_and_every_other_field_stays() {
        let silent = project(|_| {});
        let loud = project(|project| channel_with(project, &[VIDEO_SOURCE]));
        let before = scene_video_key(&silent, &silent.scenes[0], &id(VIDEO_SOURCE))
            .expect("shown")
            .expect("key");
        let after = scene_video_key(&loud, &loud.scenes[0], &id(VIDEO_SOURCE))
            .expect("shown")
            .expect("key");
        assert!(!before.sound && after.sound);
        assert_eq!(after, VideoKey { sound: true, ..before });
        assert!(has_sound_channel(&loud, &id(VIDEO_SOURCE)));
        assert!(!has_sound_channel(&silent, &id(VIDEO_SOURCE)));
    }

    #[test]
    fn an_animation_is_a_visual_source_only_when_it_is_a_video() {
        let gif = project(|_| {});
        assert!(!is_visual_source(gif.source(&id(ANIMATION_SOURCE)).expect("source")));
        assert!(scene_video_key(&gif, &gif.scenes[0], &id(ANIMATION_SOURCE)).is_none());
        let video = project(make_video_animation);
        assert!(is_visual_source(video.source(&id(ANIMATION_SOURCE)).expect("source")));
        assert!(is_visual_source(video.source(&id(VIDEO_SOURCE)).expect("source")));
        assert!(!is_visual_source(video.source(&id(IMAGE_SOURCE)).expect("source")));
        assert!(scene_video_key(&video, &video.scenes[0], &id(ANIMATION_SOURCE)).is_some());
        // An image is no video, whatever a channel says.
        assert!(scene_video_key(&video, &video.scenes[0], &id(IMAGE_SOURCE)).is_none());
    }

    #[test]
    fn the_first_visible_element_of_a_source_decides() {
        let project = project(|project| {
            let scene = &mut project["scenes"][0];
            let elements = scene["elements"].as_array_mut().expect("elements");
            let video = elements
                .iter()
                .find(|element| element["sourceId"] == VIDEO_SOURCE)
                .expect("video element")
                .clone();
            // A second element of the same source above the first, with other settings, hidden
            // at first.
            let mut second = video.clone();
            second["id"] = json!("00000000-0000-4000-8000-000000000099");
            second["settings"]["playbackRate"] = json!(2);
            second["settings"]["loop"] = json!(true);
            elements.push(second);
            let first = elements
                .iter_mut()
                .find(|element| element["id"] == video["id"])
                .expect("first");
            first["visibility"] = json!(false);
        });
        let key = scene_video_key(&project, &project.scenes[0], &id(VIDEO_SOURCE))
            .expect("shown")
            .expect("key");
        assert_eq!(key.rate_milli, 2000);
        assert!(key.looping);
    }

    #[test]
    fn a_video_without_a_stored_file_is_an_error_not_a_missing_key() {
        let project = project(|project| {
            let source = source_of(project, VIDEO_SOURCE);
            assert_eq!(source["assetId"], VIDEO_ASSET);
            project["assets"][1]["location"] = json!({ "kind": "remoteUrl", "url": "https://example.com/a.mp4" });
        });
        let error = scene_video_key(&project, &project.scenes[0], &id(VIDEO_SOURCE))
            .expect("shown")
            .expect_err("no file");
        assert_eq!(error.code, source_error_code::UNSUPPORTED);
    }

    #[test]
    fn only_an_animation_that_is_a_video_has_a_film_and_sound_is_not_part_of_it() {
        let gif = project(|_| {});
        assert!(film_key(&gif, gif.source(&id(ANIMATION_SOURCE)).expect("source")).is_none());
        let video = project(|project| {
            make_video_animation(project);
            channel_with(project, &[ANIMATION_SOURCE]);
        });
        let film = film_key(&video, video.source(&id(ANIMATION_SOURCE)).expect("source")).expect("a film");
        assert!(!film.sound, "the film is the key without sound");
        let key = scene_video_key(&video, &video.scenes[0], &id(ANIMATION_SOURCE))
            .expect("shown")
            .expect("key");
        assert!(key.sound);
        assert_eq!(key.film(), film);
        // A `video` source has no buttons.
        assert!(film_key(&video, video.source(&id(VIDEO_SOURCE)).expect("source")).is_none());
    }
}
