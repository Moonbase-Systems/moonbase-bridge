//! From a scene to a list of things to draw, without the GPU.
//!
//! [`layout`] walks the drawing order ([`crate::order`]) and places every visible element the
//! way the Studio preview does: group transform, then element transform, then the flip around
//! the box center. Images get their crop and fit when their size is known.

use bridge_project::{
    Asset, AssetId, BlendMode, ElementKind, FitMode, Project, Scene, SceneBackground, SceneElement, SourceKind,
};

use crate::effects::{LiveEffects, live_effects};
use crate::geometry::{Affine, Rect, Size, crop_frame, fit_content_rect, placement};
use crate::order::{Root, roots};

/// Sizes of the media the layout needs to fit and crop.
pub trait MediaSizes {
    /// Native size of what `element` shows, when it is a picture whose size is known.
    fn element(&self, project: &Project, element: &SceneElement) -> Option<Size>;
    /// Native size of an asset, for an image background.
    fn asset(&self, project: &Project, asset: &AssetId) -> Option<Size>;
}

/// Sizes from `asset.metadata`, as Studio recorded them on import.
///
/// The renderer prefers the size of the decoded texture. This is what the layout fixtures use.
#[derive(Debug, Clone, Copy, Default)]
pub struct MetadataSizes;

/// The asset an `image` element shows, through its source.
pub fn element_asset<'a>(project: &'a Project, element: &SceneElement) -> Option<&'a Asset> {
    let ElementKind::Image(image) = &element.kind else {
        return None;
    };
    let source = project.source(&image.source_id)?;
    let SourceKind::Image(asset) = &source.kind else {
        return None;
    };
    project.asset(&asset.asset_id)
}

/// The file of a `video` element. It does not size the element, as in Studio's preview: the
/// decoder's frames do.
fn video_asset<'a>(project: &'a Project, element: &SceneElement) -> Option<&'a Asset> {
    let ElementKind::Video(video) = &element.kind else {
        return None;
    };
    let SourceKind::Video(source) = &project.source(&video.source_id)?.kind else {
        return None;
    };
    project.asset(&source.asset_id)
}

impl MediaSizes for MetadataSizes {
    fn element(&self, project: &Project, element: &SceneElement) -> Option<Size> {
        self.asset(project, &element_asset(project, element)?.id)
    }

    fn asset(&self, project: &Project, asset: &AssetId) -> Option<Size> {
        let metadata = project.asset(asset)?.metadata.as_ref()?;
        let size = Size::new(metadata.width?, metadata.height?);
        size.is_valid().then_some(size)
    }
}

/// What is under every element.
#[derive(Debug, Clone, PartialEq)]
pub enum Background<'a> {
    /// Nothing: Program shows black.
    None,
    /// A CSS color over the whole frame.
    Color(&'a str),
    /// A picture covering the frame. `rect` is `None` until its size is known.
    Image {
        /// The picture.
        asset_id: &'a AssetId,
        /// Its entry in the document, `None` when the id is dangling.
        asset: Option<&'a Asset>,
        /// Where it goes, in output pixels.
        rect: Option<Rect>,
    },
}

/// The source part an element shows and where it lands inside the box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Content {
    /// Box-local rectangle the source is stretched over. May leave the box; the box clips it.
    pub rect: Rect,
    /// Part of the source, as fractions of its size.
    pub uv: Rect,
}

/// One element to draw.
#[derive(Debug, Clone)]
pub struct DrawItem<'a> {
    /// The element.
    pub element: &'a SceneElement,
    /// Box-local pixels (0,0)–(width,height) to output pixels.
    pub transform: Affine,
    /// Box size before the transform.
    pub size: Size,
    /// Element opacity times its group's, 0 to 1.
    pub opacity: f64,
    /// Own blend mode, else the group's, else normal.
    pub blend: BlendMode,
    /// Rounded corners of the box clip, in box pixels.
    pub corner_radius: f64,
    /// Fitted and cropped source, when its size is known.
    pub content: Option<Content>,
    /// The picture of an `image` element, or the file of a `video` element.
    pub asset: Option<&'a Asset>,
    /// Blur and mask, when the element has them.
    pub effects: LiveEffects<'a>,
}

impl DrawItem<'_> {
    /// The box corners in output pixels: top-left, top-right, bottom-right, bottom-left.
    pub fn box_corners(&self) -> [(f64, f64); 4] {
        Rect::from_size(self.size)
            .corners()
            .map(|point| self.transform.apply(point))
    }
}

/// A scene ready to draw.
#[derive(Debug, Clone)]
pub struct DrawList<'a> {
    /// Under everything.
    pub background: Background<'a>,
    /// Bottom to top. Hidden elements are left out.
    pub items: Vec<DrawItem<'a>>,
}

/// Lays `scene` out on a frame of `frame` size.
pub fn layout<'a>(project: &'a Project, scene: &'a Scene, frame: Size, sizes: &dyn MediaSizes) -> DrawList<'a> {
    let mut items = Vec::new();
    for root in roots(scene) {
        match root {
            Root::Element(element) => {
                items.extend(item(project, element, Affine::IDENTITY, 1.0, None, sizes));
            }
            Root::Group { group, members } => {
                let parent = placement(&group.transform);
                for member in members {
                    items.extend(item(
                        project,
                        member,
                        parent,
                        group.appearance.opacity,
                        group.appearance.blend_mode,
                        sizes,
                    ));
                }
            }
        }
    }
    DrawList {
        background: background(project, scene, frame, sizes),
        items,
    }
}

fn item<'a>(
    project: &'a Project,
    element: &'a SceneElement,
    parent: Affine,
    parent_opacity: f64,
    parent_blend: Option<BlendMode>,
    sizes: &dyn MediaSizes,
) -> Option<DrawItem<'a>> {
    if !element.visibility {
        return None;
    }
    let size = Size::new(element.transform.width, element.transform.height);
    let content = fit(element).and_then(|mode| {
        let whole = sizes.element(project, element)?;
        let frame = crop_frame(&element.crop, whole);
        Some(Content {
            rect: fit_content_rect(mode, size, Size::new(frame.width, frame.height)),
            uv: Rect::new(
                frame.x / whole.width,
                frame.y / whole.height,
                frame.width / whole.width,
                frame.height / whole.height,
            ),
        })
    });
    Some(DrawItem {
        element,
        transform: parent.then_after(placement(&element.transform)),
        size,
        opacity: element.appearance.opacity * parent_opacity,
        blend: element
            .appearance
            .blend_mode
            .or(parent_blend)
            .unwrap_or(BlendMode::Normal),
        corner_radius: corner_radius(element),
        content,
        asset: element_asset(project, element).or_else(|| video_asset(project, element)),
        effects: live_effects(project, element),
    })
}

fn fit(element: &SceneElement) -> Option<FitMode> {
    match &element.kind {
        ElementKind::Camera(camera) => Some(camera.settings.fit.fit_mode),
        ElementKind::Screen(screen) => Some(screen.settings.fit.fit_mode),
        ElementKind::Image(image) => Some(image.settings.fit.fit_mode),
        ElementKind::Video(video) => Some(video.settings.fit.fit_mode),
        _ => None,
    }
}

fn corner_radius(element: &SceneElement) -> f64 {
    match &element.kind {
        ElementKind::Camera(camera) => camera.settings.fit.corner_radius,
        ElementKind::Screen(screen) => screen.settings.fit.corner_radius,
        ElementKind::Image(image) => image.settings.fit.corner_radius,
        ElementKind::Video(video) => video.settings.fit.corner_radius,
        ElementKind::Shape(shape) => shape.settings.corner_radius,
        _ => 0.0,
    }
}

fn background<'a>(project: &'a Project, scene: &'a Scene, frame: Size, sizes: &dyn MediaSizes) -> Background<'a> {
    match &scene.background {
        SceneBackground::None | SceneBackground::Unknown { .. } => Background::None,
        SceneBackground::Color(color) => Background::Color(&color.color),
        SceneBackground::Image(image) => Background::Image {
            asset_id: &image.asset_id,
            asset: project.asset(&image.asset_id),
            rect: sizes
                .asset(project, &image.asset_id)
                .map(|size| fit_content_rect(FitMode::Cover, frame, size)),
        },
    }
}
