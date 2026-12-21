//! The model, loaded through ONNX Runtime from the package folder.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use tracing::info;

use crate::{FaceBox, FaceError, FacePicture, INPUT_HEIGHT, INPUT_WIDTH, decode, input_tensor};

/// Anchors of the model: `scores` is `[1, ANCHORS, 2]`, `boxes` `[1, ANCHORS, 4]`.
const ANCHORS: i64 = 4420;
const SCORES: &str = "scores";
const BOXES: &str = "boxes";

static LIBRARY_LOADED: AtomicBool = AtomicBool::new(false);

/// ONNX Runtime keeps the library it loaded first until the process ends, and a second
/// `init_from` silently keeps using it. When this is `true`, a load that failed later (model,
/// shapes) cannot be repaired by fetching the package again: Bridge has to restart.
pub fn library_loaded() -> bool {
    LIBRARY_LOADED.load(Ordering::SeqCst)
}

/// The loaded model. Not `Sync`: one thread owns it.
pub struct Detector {
    // The session keeps its own clone of the environment; this one is held for clarity.
    _env: Environment,
    session: Session,
    input: String,
}

impl std::fmt::Debug for Detector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Detector")
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

fn load_error(error: impl std::fmt::Display) -> FaceError {
    FaceError::Load(error.to_string())
}

impl Detector {
    /// Loads ONNX Runtime from `runtime` (it must be version 1.31) and the model from `model`.
    /// Call it inside `catch_unwind`: the library is native code.
    pub fn load(runtime: &Path, model: &Path) -> Result<Self, FaceError> {
        let version = ort::util::probe(runtime);
        if version != Some(31) {
            return Err(FaceError::WrongRuntime(version));
        }
        let builder = ort::init_from(runtime).map_err(load_error)?;
        LIBRARY_LOADED.store(true, Ordering::SeqCst);
        let env = builder
            .with_name("moonbase-faces")
            .with_telemetry(false)
            .build()
            .map_err(load_error)?;
        let mut builder = Session::builder(&env).map_err(load_error)?;
        builder = builder.with_intra_threads(1).map_err(load_error)?;
        builder = builder.with_inter_threads(1).map_err(load_error)?;
        let session = builder.commit_from_file(model).map_err(load_error)?;
        let inputs: Vec<&str> = session.inputs().iter().map(ort::value::Outlet::name).collect();
        let outputs: Vec<&str> = session.outputs().iter().map(ort::value::Outlet::name).collect();
        info!(?inputs, ?outputs, "the face model is loaded");
        let input = inputs
            .first()
            .ok_or_else(|| FaceError::Shape("the model has no input".to_owned()))?
            .to_string();
        for name in [SCORES, BOXES] {
            if !outputs.contains(&name) {
                return Err(FaceError::Shape(format!(
                    "the model has no output `{name}`, it has {outputs:?}"
                )));
            }
        }
        Ok(Self {
            _env: env,
            session,
            input,
        })
    }

    /// Faces in the picture. An empty or short picture is the caller's mistake and gives
    /// `Shape` too, so the caller must check pictures before it counts errors of the model.
    pub fn detect(&mut self, picture: &FacePicture) -> Result<Vec<FaceBox>, FaceError> {
        let data = input_tensor(picture.width, picture.height, &picture.rgba)
            .ok_or_else(|| FaceError::Shape("the picture is empty or short".to_owned()))?;
        let shape = [1_usize, 3, INPUT_HEIGHT as usize, INPUT_WIDTH as usize];
        let tensor = Tensor::from_array((shape, data.into_boxed_slice())).map_err(|e| FaceError::Run(e.to_string()))?;
        let outputs = self
            .session
            .run(ort::inputs![self.input.as_str() => tensor])
            .map_err(|e| FaceError::Run(e.to_string()))?;
        let (score_shape, scores) = outputs[SCORES]
            .try_extract_tensor::<f32>()
            .map_err(|e| FaceError::Run(e.to_string()))?;
        let (box_shape, boxes) = outputs[BOXES]
            .try_extract_tensor::<f32>()
            .map_err(|e| FaceError::Run(e.to_string()))?;
        if score_shape[..] != [1, ANCHORS, 2] || box_shape[..] != [1, ANCHORS, 4] {
            return Err(FaceError::Shape(format!("scores {score_shape:?}, boxes {box_shape:?}")));
        }
        Ok(decode(scores, boxes))
    }
}
