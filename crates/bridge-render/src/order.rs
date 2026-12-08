//! Drawing order of a scene, as the Studio preview builds it.
//!
//! Port of `buildSceneListRoots` (`application/scene-list-tree.ts`) and the root part of
//! `planSceneSync` (`infrastructure/pixi/composition-scene-sync.ts`):
//!
//! - an element outside any group is a root at its index in `scene.elements`;
//! - a group is one root, placed at the lowest index of its listed members;
//! - group members are drawn in `group.elementIds` order, and only when their `parentGroupId`
//!   names that group;
//! - an element whose group does not exist is not drawn at all;
//! - `audioVisual` has no picture and never becomes a root or a member.

use std::collections::{HashMap, HashSet};

use bridge_project::{ElementId, ElementKind, GroupId, Scene, SceneElement, SceneGroup};

/// One root of the drawing order.
#[derive(Debug, Clone)]
pub enum Root<'a> {
    /// An element outside any group.
    Element(&'a SceneElement),
    /// A group and its drawable members, bottom to top.
    Group {
        /// The group.
        group: &'a SceneGroup,
        /// Members in `group.elementIds` order.
        members: Vec<&'a SceneElement>,
    },
}

/// Roots of `scene`, bottom to top.
pub fn roots(scene: &Scene) -> Vec<Root<'_>> {
    let groups: HashMap<&GroupId, &SceneGroup> = scene.groups.iter().map(|group| (&group.id, group)).collect();
    let index: HashMap<&ElementId, usize> = scene
        .elements
        .iter()
        .enumerate()
        .map(|(index, element)| (&element.id, index))
        .collect();
    let elements: HashMap<&ElementId, &SceneElement> =
        scene.elements.iter().map(|element| (&element.id, element)).collect();

    let mut seen = HashSet::new();
    let mut keyed: Vec<(f64, Root<'_>)> = Vec::new();
    for element in &scene.elements {
        let Some(group_id) = &element.parent_group_id else {
            if drawable(element) {
                keyed.push((position(&index, &element.id), Root::Element(element)));
            }
            continue;
        };
        if !seen.insert(group_id) {
            continue;
        }
        let Some(group) = groups.get(group_id).copied() else {
            tracing::warn!(element = %element.id, group = %group_id, "element names a missing group, not drawn");
            continue;
        };
        // `Math.min` over the member indexes: a missing member counts as 0, no members as +∞.
        let at = group
            .element_ids
            .iter()
            .map(|id| position(&index, id))
            .fold(f64::INFINITY, f64::min);
        let members = group
            .element_ids
            .iter()
            .filter_map(|id| elements.get(id).copied())
            .filter(|member| member.parent_group_id.as_ref() == Some(&group.id) && drawable(member))
            .collect();
        keyed.push((at, Root::Group { group, members }));
    }
    // `Array.prototype.sort` is stable, and so is this.
    keyed.sort_by(|left, right| left.0.total_cmp(&right.0));
    keyed.into_iter().map(|(_, root)| root).collect()
}

fn drawable(element: &SceneElement) -> bool {
    !matches!(element.kind, ElementKind::AudioVisual(_))
}

fn position(index: &HashMap<&ElementId, usize>, id: &ElementId) -> f64 {
    index.get(id).map_or(0.0, |&index| to_f64(index))
}

#[expect(clippy::cast_precision_loss, reason = "a scene has far fewer than 2^52 elements")]
fn to_f64(index: usize) -> f64 {
    index as f64
}
