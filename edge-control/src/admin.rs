//! The admin API behind the dashboard. Administrators only, and every change needs
//! the CSRF header (enforced by the router layer).

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    extract::{Path, State},
};
use edge_types::{Lane, RouteTable, ServiceDef, Slot};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    auth::AdminUser,
    error::ApiError,
    store::{Store, StoreError},
};

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::NotFound(_) => ApiError::not_found(err.to_string()),
            StoreError::Invalid(_) => ApiError::bad_request(err.to_string()),
            StoreError::Io(_) => ApiError::internal(err.to_string()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ServiceView {
    #[serde(flatten)]
    pub def: ServiceDef,
    /// Health of the **active** slot's members, as the lane's proxy last reported it.
    /// Missing members mean "not reported yet".
    pub health: BTreeMap<String, bool>,
}

#[derive(Debug, Serialize)]
pub struct ProxyView {
    pub lane: Lane,
    pub instance: String,
    pub table_version: u64,
    pub age_secs: f64,
    /// `true` when the proxy has not reported for a while (probably down).
    pub stale: bool,
}

#[derive(Debug, Serialize)]
pub struct Overview {
    pub registry_version: u64,
    pub services: Vec<ServiceView>,
    pub proxies: Vec<ProxyView>,
}

fn overview(store: &Store) -> Overview {
    let services = store
        .registry()
        .services
        .into_iter()
        .map(|def| ServiceView { health: store.health_of(def.lane, &def.name), def })
        .collect();
    let proxies = store
        .proxies()
        .into_iter()
        .map(|(lane, instance, table_version, age_secs)| ProxyView {
            lane,
            instance,
            table_version,
            age_secs,
            stale: age_secs > 10.0,
        })
        .collect();
    Overview { registry_version: store.version(), services, proxies }
}

/// `GET /admin/api/services`
pub async fn list(_: AdminUser, State(state): State<Arc<AppState>>) -> Json<Overview> {
    Json(overview(&state.store))
}

/// `GET /admin/api/table/{lane}`: exactly what that lane's proxy receives.
pub async fn table(
    _: AdminUser,
    State(state): State<Arc<AppState>>,
    Path(lane): Path<String>,
) -> Result<Json<RouteTable>, ApiError> {
    let lane: Lane = lane.parse().map_err(ApiError::bad_request)?;
    Ok(Json(state.store.table(lane)))
}

#[derive(Debug, Deserialize)]
pub struct EnabledBody {
    pub enabled: bool,
}

/// `POST /admin/api/services/{name}/enabled`
pub async fn set_enabled(
    AdminUser(admin): AdminUser,
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<EnabledBody>,
) -> Result<Json<ServiceDef>, ApiError> {
    let def = state.store.set_enabled(&name, body.enabled)?;
    tracing::info!(admin = %admin.email, service = %name, enabled = body.enabled, "service enabled/disabled");
    Ok(Json(def))
}

#[derive(Debug, Deserialize)]
pub struct SlotBody {
    pub slot: Slot,
}

/// `POST /admin/api/services/{name}/slot`: the blue/green switch.
pub async fn set_slot(
    AdminUser(admin): AdminUser,
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<SlotBody>,
) -> Result<Json<ServiceDef>, ApiError> {
    let def = state.store.set_active_slot(&name, body.slot)?;
    tracing::info!(admin = %admin.email, service = %name, slot = %body.slot, "active slot switched");
    Ok(Json(def))
}

#[derive(Debug, Deserialize)]
pub struct MembersBody {
    pub members: Vec<String>,
}

/// `PUT /admin/api/services/{name}/pool/{slot}`
pub async fn set_members(
    AdminUser(admin): AdminUser,
    State(state): State<Arc<AppState>>,
    Path((name, slot)): Path<(String, String)>,
    Json(body): Json<MembersBody>,
) -> Result<Json<ServiceDef>, ApiError> {
    let slot: Slot = slot.parse().map_err(ApiError::bad_request)?;
    let def = state.store.set_members(&name, slot, body.members)?;
    tracing::info!(admin = %admin.email, service = %name, %slot, "pool members replaced");
    Ok(Json(def))
}
