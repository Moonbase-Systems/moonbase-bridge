//! HTTP and WebSocket transport for Moonbase Bridge.
//!
//! The process listens on `127.0.0.1`. `GET /health` identifies it. `GET /ws` carries
//! [`bridge_contract`] frames. This crate checks the browser `Origin`, the frame size, and the
//! handshake. `POST /assets/missing` and `PUT /assets/{sha256}` fill the [`AssetStore`]. It does not run the session, devices, or RTMP. That behavior is an [`Application`]
//! supplied by the executable.

mod app;
pub mod assets;
mod cameras;
mod linger;
mod microphones;
mod preview;
mod publisher;
mod scene_choice;
mod server;
mod socket;

pub use app::{Application, ConnectionId, Snapshot};
pub use assets::AssetStore;
pub use cameras::{CameraAnswer, CameraPicture, DirectorCameraSource, DirectorCameras};
pub use microphones::{DirectorSound, DirectorSoundSource, SoundAnswer};
pub use preview::{
    PreviewMeter, PreviewPixels, PreviewSource, PreviewWatch, ProgramPreview, SourcePreviewError, SourcePreviewSource,
    SourcePreviews, SourceWatch,
};
pub use publisher::Publisher;
pub use scene_choice::SceneChoice;
pub use server::{BindError, Config, Connections, LateFeatures, Server};
