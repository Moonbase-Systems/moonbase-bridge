//! Listener, HTTP routes, and the shared connection state.

use std::fmt;
use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::header::{CONTENT_LENGTH, HOST, ORIGIN, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bridge_contract::{
    AssetList, BridgeHello, CONTRACT_VERSION, Capabilities, ErrorCode, ErrorPayload, HealthResponse,
};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, watch};
use tower_http::cors::{AllowHeaders, AllowOrigin, AllowPrivateNetwork, CorsLayer};

use crate::app::Application;
use crate::assets::{AssetStore, StoreError};
use crate::cameras::{DirectorCameraSource, director_camera};
use crate::linger::LingeringListener;
use crate::microphones::{DirectorSoundSource, director_microphone};
use crate::preview::{PreviewSource, SourcePreviewSource, program_mjpeg, scene_mjpeg, source_mjpeg};
use crate::publisher::Publisher;
use crate::socket;

/// Features Bridge learned after it began to listen, such as `browser_source` on Linux, whose engine
/// is downloaded. `bridge.hello` of every later connection has them.
#[derive(Debug, Clone, Default)]
pub struct LateFeatures(Arc<std::sync::Mutex<Vec<String>>>);

impl LateFeatures {
    /// Announces `feature` from now on. Twice is once.
    pub fn add(&self, feature: &str) {
        let mut names = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !names.iter().any(|name| name == feature) {
            names.push(feature.to_owned());
        }
    }

    /// `features` and the late ones.
    pub(crate) fn extend(&self, features: &mut Vec<String>) {
        let names = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for name in names.iter() {
            if !features.contains(name) {
                features.push(name.clone());
            }
        }
    }
}

/// How many browser origins, which port, and what `bridge.hello` should say.
#[derive(Debug, Clone)]
pub struct Config {
    /// TCP port on `127.0.0.1`. `0` asks the operating system for a free port.
    pub port: u16,
    /// Exact `Origin` values a browser may use. An empty list allows only clients that omit `Origin`.
    pub origins: Vec<String>,
    /// Package version reported by `/health` and `bridge.hello`.
    pub bridge_version: String,
    /// Device backend, encoders, and feature flags announced in `bridge.hello`.
    pub capabilities: Capabilities,
    /// Feature flags that come later.
    pub late_features: LateFeatures,
    /// Where uploaded files go. `None` answers `404` on `/assets` (no `asset_upload` feature).
    pub assets: Option<Arc<AssetStore>>,
    /// Program frames for `GET /program.mjpeg`. `None` answers `404` (no `program_preview` feature).
    pub preview: Option<PreviewSource>,
    /// The chosen scene for `GET /preview.mjpeg`. `None` answers `404` (no `scene_preview` feature).
    pub scene_preview: Option<PreviewSource>,
    /// Sources for `GET /sources/{sourceId}.mjpeg`. `None` answers `404`.
    pub source_previews: Option<SourcePreviewSource>,
    /// Camera pictures for `GET /director/cameras/{file}`. `None` answers `404`.
    pub director_cameras: Option<DirectorCameraSource>,
    /// Microphone sound for `GET /director/microphones/{file}`. `None` answers `404`.
    pub director_sound: Option<DirectorSoundSource>,
}

/// Failure to start the listener.
#[derive(Debug, Error)]
pub enum BindError {
    /// `origin` is empty or not a valid HTTP header value.
    #[error("invalid origin `{origin}`")]
    InvalidOrigin {
        /// The rejected value.
        origin: String,
    },
    /// The loopback port could not be bound.
    #[error("cannot listen on 127.0.0.1:{port}: {source}")]
    Listen {
        /// Port from [`Config::port`].
        port: u16,
        /// Operating system error.
        #[source]
        source: std::io::Error,
    },
}

/// Open WebSocket count. Cheap to clone; the count stays shared with the server.
#[derive(Clone, Debug)]
pub struct Connections {
    connections: Arc<AtomicUsize>,
}

impl Connections {
    /// Sockets that completed the HTTP upgrade, including those still in the handshake.
    pub fn open(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

/// Bound server. [`Server::serve`] accepts connections until the shutdown future completes.
pub struct Server {
    listener: TcpListener,
    local_addr: SocketAddr,
    router: Router,
    shutdown_tx: watch::Sender<bool>,
    connections: Arc<AtomicUsize>,
}

impl fmt::Debug for Server {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Server")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Listens on `127.0.0.1` and builds the application with the process-wide [`Publisher`].
    ///
    /// `build` receives the publisher every connection uses. The returned publisher is that same
    /// handle. Commands after `hello` run one at a time. `hello` itself does not enter
    /// [`Application::handle`](crate::Application::handle).
    pub async fn bind<A, Build>(config: Config, build: Build) -> Result<(Self, Publisher), BindError>
    where
        A: Application,
        Build: FnOnce(Publisher) -> A,
    {
        let origins = parse_origins(&config.origins)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port))
            .await
            .map_err(|source| BindError::Listen {
                port: config.port,
                source,
            })?;
        let local_addr = listener.local_addr().map_err(|source| BindError::Listen {
            port: config.port,
            source,
        })?;

        let publisher = Publisher::new();
        let app = build(publisher.clone());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let connections = Arc::new(AtomicUsize::new(0));
        let hello = Arc::new(BridgeHello {
            contract: CONTRACT_VERSION,
            bridge_version: config.bridge_version,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            capabilities: config.capabilities,
        });
        let state = AppState {
            app: Arc::new(app),
            lock: Arc::new(Mutex::new(())),
            publisher: publisher.clone(),
            origins: origins.into(),
            connections: Arc::clone(&connections),
            shutdown: shutdown_rx,
            hello,
            late_features: config.late_features,
            assets: config.assets,
            preview: config.preview,
            scene_preview: config.scene_preview,
            source_previews: config.source_previews,
            director_cameras: config.director_cameras,
            director_sound: config.director_sound,
        };
        let router = router(state);

        Ok((
            Self {
                listener,
                local_addr,
                router,
                shutdown_tx,
                connections,
            },
            publisher,
        ))
    }

    /// Address the listener actually bound. The port differs from [`Config::port`] when that was `0`.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Shared counter of upgraded sockets.
    pub fn connections(&self) -> Connections {
        Connections {
            connections: Arc::clone(&self.connections),
        }
    }

    /// Serves until `shutdown` completes, then asks every socket to close with `1001`.
    pub async fn serve(self, shutdown: impl Future<Output = ()> + Send + 'static) -> std::io::Result<()> {
        let Self {
            listener,
            router,
            shutdown_tx,
            ..
        } = self;
        axum::serve(LingeringListener(listener), router)
            .with_graceful_shutdown(async move {
                shutdown.await;
                let _ = shutdown_tx.send(true);
            })
            .await
    }
}

pub(crate) struct AppState<A> {
    pub(crate) app: Arc<A>,
    pub(crate) lock: Arc<Mutex<()>>,
    pub(crate) publisher: Publisher,
    pub(crate) origins: Arc<[HeaderValue]>,
    pub(crate) connections: Arc<AtomicUsize>,
    pub(crate) shutdown: watch::Receiver<bool>,
    pub(crate) hello: Arc<BridgeHello>,
    pub(crate) late_features: LateFeatures,
    pub(crate) assets: Option<Arc<AssetStore>>,
    pub(crate) preview: Option<PreviewSource>,
    pub(crate) scene_preview: Option<PreviewSource>,
    pub(crate) source_previews: Option<SourcePreviewSource>,
    pub(crate) director_cameras: Option<DirectorCameraSource>,
    pub(crate) director_sound: Option<DirectorSoundSource>,
}

impl<A> Clone for AppState<A> {
    fn clone(&self) -> Self {
        Self {
            app: Arc::clone(&self.app),
            lock: Arc::clone(&self.lock),
            publisher: self.publisher.clone(),
            origins: Arc::clone(&self.origins),
            connections: Arc::clone(&self.connections),
            shutdown: self.shutdown.clone(),
            hello: Arc::clone(&self.hello),
            late_features: self.late_features.clone(),
            assets: self.assets.clone(),
            preview: self.preview.clone(),
            scene_preview: self.scene_preview.clone(),
            source_previews: self.source_previews.clone(),
            director_cameras: self.director_cameras.clone(),
            director_sound: self.director_sound.clone(),
        }
    }
}

fn router<A: Application>(state: AppState<A>) -> Router {
    let cors = cors_layer(&state.origins);
    Router::new()
        .route("/health", get(health::<A>))
        .route("/ws", get(ws::<A>))
        .route("/assets/missing", post(assets_missing::<A>))
        .route(
            "/assets/{sha256}",
            put(asset_upload::<A>).layer(DefaultBodyLimit::disable()),
        )
        .route("/program.mjpeg", get(program_mjpeg::<A>))
        .route("/preview.mjpeg", get(scene_mjpeg::<A>))
        .route("/sources/{file}", get(source_mjpeg::<A>))
        .route("/director/cameras/{file}", get(director_camera::<A>))
        .route("/director/microphones/{file}", get(director_microphone::<A>))
        .layer(cors)
        // Added after the CORS layer, so it runs first: also for preflights, before any body is read.
        .layer(middleware::from_fn(check_host))
        .with_state(state)
}

fn cors_layer(origins: &[HeaderValue]) -> CorsLayer {
    let allowed = origins.to_vec();
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins.to_vec()))
        .allow_methods([Method::GET, Method::POST, Method::PUT])
        .allow_headers(AllowHeaders::mirror_request())
        // Studio waits as long as a busy preview asks, so it must be able to read the header.
        .expose_headers([RETRY_AFTER])
        .allow_private_network(AllowPrivateNetwork::predicate(move |origin, _parts| {
            allowed.iter().any(|candidate| candidate == origin)
        }))
}

async fn health<A: Application>(State(state): State<AppState<A>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        contract: state.hello.contract,
        bridge_version: state.hello.bridge_version.clone(),
        os: state.hello.os.clone(),
        arch: state.hello.arch.clone(),
    })
}

async fn ws<A: Application>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    match decide_origin(&state.origins, headers.get(ORIGIN)) {
        OriginDecision::Allow(origin) => {
            let state = state.clone();
            upgrade
                .max_message_size(bridge_contract::MAX_FRAME_BYTES)
                .max_frame_size(bridge_contract::MAX_FRAME_BYTES)
                .on_upgrade(move |socket| socket::run(socket, state, origin))
        }
        OriginDecision::Reject(origin) => {
            tracing::warn!(origin, "rejected websocket origin");
            StatusCode::FORBIDDEN.into_response()
        }
    }
}

/// `POST /assets/missing`: the digests Bridge does not have.
async fn assets_missing<A: Application>(
    State(state): State<AppState<A>>,
    headers: HeaderMap,
    body: Result<Json<AssetList>, JsonRejection>,
) -> Response {
    let store = match asset_access(&state, &headers) {
        Ok(store) => store,
        Err(status) => return status.into_response(),
    };
    match body {
        Ok(Json(list)) => Json(AssetList {
            sha256: store.missing(&list.sha256),
        })
        .into_response(),
        Err(rejection) => error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidPayload,
            rejection.body_text(),
        ),
    }
}

/// `PUT /assets/{sha256}`: one file, checked against its digest while it streams to disk.
async fn asset_upload<A: Application>(
    State(state): State<AppState<A>>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let store = match asset_access(&state, &headers) {
        Ok(store) => store,
        Err(status) => return status.into_response(),
    };
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    match store.store(&sha256, declared, body.into_data_stream()).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => {
            tracing::warn!(%error, "asset upload refused");
            let status = match error {
                StoreError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
                StoreError::BadName(_) | StoreError::Mismatch { .. } | StoreError::Body(_) => StatusCode::BAD_REQUEST,
                StoreError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            let code = if status == StatusCode::INTERNAL_SERVER_ERROR {
                ErrorCode::Internal
            } else {
                ErrorCode::InvalidPayload
            };
            error_response(status, code, error.to_string())
        }
    }
}

/// The store, or the status that refuses the request: `403` for a foreign `Origin`, `404`
/// when this Bridge does not take uploads.
fn asset_access<A>(state: &AppState<A>, headers: &HeaderMap) -> Result<Arc<AssetStore>, StatusCode> {
    if let OriginDecision::Reject(origin) = decide_origin(&state.origins, headers.get(ORIGIN)) {
        tracing::warn!(origin, "rejected asset request origin");
        return Err(StatusCode::FORBIDDEN);
    }
    state.assets.clone().ok_or(StatusCode::NOT_FOUND)
}

fn error_response(status: StatusCode, code: ErrorCode, message: String) -> Response {
    (
        status,
        Json(ErrorPayload {
            code,
            message,
            details: None,
        }),
    )
        .into_response()
}

/// Refuses a request whose `Host` or request address names anything but a loopback-style name
/// (ADR-007). A page whose DNS name points at 127.0.0.1 sends no `Origin` for an `<img>` or a
/// simple request, so the name is the only thing that tells it apart from Studio.
async fn check_host(request: Request<Body>, next: Next) -> Response {
    let hosts = request.headers().get_all(HOST);
    let mut allowed = hosts.iter().all(|value| value.to_str().is_ok_and(host_allowed));
    if let Some(authority) = request.uri().authority() {
        allowed &= host_allowed(authority.as_str());
    }
    if !allowed {
        let host = hosts
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        tracing::warn!(host, "rejected request host");
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

/// `localhost` in any case, an IPv4 literal, or an IPv6 literal in brackets, with an optional
/// port. The port is not compared. Nothing else counts as an IP, and no other name is allowed.
pub(crate) fn host_allowed(authority: &str) -> bool {
    let name = if let Some(rest) = authority.strip_prefix('[') {
        let Some((inner, tail)) = rest.split_once(']') else {
            return false;
        };
        return inner.parse::<Ipv6Addr>().is_ok() && port_allowed(tail);
    } else {
        match authority.split_once(':') {
            Some((name, port)) => {
                if !port_allowed(&format!(":{port}")) {
                    return false;
                }
                name
            }
            None => authority,
        }
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<Ipv4Addr>().is_ok()
}

/// An empty tail, or `:` followed by digits only.
fn port_allowed(tail: &str) -> bool {
    match tail.strip_prefix(':') {
        None => tail.is_empty(),
        Some(port) => !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

pub(crate) enum OriginDecision {
    Allow(String),
    Reject(String),
}

pub(crate) fn decide_origin(allowed: &[HeaderValue], header: Option<&HeaderValue>) -> OriginDecision {
    let Some(header) = header else {
        return OriginDecision::Allow(String::from("-"));
    };
    match header.to_str() {
        Ok(origin)
            if allowed
                .iter()
                .any(|candidate| candidate.as_bytes() == origin.as_bytes()) =>
        {
            OriginDecision::Allow(origin.to_owned())
        }
        Ok(origin) => OriginDecision::Reject(origin.to_owned()),
        Err(_) => OriginDecision::Reject(String::from("(invalid)")),
    }
}

fn parse_origins(origins: &[String]) -> Result<Vec<HeaderValue>, BindError> {
    let mut parsed = Vec::with_capacity(origins.len());
    for origin in origins {
        if origin.is_empty() {
            return Err(BindError::InvalidOrigin { origin: origin.clone() });
        }
        let value = HeaderValue::from_str(origin).map_err(|_| BindError::InvalidOrigin { origin: origin.clone() })?;
        if parsed.contains(&value) {
            continue;
        }
        parsed.push(value);
    }
    Ok(parsed)
}
