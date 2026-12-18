//! Aarambh Edge control plane.
//!
//! It never carries user traffic. It owns three things:
//!
//! 1. **Identity**: login, logout and `GET /api/me` (the cookie is signed here).
//! 2. **The registry**: which services exist, which blue/green slot is active.
//!    It turns that into one [`RouteTable`](edge_types::RouteTable) per lane.
//! 3. **The admin surface**: a JSON API plus a small dashboard.
//!
//! The data plane (the Pingora proxy) polls `GET /internal/routes` and reports
//! backend health to `POST /internal/health`.

pub mod admin;
pub mod auth;
pub mod config;
pub mod error;
pub mod internal;
pub mod store;

use std::sync::Arc;

use axum::{
    Router,
    extract::Request,
    http::{HeaderName, HeaderValue, Method, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
};
use edge_jwt::Keys;
use edge_types::{CSRF_HEADER, CSRF_VALUE};
use tower_http::{set_header::SetResponseHeaderLayer, trace::TraceLayer};

use crate::{auth::StoredUser, config::Config, error::ApiError, store::Store};

pub struct AppState {
    pub config: Config,
    pub keys: Keys,
    pub users: Vec<StoredUser>,
    /// Verified against when the email is unknown (constant-time-ish logins).
    pub dummy_hash: String,
    pub store: Arc<Store>,
}

impl AppState {
    pub fn new(config: Config, store: Arc<Store>) -> Result<Arc<Self>, String> {
        let keys = Keys::new(&config.jwt_secret)?;
        let users = auth::seed_users(&config.demo_password)?;
        let dummy_hash = auth::hash_password("not-a-real-password")?;
        Ok(Arc::new(Self { config, keys, users, dummy_hash, store }))
    }
}

/// Rejects state-changing calls that lack our custom header.
async fn csrf_guard(req: Request, next: Next) -> Response {
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let has_header = req.headers().get(CSRF_HEADER).and_then(|v| v.to_str().ok()) == Some(CSRF_VALUE);
    if safe || has_header {
        next.run(req).await
    } else {
        ApiError::forbidden("Missing CSRF header").into_response()
    }
}

async fn api_not_found() -> ApiError {
    ApiError::not_found("Unknown API route")
}

async fn dashboard() -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "no-store")], Html(include_str!("dashboard.html")))
}

pub fn build_app(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/login", post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/me", get(auth::me))
        .route("/apps", get(list_apps))
        .fallback(api_not_found)
        .layer(middleware::from_fn(csrf_guard));

    let admin = Router::new()
        .route("/services", get(admin::list))
        .route("/table/{lane}", get(admin::table))
        .route("/services/{name}/enabled", post(admin::set_enabled))
        .route("/services/{name}/slot", post(admin::set_slot))
        .route("/services/{name}/pool/{slot}", put(admin::set_members))
        .fallback(api_not_found)
        .layer(middleware::from_fn(csrf_guard));

    let internal = Router::new()
        .route("/routes", get(internal::routes))
        .route("/health", post(internal::health))
        .fallback(api_not_found);

    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/admin", get(dashboard))
        .route("/admin/", get(dashboard))
        .nest("/api", api)
        .nest("/admin/api", admin)
        .nest("/internal", internal)
        .fallback(api_not_found)
        .with_state(state)
        .layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("x-frame-options"),
            HeaderValue::from_static("SAMEORIGIN"),
        ))
        .layer(TraceLayer::new_for_http())
}

/// `GET /api/apps`: the apps the current user may open (same shape as the Aarambh Console).
async fn list_apps(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    auth::AuthUser(user): auth::AuthUser,
) -> axum::Json<Vec<edge_types::AppManifest>> {
    axum::Json(state.store.apps_for(user.role))
}
