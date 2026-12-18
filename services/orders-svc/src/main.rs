//! orders-svc: a tiny in-memory orders API.
//!
//! * `GET  /api/orders?status=&q=`   any signed-in user
//! * `GET  /api/orders/{id}`         any signed-in user
//! * `POST /api/orders`              Manager and above
//! * `POST /api/orders/{id}/status`  Manager and above
//! * `GET  /api/orders/slow?ms=N`    sleeps N ms (max 30000): lets you watch the edge's timeout turn into a 504

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use edge_types::Role;
use serde::{Deserialize, Serialize};
use svc_kit::{ApiError, Identity, ServiceInfo};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pending,
    Paid,
    Shipped,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct Order {
    pub id: u32,
    pub customer: String,
    pub item: String,
    pub amount_cents: u64,
    pub status: Status,
    /// Who created it, taken from the identity header the edge added.
    pub created_by: String,
}

#[derive(Debug, Deserialize)]
pub struct NewOrder {
    pub customer: String,
    pub item: String,
    pub amount_cents: u64,
}

#[derive(Debug, Deserialize)]
pub struct StatusChange {
    pub status: Status,
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub status: Option<Status>,
    pub q: Option<String>,
}

#[derive(Clone)]
pub struct Store(Arc<Mutex<Vec<Order>>>);

impl Store {
    pub fn seeded() -> Self {
        let rows = [
            ("Asha Traders", "Standing desk", 42_900, Status::Paid),
            ("Bluebird Cafe", "Espresso machine", 89_900, Status::Shipped),
            ("Cedar Studio", "Monitor arm", 7_500, Status::Pending),
            ("Delta Labs", "Mechanical keyboard", 12_900, Status::Pending),
            ("Ember Books", "Label printer", 15_400, Status::Cancelled),
        ];
        let orders = rows
            .iter()
            .enumerate()
            .map(|(i, (customer, item, amount, status))| Order {
                id: 1001 + i as u32,
                customer: customer.to_string(),
                item: item.to_string(),
                amount_cents: *amount,
                status: *status,
                created_by: "seed".into(),
            })
            .collect();
        Self(Arc::new(Mutex::new(orders)))
    }
}

async fn list(
    _who: Identity,
    State(store): State<Store>,
    Query(query): Query<ListQuery>,
) -> Json<Vec<Order>> {
    let needle = query.q.map(|q| q.to_lowercase());
    let orders = store.0.lock().expect("store lock");
    let rows = orders
        .iter()
        .filter(|o| query.status.is_none_or(|s| o.status == s))
        .filter(|o| match &needle {
            Some(n) => o.customer.to_lowercase().contains(n) || o.item.to_lowercase().contains(n),
            None => true,
        })
        .cloned()
        .collect();
    Json(rows)
}

#[derive(Debug, Deserialize)]
pub struct SlowQuery {
    pub ms: Option<u64>,
}

/// A deliberately slow endpoint for the "break it on purpose" demos.
async fn slow(_who: Identity, Query(query): Query<SlowQuery>) -> Json<serde_json::Value> {
    let ms = query.ms.unwrap_or(1000).min(30_000);
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    Json(serde_json::json!({ "slept_ms": ms }))
}

async fn detail(
    _who: Identity,
    State(store): State<Store>,
    Path(id): Path<u32>,
) -> Result<Json<Order>, ApiError> {
    let orders = store.0.lock().expect("store lock");
    orders.iter().find(|o| o.id == id).cloned().map(Json).ok_or_else(|| ApiError::not_found("Order"))
}

async fn create(
    who: Identity,
    State(store): State<Store>,
    Json(body): Json<NewOrder>,
) -> Result<(StatusCode, Json<Order>), ApiError> {
    who.require(Role::Manager)?;
    if body.customer.trim().is_empty() || body.item.trim().is_empty() {
        return Err(ApiError::bad_request("customer and item are required"));
    }
    if body.amount_cents == 0 {
        return Err(ApiError::bad_request("amount_cents must be greater than zero"));
    }
    let mut orders = store.0.lock().expect("store lock");
    // Start at one thousand when the list is empty, otherwise one above the largest id.
    let id = orders.iter().map(|o| o.id).max().map_or(1000, |m| m + 1);
    let order = Order {
        id,
        customer: body.customer.trim().to_string(),
        item: body.item.trim().to_string(),
        amount_cents: body.amount_cents,
        status: Status::Pending,
        created_by: who.email,
    };
    orders.push(order.clone());
    Ok((StatusCode::CREATED, Json(order)))
}

async fn set_status(
    who: Identity,
    State(store): State<Store>,
    Path(id): Path<u32>,
    Json(body): Json<StatusChange>,
) -> Result<Json<Order>, ApiError> {
    who.require(Role::Manager)?;
    let mut orders = store.0.lock().expect("store lock");
    let order = orders.iter_mut().find(|o| o.id == id).ok_or_else(|| ApiError::not_found("Order"))?;
    order.status = body.status;
    Ok(Json(order.clone()))
}

pub fn routes(store: Store) -> Router {
    Router::new()
        .route("/api/orders", get(list).post(create))
        .route("/api/orders/slow", get(slow))
        .route("/api/orders/{id}", get(detail))
        .route("/api/orders/{id}/status", post(set_status))
        .with_state(store)
}

#[tokio::main]
async fn main() {
    svc_kit::init_tracing("orders_svc=info,tower_http=info");
    let port = svc_kit::port_from_env(9101);
    let info = ServiceInfo::from_env("orders-svc", port);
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
        method: &str,
        uri: &str,
        who: Option<(u32, Role)>,
        body: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let app = routes(Store::seeded());
        let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
        if let Some((id, role)) = who {
            for (k, v) in svc_kit::identity_headers(id, role) {
                req = req.header(k, v);
            }
        }
        let res = app.oneshot(req.body(Body::from(body.unwrap_or("").to_string())).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn requests_without_identity_are_rejected() {
        let (status, _) = call("GET", "/api/orders", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn viewer_can_read_but_not_write() {
        let (status, body) = call("GET", "/api/orders?status=pending", Some((3, Role::Viewer)), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 2);
        let new = r#"{"customer":"Fig Co","item":"Chair","amount_cents":5000}"#;
        let (status, _) = call("POST", "/api/orders", Some((3, Role::Viewer)), Some(new)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn manager_creates_and_updates_an_order() {
        let new = r#"{"customer":"Fig Co","item":"Chair","amount_cents":5000}"#;
        let (status, body) = call("POST", "/api/orders", Some((2, Role::Manager)), Some(new)).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["id"], 1006);
        assert_eq!(body["status"], "pending");

        let (status, body) = call(
            "POST",
            "/api/orders/1001/status",
            Some((2, Role::Manager)),
            Some(r#"{"status":"shipped"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "shipped");
    }

    #[tokio::test]
    async fn the_slow_endpoint_sleeps_and_still_needs_an_identity() {
        let started = std::time::Instant::now();
        let (status, body) = call("GET", "/api/orders/slow?ms=30", Some((3, Role::Viewer)), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["slept_ms"], 30);
        assert!(started.elapsed() >= std::time::Duration::from_millis(30));
        let (status, _) = call("GET", "/api/orders/slow", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn validation_and_missing_rows() {
        let bad = r#"{"customer":" ","item":"x","amount_cents":1}"#;
        let (status, _) = call("POST", "/api/orders", Some((2, Role::Manager)), Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call("GET", "/api/orders/9999", Some((3, Role::Viewer)), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
