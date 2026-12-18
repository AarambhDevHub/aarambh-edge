//! Everything the three demo microservices have in common.
//!
//! A service trusts **only** the identity headers set by the edge
//! (`x-user-id`, `x-user-role`, `x-user-email`). It never parses a token and
//! never sees the cookie. That is safe because the services are not published to
//! the outside world: the only way in is through the proxy, which strips any
//! client-supplied copy of those headers.

use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{FromRequestParts, Request, State},
    http::{HeaderName, HeaderValue, StatusCode, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use edge_types::{ApiMessage, HDR_USER_EMAIL, HDR_USER_ID, HDR_USER_ROLE, Role};
use serde_json::json;
use tracing_subscriber::{EnvFilter, fmt};

/// Who this process is. Shown in `/health` and in the `x-served-by` response header,
/// which makes blue/green switches visible with a plain `curl -i`.
#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub name: String,
    pub slot: String,
    pub instance: String,
}

impl ServiceInfo {
    /// `SLOT` (default `blue`) and `INSTANCE` (default `<name>-<port>`).
    pub fn from_env(name: &str, port: u16) -> Self {
        Self {
            name: name.to_string(),
            slot: std::env::var("SLOT").unwrap_or_else(|_| "blue".into()),
            instance: std::env::var("INSTANCE").unwrap_or_else(|_| format!("{name}-{port}")),
        }
    }

    pub fn served_by(&self) -> String {
        format!("{}/{}/{}", self.name, self.slot, self.instance)
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// `{ "message": "..." }` with a status code, like every other error in the system.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, format!("{what} not found"))
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(ApiMessage { message: self.message })).into_response()
    }
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

/// The caller, as vouched for by the edge.
#[derive(Debug, Clone)]
pub struct Identity {
    pub id: u32,
    pub role: Role,
    pub email: String,
}

impl Identity {
    /// Defence in depth: the edge already checked the route's `min_role`, but a service
    /// that guards its own write endpoints keeps working if it is ever exposed by mistake.
    pub fn require(&self, min: Role) -> Result<(), ApiError> {
        if self.role >= min {
            Ok(())
        } else {
            Err(ApiError::new(StatusCode::FORBIDDEN, format!("This needs the {min} role")))
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Identity {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let header = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
        let id = header(HDR_USER_ID).and_then(|v| v.parse::<u32>().ok());
        let role = header(HDR_USER_ROLE).and_then(Role::parse);
        match (id, role) {
            (Some(id), Some(role)) => {
                Ok(Identity { id, role, email: header(HDR_USER_EMAIL).unwrap_or_default().to_string() })
            }
            _ => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "Missing identity headers: call this through the edge",
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// App wrapper and serving
// ---------------------------------------------------------------------------

async fn add_served_by(State(info): State<ServiceInfo>, req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    if let Ok(value) = HeaderValue::from_str(&info.served_by()) {
        response.headers_mut().insert(HeaderName::from_static("x-served-by"), value);
    }
    response
}

async fn health(State(info): State<ServiceInfo>) -> Json<serde_json::Value> {
    Json(json!({ "status": "ok", "service": info.name, "slot": info.slot, "instance": info.instance }))
}

/// Wraps a service's own routes with `/health`, the `x-served-by` header and request tracing.
pub fn app(info: ServiceInfo, routes: Router) -> Router {
    Router::new()
        .route("/health", get(health).with_state(info.clone()))
        .merge(routes)
        .layer(middleware::from_fn_with_state(info, add_served_by))
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

pub fn init_tracing(default_filter: &str) {
    fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter)))
        .init();
}

/// The port from `PORT`, or the default.
pub fn port_from_env(default: u16) -> u16 {
    std::env::var("PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Binds `BIND` (default `127.0.0.1`, so a service is private unless you say otherwise)
/// and serves until Ctrl+C or SIGTERM.
pub async fn serve(app: Router, port: u16) {
    let host = std::env::var("BIND").unwrap_or_else(|_| "127.0.0.1".into());
    let addr: SocketAddr = format!("{host}:{port}").parse().expect("BIND/PORT must form a socket address");
    let listener = tokio::net::TcpListener::bind(addr).await.expect("failed to bind");
    tracing::info!("listening on http://{addr}");
    axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await.expect("server error");
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
    tracing::info!("shutting down");
}

/// Test helper: the identity headers the edge would add.
pub fn identity_headers(id: u32, role: Role) -> [(&'static str, String); 3] {
    [
        (HDR_USER_ID, id.to_string()),
        (HDR_USER_ROLE, role.as_str().to_string()),
        (HDR_USER_EMAIL, format!("user{id}@example.dev")),
    ]
}
