//! Listener, HTTP routes, and the shared connection state.

use std::fmt;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::header::ORIGIN;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bridge_contract::{BridgeHello, CONTRACT_VERSION, Capabilities, HealthResponse};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, watch};
use tower_http::cors::{AllowHeaders, AllowOrigin, AllowPrivateNetwork, CorsLayer};

use crate::app::Application;
use crate::linger::LingeringListener;
use crate::publisher::Publisher;
use crate::socket;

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
        }
    }
}

fn router<A: Application>(state: AppState<A>) -> Router {
    let cors = cors_layer(&state.origins);
    Router::new()
        .route("/health", get(health::<A>))
        .route("/ws", get(ws::<A>))
        .layer(cors)
        .with_state(state)
}

fn cors_layer(origins: &[HeaderValue]) -> CorsLayer {
    let allowed = origins.to_vec();
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins.to_vec()))
        .allow_methods([Method::GET])
        .allow_headers(AllowHeaders::mirror_request())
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
    headers: axum::http::HeaderMap,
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

enum OriginDecision {
    Allow(String),
    Reject(String),
}

fn decide_origin(allowed: &[HeaderValue], header: Option<&HeaderValue>) -> OriginDecision {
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
