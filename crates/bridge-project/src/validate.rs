//! Checks after the structure has parsed.
//!
//! Studio validates the same rules with Zod. Bridge rejects only what makes the document
//! ambiguous (duplicate ids). A project without scenes is valid: Studio creates one. A missing reference is a [`ProjectIssue`]: the
//! element is drawn as a missing source and the rest of the program keeps going.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::hash::Hash;

use bridge_contract::{SceneId, SourceId};

use crate::effect::EffectKind;
use crate::element::{ElementKind, SceneElement};
use crate::error::{IdKind, ParseError};
use crate::ids::{AssetId, ChannelId, ElementId, PersonId, TransitionId};
use crate::project::{Index, Project};
use crate::scene::{Scene, SceneBackground};
use crate::source::SourceKind;

/// A reference to something the document does not contain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIssue {
    /// Where the reference is, for example `scene s-1 element e-3`.
    pub location: String,
    /// What it points at.
    pub missing: MissingRef,
}

/// Target of a dangling reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingRef {
    /// A source id.
    Source(SourceId),
    /// An asset id.
    Asset(AssetId),
    /// A mixer channel id.
    Channel(ChannelId),
    /// A transition id.
    Transition(TransitionId),
    /// A group member that is not an element of the scene.
    GroupMember(ElementId),
    /// A studio person id.
    Person(PersonId),
}

impl fmt::Display for ProjectIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (what, id) = match &self.missing {
            MissingRef::Source(id) => ("source", id.as_ref()),
            MissingRef::Asset(id) => ("asset", id.as_ref()),
            MissingRef::Channel(id) => ("channel", id.as_ref()),
            MissingRef::Transition(id) => ("transition", id.as_ref()),
            MissingRef::GroupMember(id) => ("group member", id.as_ref()),
            MissingRef::Person(id) => ("person", id.as_ref()),
        };
        write!(f, "{} points at missing {what} {id}", self.location)
    }
}

/// Builds the index and reports dangling references.
pub(crate) fn check(project: &mut Project) -> Result<Vec<ProjectIssue>, ParseError> {
    let index = Index {
        scenes: positions(project.scenes.iter().map(|scene| &scene.id), IdKind::Scene)?,
        sources: positions(project.sources.iter().map(|source| &source.id), IdKind::Source)?,
        assets: positions(project.assets.iter().map(|asset| &asset.id), IdKind::Asset)?,
        channels: positions(
            project.audio_mixer.channels.iter().map(|channel| &channel.id),
            IdKind::Channel,
        )?,
        transitions: positions(
            project.transitions.iter().map(|transition| &transition.id),
            IdKind::Transition,
        )?,
    };
    for scene in &project.scenes {
        positions(scene.elements.iter().map(|element| &element.id), IdKind::Element)?;
        positions(scene.groups.iter().map(|group| &group.id), IdKind::Group)?;
    }
    if let Some(studio) = &project.studio {
        positions(studio.cameras.iter().map(|camera| &camera.id), IdKind::StudioCamera)?;
        positions(studio.people.iter().map(|person| &person.id), IdKind::Person)?;
        positions(studio.microphones.iter().map(|mic| &mic.id), IdKind::Microphone)?;
    }
    project.index = index;

    let mut issues = Vec::new();
    for scene in &project.scenes {
        check_scene(project, scene, &mut issues);
    }
    check_sources(project, &mut issues);
    check_studio(project, &mut issues);
    for channel in &project.audio_mixer.channels {
        for source_id in &channel.source_ids {
            if project.source(source_id).is_none() {
                issues.push(ProjectIssue {
                    location: format!("channel {}", channel.id),
                    missing: MissingRef::Source(source_id.clone()),
                });
            }
        }
    }
    for sound in &project.audio_mixer.overlay.sounds {
        if project.asset(&sound.asset_id).is_none() {
            issues.push(ProjectIssue {
                location: format!("overlay sound {}", sound.id),
                missing: MissingRef::Asset(sound.asset_id.clone()),
            });
        }
    }
    Ok(issues)
}

fn positions<'a, T>(ids: impl Iterator<Item = &'a T>, kind: IdKind) -> Result<HashMap<T, usize>, ParseError>
where
    T: Clone + Eq + Hash + AsRef<str> + 'a,
{
    let mut map = HashMap::new();
    for (at, id) in ids.enumerate() {
        match map.entry(id.clone()) {
            Entry::Occupied(_) => {
                return Err(ParseError::DuplicateId {
                    kind,
                    id: id.as_ref().to_owned(),
                });
            }
            Entry::Vacant(slot) => {
                slot.insert(at);
            }
        }
    }
    Ok(map)
}

fn check_scene(project: &Project, scene: &Scene, issues: &mut Vec<ProjectIssue>) {
    let here = format!("scene {}", scene.id);
    if let Some(id) = &scene.settings.default_transition_id
        && project.transition(id).is_none()
    {
        issues.push(ProjectIssue {
            location: here.clone(),
            missing: MissingRef::Transition(id.clone()),
        });
    }
    if let SceneBackground::Image(background) = &scene.background
        && project.asset(&background.asset_id).is_none()
    {
        issues.push(ProjectIssue {
            location: here.clone(),
            missing: MissingRef::Asset(background.asset_id.clone()),
        });
    }
    for element in &scene.elements {
        check_element(project, &scene.id, element, issues);
    }
    for group in &scene.groups {
        for member in &group.element_ids {
            if scene.element(member).is_none() {
                issues.push(ProjectIssue {
                    location: format!("{here} group {}", group.id),
                    missing: MissingRef::GroupMember(member.clone()),
                });
            }
        }
    }
}

fn check_element(project: &Project, scene: &SceneId, element: &SceneElement, issues: &mut Vec<ProjectIssue>) {
    let location = || format!("scene {scene} element {}", element.id);
    let mut sources: Vec<&SourceId> = element.source_id().into_iter().collect();
    let mask = match &element.kind {
        ElementKind::Camera(e) => e.settings.fit.mask_source_id.as_ref(),
        ElementKind::Screen(e) => e.settings.fit.mask_source_id.as_ref(),
        ElementKind::Image(e) => e.settings.fit.mask_source_id.as_ref(),
        ElementKind::Video(e) => e.settings.fit.mask_source_id.as_ref(),
        _ => None,
    };
    sources.extend(mask);
    for effect in &element.effects {
        if let EffectKind::Mask(mask) = &effect.kind {
            sources.push(&mask.source_id);
        }
    }
    for source_id in sources {
        if project.source(source_id).is_none() {
            issues.push(ProjectIssue {
                location: location(),
                missing: MissingRef::Source(source_id.clone()),
            });
        }
    }
    for effect in &element.effects {
        if let EffectKind::Lut(lut) = &effect.kind
            && let Some(asset_id) = &lut.asset_id
            && project.asset(asset_id).is_none()
        {
            issues.push(ProjectIssue {
                location: location(),
                missing: MissingRef::Asset(asset_id.clone()),
            });
        }
    }
    if let ElementKind::AudioVisual(audio) = &element.kind
        && project.channel(&audio.channel_id).is_none()
    {
        issues.push(ProjectIssue {
            location: location(),
            missing: MissingRef::Channel(audio.channel_id.clone()),
        });
    }
}

fn check_sources(project: &Project, issues: &mut Vec<ProjectIssue>) {
    for source in &project.sources {
        let asset = match &source.kind {
            SourceKind::Image(image) => Some(&image.asset_id),
            SourceKind::Video(video) => Some(&video.asset_id),
            SourceKind::Audio(audio) => audio.asset_id.as_ref(),
            SourceKind::Animation(animation) => animation.asset_id.as_ref(),
            _ => None,
        };
        if let Some(asset_id) = asset
            && project.asset(asset_id).is_none()
        {
            issues.push(ProjectIssue {
                location: format!("source {}", source.id),
                missing: MissingRef::Asset(asset_id.clone()),
            });
        }
    }
}

/// References from `project.studio` to sources, channels, and people.
fn check_studio(project: &Project, issues: &mut Vec<ProjectIssue>) {
    let Some(studio) = &project.studio else {
        return;
    };
    let has_person = |id: &PersonId| studio.people.iter().any(|person| &person.id == id);
    for camera in &studio.cameras {
        let location = || format!("studio camera {}", camera.id);
        if project.source(&camera.source_id).is_none() {
            issues.push(ProjectIssue {
                location: location(),
                missing: MissingRef::Source(camera.source_id.clone()),
            });
        }
        for person_id in camera.target.person_ids.iter().filter(|id| !has_person(id)) {
            issues.push(ProjectIssue {
                location: location(),
                missing: MissingRef::Person(person_id.clone()),
            });
        }
    }
    for mic in &studio.microphones {
        let location = || format!("studio microphone {}", mic.id);
        if project.channel(&mic.channel_id).is_none() {
            issues.push(ProjectIssue {
                location: location(),
                missing: MissingRef::Channel(mic.channel_id.clone()),
            });
        }
        if let Some(person_id) = mic.person_id.as_ref().filter(|id| !has_person(id)) {
            issues.push(ProjectIssue {
                location: location(),
                missing: MissingRef::Person(person_id.clone()),
            });
        }
    }
}
