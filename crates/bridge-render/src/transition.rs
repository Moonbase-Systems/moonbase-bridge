//! Fades between scenes on Program.
//!
//! [`TransitionTracker`] decides, frame by frame, how much of the held picture, the last frame
//! before the scene changed, is mixed into the live one. [`FadeLayer`] keeps that picture on
//! the GPU and mixes it into the target. A frame without a fade touches neither.

use std::collections::HashSet;

use bridge_contract::SceneId;
use bridge_project::{FadeCurve, Project, ProjectId, Scene, TransitionId, TransitionKind};
use bridge_session::ProgramView;

use crate::gpu::FORMAT;

/// The longest fade Bridge plays, in ms.
pub const MAX_TRANSITION_MS: f64 = 10_000.0;

/// Slack for the comparison of a time with a duration, in ms. `k * period` is not exact.
const EPSILON_MS: f64 = 1e-6;

/// How far a fade has come, 0 to 1. The curves are those of Studio's `fadeProgress`.
/// A duration that is not positive finishes at once.
pub fn fade_progress(elapsed_ms: f64, duration_ms: f64, curve: FadeCurve) -> f64 {
    if duration_ms.is_nan() || duration_ms <= 0.0 {
        return 1.0;
    }
    let t = elapsed_ms / duration_ms;
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    match curve {
        FadeCurve::EaseIn => t * t,
        FadeCurve::EaseOut => 1.0 - (1.0 - t) * (1.0 - t),
        FadeCurve::EaseInOut if t < 0.5 => 2.0 * t * t,
        FadeCurve::EaseInOut => 1.0 - (-2.0 * t + 2.0).powi(2) / 2.0,
        FadeCurve::Linear | FadeCurve::Unknown => t,
    }
}

/// What a frame does with the held picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mix {
    /// Nothing: a plain frame.
    None,
    /// Keep the target as it is now, draw the scene, then mix the kept picture in with weight `held`.
    Capture {
        /// Share of the held picture, 0 to 1.
        held: f32,
    },
    /// Draw the scene, then mix the picture kept earlier in with weight `held`.
    Held {
        /// Share of the held picture, 0 to 1.
        held: f32,
    },
}

/// A fade that runs.
#[derive(Debug, Clone, Copy)]
struct Fade {
    /// The Program clock's frame in which the scene changed.
    start: u64,
    duration_ms: f64,
    curve: FadeCurve,
}

/// Watches the Program scene and tells the loop when to fade.
#[derive(Debug, Default)]
pub struct TransitionTracker {
    last: Option<(ProjectId, SceneId)>,
    running: Option<Fade>,
    /// Transitions already logged as played as a cut.
    logged: HashSet<TransitionId>,
}

impl TransitionTracker {
    /// Forgets the last scene and any fade: the next frame is a cut. Called when the frame
    /// clock restarts or the device is rebuilt.
    pub fn reset(&mut self) {
        self.last = None;
        self.running = None;
    }

    /// The mix of frame `seq` of the Program clock, whose period is `frame_ms`. The flag says
    /// that a fade started with this frame.
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "frame counts are far below 2^52, and the weight needs no more than f32"
    )]
    pub fn step(&mut self, view: &ProgramView, seq: u64, frame_ms: f64) -> (Mix, bool) {
        let (Some(loaded), Some(scene)) = (view.project.as_deref(), view.scene()) else {
            self.reset();
            return (Mix::None, false);
        };
        let project = &loaded.project;
        let now = (project.id.clone(), scene.id.clone());
        let mut started = false;
        if let Some(last) = self.last.as_ref().filter(|last| **last != now) {
            let from_here = last.0 == now.0 && project.scene(&last.1).is_some();
            self.running = if from_here {
                self.fade_to(project, scene, frame_ms)
            } else {
                None
            };
            if let Some(fade) = self.running.as_mut() {
                fade.start = seq;
                started = true;
            }
        }
        self.last = Some(now);

        let Some(fade) = self.running else {
            return (Mix::None, false);
        };
        let elapsed = (seq.saturating_sub(fade.start) + 1) as f64 * frame_ms;
        if elapsed >= fade.duration_ms - EPSILON_MS {
            self.running = None;
            return (Mix::None, false);
        }
        let held = (1.0 - fade_progress(elapsed, fade.duration_ms, fade.curve)) as f32;
        (
            if started {
                Mix::Capture { held }
            } else {
                Mix::Held { held }
            },
            started,
        )
    }

    /// The fade `scene` enters with, if it has one this Bridge plays.
    fn fade_to(&mut self, project: &Project, scene: &Scene, frame_ms: f64) -> Option<Fade> {
        let id = scene.settings.default_transition_id.as_ref()?;
        let transition = project.transition(id)?;
        let curve = match &transition.kind {
            TransitionKind::Fade(fade) => fade.curve.unwrap_or(FadeCurve::Linear),
            TransitionKind::Cut => return None,
            other => {
                if self.logged.insert(id.clone()) {
                    tracing::info!(transition = %id, kind = kind_name(other), "this Bridge plays the transition as a cut");
                }
                return None;
            }
        };
        let duration_ms = transition.duration_ms;
        (duration_ms.is_finite() && duration_ms > frame_ms + EPSILON_MS).then_some(Fade {
            start: 0,
            duration_ms: duration_ms.min(MAX_TRANSITION_MS),
            curve,
        })
    }
}

fn kind_name(kind: &TransitionKind) -> &str {
    match kind {
        TransitionKind::Cut => "cut",
        TransitionKind::Fade(_) => "fade",
        TransitionKind::Dissolve(_) => "dissolve",
        TransitionKind::Slide(_) => "slide",
        TransitionKind::Zoom(_) => "zoom",
        TransitionKind::Unknown { kind } => kind,
    }
}

/// The held picture on the GPU, and the pass that mixes it into the target.
#[derive(Debug)]
pub(crate) struct FadeLayer {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    held: Option<Held>,
}

#[derive(Debug)]
struct Held {
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

impl FadeLayer {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fade"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("fade"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..wgpu::SamplerDescriptor::default()
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("scale.wgsl"));
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fade"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        // held * constant + target * (1 - constant), on color and alpha.
        let mix = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Constant,
            dst_factor: wgpu::BlendFactor::OneMinusConstant,
            operation: wgpu::BlendOperation::Add,
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fade"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: Some(wgpu::BlendState { color: mix, alpha: mix }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            layout,
            pipeline,
            sampler,
            held: None,
        }
    }

    /// Copies `target` into the held picture, in a submission of its own. The texture is made
    /// at the first call and again when the size changes.
    pub(crate) fn capture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::Texture,
        width: u32,
        height: u32,
    ) {
        if self
            .held
            .as_ref()
            .is_none_or(|held| (held.width, held.height) != (width, height))
        {
            self.held = Some(self.make_held(device, width, height));
        }
        let Some(held) = &self.held else {
            return;
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("fade-capture"),
        });
        encoder.copy_texture_to_texture(
            target.as_image_copy(),
            held.texture.as_image_copy(),
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
    }

    fn make_held(&self, device: &wgpu::Device, width: u32, height: u32) -> Held {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fade-held"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fade"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        Held {
            width,
            height,
            texture,
            bind_group,
        }
    }

    /// Mixes the held picture into the target with weight `held`. Does nothing, and says so,
    /// when there is no held picture of this size.
    pub(crate) fn mix(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
        held: f32,
    ) -> bool {
        let Some(picture) = self
            .held
            .as_ref()
            .filter(|picture| (picture.width, picture.height) == (width, height))
        else {
            return false;
        };
        let weight = f64::from(held.clamp(0.0, 1.0));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("fade"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_blend_constant(wgpu::Color {
            r: weight,
            g: weight,
            b: weight,
            a: weight,
        });
        pass.set_bind_group(0, &picture.bind_group, &[]);
        pass.draw(0..6, 0..1);
        true
    }

    /// Forgets the held picture.
    pub(crate) fn clear(&mut self) {
        self.held = None;
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::float_cmp,
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "the tables hold exact values"
    )]

    use std::sync::Arc;

    use bridge_contract::ProjectBlob;
    use bridge_session::LoadedProject;
    use serde_json::{Value, json};

    use super::*;

    const FRAME_30: f64 = 1000.0 / 30.0;
    const FRAME_60: f64 = 1000.0 / 60.0;

    fn id(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn transition(n: u32, kind: &str, duration_ms: f64, settings: &Value) -> Value {
        json!({ "id": id(n), "durationMs": duration_ms, "easing": "linear", "type": kind, "settings": settings })
    }

    /// Scenes `(number, default transition)`, from Studio's transitions fixture.
    fn document(project_id: &str, transitions: &[Value], scenes: &[(u32, Option<u32>)]) -> Arc<LoadedProject> {
        let mut document: Value = serde_json::from_str(include_str!(
            "../../bridge-project/tests/fixtures/studio/transitions.json"
        ))
        .expect("json");
        let project = &mut document["project"];
        project["id"] = json!(project_id);
        project["transitions"] = json!(transitions);
        let template = project["scenes"][0].clone();
        let scenes: Vec<Value> = scenes
            .iter()
            .map(|&(n, enter)| {
                let mut scene = template.clone();
                scene["id"] = json!(id(n));
                scene["settings"]["defaultTransitionId"] = enter.map_or(Value::Null, |t| json!(id(t)));
                scene
            })
            .collect();
        project["scenes"] = json!(scenes);
        let Value::Object(map) = document else { unreachable!() };
        let parsed = bridge_project::parse(&ProjectBlob(map)).expect("project");
        Arc::new(LoadedProject {
            revision: 1,
            project: parsed.project,
            issues: parsed.issues,
        })
    }

    /// Scene 2 enters with transition 10, scene 3 with 11.
    fn with(first: Value, second: Value) -> Arc<LoadedProject> {
        document(&id(100), &[first, second], &[(1, None), (2, Some(10)), (3, Some(11))])
    }

    fn linear(duration_ms: f64) -> Arc<LoadedProject> {
        with(
            transition(10, "fade", duration_ms, &json!({ "curve": "linear" })),
            transition(11, "cut", 0.0, &json!({})),
        )
    }

    fn view(project: &Arc<LoadedProject>, scene: u32) -> ProgramView {
        ProgramView {
            project: Some(Arc::clone(project)),
            scene_id: Some(SceneId::from(id(scene).as_str())),
        }
    }

    /// Steps frames `from..to` on scene `scene`, and returns what each did.
    fn run(
        tracker: &mut TransitionTracker,
        project: &Arc<LoadedProject>,
        scene: u32,
        frames: std::ops::Range<u64>,
        period: f64,
    ) -> Vec<(Mix, bool)> {
        frames
            .map(|seq| tracker.step(&view(project, scene), seq, period))
            .collect()
    }

    fn mixed(steps: &[(Mix, bool)]) -> usize {
        steps.iter().filter(|(mix, _)| *mix != Mix::None).count()
    }

    #[test]
    fn progress_follows_the_curves_of_studio() {
        // Computed by hand from `fadeProgress` in `transition-playback.ts`.
        let table = [
            (FadeCurve::Linear, [0.0, 0.25, 0.5, 0.75, 1.0]),
            (FadeCurve::EaseIn, [0.0, 0.0625, 0.25, 0.5625, 1.0]),
            (FadeCurve::EaseOut, [0.0, 0.4375, 0.75, 0.9375, 1.0]),
            (FadeCurve::EaseInOut, [0.0, 0.125, 0.5, 0.875, 1.0]),
            (FadeCurve::Unknown, [0.0, 0.25, 0.5, 0.75, 1.0]),
        ];
        for (curve, expected) in table {
            for (step, want) in expected.into_iter().enumerate() {
                let got = fade_progress(step as f64 * 100.0, 400.0, curve);
                assert!((got - want).abs() < 1e-12, "{curve:?} at {step}/4: {got} != {want}");
            }
            assert_eq!(fade_progress(-50.0, 400.0, curve), 0.0, "{curve:?} before the start");
            assert_eq!(fade_progress(900.0, 400.0, curve), 1.0, "{curve:?} after the end");
        }
        assert_eq!(fade_progress(10.0, 0.0, FadeCurve::Linear), 1.0);
        assert_eq!(fade_progress(10.0, -5.0, FadeCurve::Linear), 1.0);
        assert_eq!(fade_progress(10.0, f64::NAN, FadeCurve::Linear), 1.0);
    }

    #[test]
    fn a_fade_of_500_ms_has_14_mixed_frames_at_30_fps_and_29_at_60() {
        for (period, count) in [(FRAME_30, 14), (FRAME_60, 29)] {
            let project = linear(500.0);
            let mut tracker = TransitionTracker::default();
            run(&mut tracker, &project, 1, 0..3, period);
            let steps = run(&mut tracker, &project, 2, 3..60, period);
            assert_eq!(mixed(&steps), count, "period {period}");
            assert!(matches!(steps[0], (Mix::Capture { .. }, true)));
            assert!(
                steps[1..count]
                    .iter()
                    .all(|(mix, started)| matches!(mix, Mix::Held { .. }) && !started)
            );
            assert!(steps[count..].iter().all(|step| *step == (Mix::None, false)));
        }
    }

    #[test]
    fn the_held_share_falls_with_the_time() {
        let project = linear(500.0);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        let steps = run(&mut tracker, &project, 2, 1..15, FRAME_30);
        let held: Vec<f32> = steps
            .iter()
            .map(|(mix, _)| match mix {
                Mix::Capture { held } | Mix::Held { held } => *held,
                Mix::None => panic!("a frame is not mixed"),
            })
            .collect();
        assert!((held[0] - (1.0 - FRAME_30 as f32 / 500.0)).abs() < 1e-6);
        assert!(held.windows(2).all(|pair| pair[1] < pair[0]), "{held:?}");
        assert!(held[13] > 0.0);
    }

    #[test]
    fn durations_that_cannot_fade_cut() {
        for duration in [0.0, -300.0, FRAME_30, FRAME_30 / 2.0] {
            let project = linear(duration);
            let mut tracker = TransitionTracker::default();
            run(&mut tracker, &project, 1, 0..2, FRAME_30);
            let steps = run(&mut tracker, &project, 2, 2..10, FRAME_30);
            assert_eq!(mixed(&steps), 0, "duration {duration}");
        }
    }

    #[test]
    fn a_huge_duration_is_clamped_to_ten_seconds() {
        let project = linear(1e9);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        let steps = run(&mut tracker, &project, 2, 1..400, FRAME_30);
        assert_eq!(mixed(&steps), 299);
    }

    #[test]
    fn only_a_fade_fades() {
        let rest = [
            ("cut", json!({})),
            ("dissolve", json!({ "softEdge": 0.3 })),
            ("slide", json!({ "direction": "left" })),
            ("zoom", json!({ "scale": 1.2 })),
            ("wipe", json!({})),
        ];
        for (kind, settings) in rest {
            let project = with(
                transition(10, kind, 500.0, &settings),
                transition(11, "cut", 0.0, &json!({})),
            );
            let mut tracker = TransitionTracker::default();
            run(&mut tracker, &project, 1, 0..2, FRAME_30);
            let steps = run(&mut tracker, &project, 2, 2..30, FRAME_30);
            assert_eq!(mixed(&steps), 0, "{kind}");
        }
    }

    #[test]
    fn a_scene_without_a_transition_or_with_a_dangling_one_cuts() {
        let project = linear(500.0);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 2, 0..2, FRAME_30);
        // Scene 1 has no default transition.
        assert_eq!(mixed(&run(&mut tracker, &project, 1, 2..10, FRAME_30)), 0);

        let dangling = document(&id(100), &[], &[(1, None), (2, Some(10)), (3, None)]);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &dangling, 1, 0..2, FRAME_30);
        assert_eq!(mixed(&run(&mut tracker, &dangling, 2, 2..10, FRAME_30)), 0);
    }

    #[test]
    fn the_first_frame_and_the_same_scene_set_again_do_not_fade() {
        let project = linear(500.0);
        let mut tracker = TransitionTracker::default();
        // Scene 2 on Program from the start: nothing to fade from.
        assert_eq!(mixed(&run(&mut tracker, &project, 2, 0..10, FRAME_30)), 0);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..2, FRAME_30);
        let first = run(&mut tracker, &project, 2, 2..20, FRAME_30);
        assert_eq!(mixed(&first), 14);
        // Setting the same scene in the middle of a fade changes nothing.
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..2, FRAME_30);
        let mut steps = run(&mut tracker, &project, 2, 2..8, FRAME_30);
        steps.extend(run(&mut tracker, &project, 2, 8..20, FRAME_30));
        assert_eq!(mixed(&steps), 14);
    }

    #[test]
    fn another_project_a_removed_scene_or_no_scene_cuts() {
        let project = linear(500.0);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..2, FRAME_30);
        let fade = [transition(10, "fade", 500.0, &json!({}))];
        let other = document(&id(101), &fade, &[(1, None), (2, Some(10))]);
        assert_eq!(mixed(&run(&mut tracker, &other, 2, 2..10, FRAME_30)), 0);

        // The scene Program left is gone from the new revision of the document.
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..2, FRAME_30);
        let fade = [transition(10, "fade", 500.0, &json!({}))];
        let removed = document(&id(100), &fade, &[(2, Some(10)), (3, None)]);
        assert_eq!(mixed(&run(&mut tracker, &removed, 2, 2..10, FRAME_30)), 0);

        // No scene at all, then a scene again.
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..2, FRAME_30);
        let none = ProgramView {
            project: Some(Arc::clone(&project)),
            scene_id: None,
        };
        assert_eq!(tracker.step(&none, 2, FRAME_30), (Mix::None, false));
        assert_eq!(mixed(&run(&mut tracker, &project, 2, 3..10, FRAME_30)), 0);
    }

    #[test]
    fn a_skipped_frame_jumps_the_progress() {
        let project = linear(500.0);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        let (Mix::Capture { held: first }, _) = tracker.step(&view(&project, 2), 1, FRAME_30) else {
            panic!("no capture");
        };
        let (Mix::Held { held: next }, _) = tracker.step(&view(&project, 2), 6, FRAME_30) else {
            panic!("no mix");
        };
        let expected = 1.0 - 6.0 * FRAME_30 as f32 / 500.0;
        assert!((next - expected).abs() < 1e-5, "{first} then {next}");
        assert_eq!(tracker.step(&view(&project, 2), 16, FRAME_30), (Mix::None, false));
    }

    #[test]
    fn reset_forgets_the_scene_and_the_fade() {
        let project = linear(500.0);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        run(&mut tracker, &project, 2, 1..4, FRAME_30);
        tracker.reset();
        assert_eq!(mixed(&run(&mut tracker, &project, 2, 4..20, FRAME_30)), 0);
        // Even a change right after the reset is the first frame of the clock.
        tracker.reset();
        assert_eq!(tracker.step(&view(&project, 1), 0, FRAME_30), (Mix::None, false));
    }

    #[test]
    fn a_new_revision_in_the_middle_of_a_fade_keeps_it_running() {
        let project = linear(500.0);
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        let mut steps = run(&mut tracker, &project, 2, 1..5, FRAME_30);
        // The same project with a 100 ms fade, one revision later.
        let mut next = (*linear(100.0)).clone();
        next.revision = 2;
        steps.extend(run(&mut tracker, &Arc::new(next), 2, 5..30, FRAME_30));
        assert_eq!(mixed(&steps), 14);
    }

    #[test]
    fn a_change_in_the_middle_of_a_fade_captures_again() {
        let project = with(
            transition(10, "fade", 500.0, &json!({})),
            transition(11, "fade", 300.0, &json!({})),
        );
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        run(&mut tracker, &project, 2, 1..6, FRAME_30);
        let (mix, started) = tracker.step(&view(&project, 3), 6, FRAME_30);
        assert!(started && matches!(mix, Mix::Capture { .. }), "{mix:?}");
        // The new fade lasts 300 ms: 8 mixed frames in all, this one included.
        let rest = run(&mut tracker, &project, 3, 7..30, FRAME_30);
        assert_eq!(mixed(&rest), 7);
        // Back to scene 1, which has no transition, in the middle of a fade: a cut.
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        run(&mut tracker, &project, 2, 1..6, FRAME_30);
        assert_eq!(mixed(&run(&mut tracker, &project, 1, 6..20, FRAME_30)), 0);
    }

    #[test]
    fn a_transition_played_as_a_cut_is_logged_once() {
        let project = with(
            transition(10, "slide", 400.0, &json!({ "direction": "left" })),
            transition(11, "cut", 0.0, &json!({})),
        );
        let mut tracker = TransitionTracker::default();
        run(&mut tracker, &project, 1, 0..1, FRAME_30);
        run(&mut tracker, &project, 2, 1..2, FRAME_30);
        run(&mut tracker, &project, 1, 2..3, FRAME_30);
        run(&mut tracker, &project, 2, 3..4, FRAME_30);
        assert_eq!(tracker.logged.len(), 1);
    }
}
