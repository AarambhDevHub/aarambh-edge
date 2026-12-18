//! users-svc: the user directory (read and change roles). Admin only.
//!
//! * `GET /api/users`
//! * `GET /api/users/{id}`
//! * `PUT /api/users/{id}/role`   body: `{ "role": "Manager" }`

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, put},
};
use edge_types::{Role, User};
use serde::Deserialize;
use svc_kit::{ApiError, Identity, ServiceInfo};

#[derive(Clone)]
pub struct Store(Arc<Mutex<Vec<User>>>);

impl Store {
    pub fn seeded() -> Self {
        let user =
            |id, name: &str, email: &str, role| User { id, name: name.into(), email: email.into(), role };
        Self(Arc::new(Mutex::new(vec![
            user(1, "Asha Admin", "admin@aarambh.dev", Role::Admin),
            user(2, "Mihir Manager", "manager@aarambh.dev", Role::Manager),
            user(3, "Veda Viewer", "viewer@aarambh.dev", Role::Viewer),
        ])))
    }
}

#[derive(Debug, Deserialize)]
pub struct RoleChange {
    pub role: Role,
}

async fn list(who: Identity, State(store): State<Store>) -> Result<Json<Vec<User>>, ApiError> {
    who.require(Role::Admin)?;
    Ok(Json(store.0.lock().expect("store lock").clone()))
}

async fn detail(
    who: Identity,
    State(store): State<Store>,
    Path(id): Path<u32>,
) -> Result<Json<User>, ApiError> {
    who.require(Role::Admin)?;
    let users = store.0.lock().expect("store lock");
    users.iter().find(|u| u.id == id).cloned().map(Json).ok_or_else(|| ApiError::not_found("User"))
}

async fn set_role(
    who: Identity,
    State(store): State<Store>,
    Path(id): Path<u32>,
    Json(body): Json<RoleChange>,
) -> Result<Json<User>, ApiError> {
    who.require(Role::Admin)?;
    let mut users = store.0.lock().expect("store lock");
    let admins = users.iter().filter(|u| u.role == Role::Admin).count();
    let target = users.iter_mut().find(|u| u.id == id).ok_or_else(|| ApiError::not_found("User"))?;
    if target.role == Role::Admin && body.role != Role::Admin && admins == 1 {
        return Err(ApiError::new(StatusCode::CONFLICT, "The last administrator cannot be demoted"));
    }
    target.role = body.role;
    Ok(Json(target.clone()))
}

pub fn routes(store: Store) -> Router {
    Router::new()
        .route("/api/users", get(list))
        .route("/api/users/{id}", get(detail))
        .route("/api/users/{id}/role", put(set_role))
        .with_state(store)
}

#[tokio::main]
async fn main() {
    svc_kit::init_tracing("users_svc=info,tower_http=info");
    let port = svc_kit::port_from_env(9103);
    let info = ServiceInfo::from_env("users-svc", port);
    tracing::info!(served_by = %info.served_by(), "starting");
    svc_kit::serve(svc_kit::app(info, routes(Store::seeded())), port).await;
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    async fn call(
        app: Router,
        method: &str,
        uri: &str,
        role: Role,
        body: &str,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
        for (k, v) in svc_kit::identity_headers(1, role) {
            req = req.header(k, v);
        }
        let res = app.oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn only_admins_may_list() {
        let app = routes(Store::seeded());
        let (status, _) = call(app.clone(), "GET", "/api/users", Role::Manager, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = call(app, "GET", "/api/users", Role::Admin, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn role_changes_work_but_the_last_admin_is_protected() {
        let app = routes(Store::seeded());
        let (status, body) =
            call(app.clone(), "PUT", "/api/users/3/role", Role::Admin, r#"{"role":"Manager"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "Manager");
        let (status, _) = call(app, "PUT", "/api/users/1/role", Role::Admin, r#"{"role":"Viewer"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
}
