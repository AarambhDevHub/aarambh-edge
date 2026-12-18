//! analytics-svc: deterministic fake numbers, so screenshots and tests are stable.
//!
//! * `GET /api/analytics/summary`        Manager and above
//! * `GET /api/analytics/daily?days=14`  Manager and above

use axum::{Json, Router, extract::Query, routing::get};
use edge_types::Role;
use serde::{Deserialize, Serialize};
use svc_kit::{ApiError, Identity, ServiceInfo};

#[derive(Debug, Serialize)]
pub struct Summary {
    pub total_orders: u32,
    pub revenue_cents: u64,
    pub average_order_cents: u64,
    pub active_users: u32,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct DayPoint {
    /// Days ago: `0` is today.
    pub day_offset: u32,
    pub orders: u32,
    pub revenue_cents: u64,
}

#[derive(Debug, Deserialize)]
pub struct DailyQuery {
    pub days: Option<u32>,
}

/// A tiny linear congruential generator, so the series is the same on every run.
fn lcg(seed: u64) -> u64 {
    seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)
}

pub fn series(days: u32) -> Vec<DayPoint> {
    let mut state = 42u64;
    (0..days)
        .rev()
        .map(|offset| {
            state = lcg(state);
            let orders = 20 + ((state >> 33) % 40) as u32;
            state = lcg(state);
            let average = 2_500 + (state >> 33) % 6_000;
            DayPoint { day_offset: offset, orders, revenue_cents: orders as u64 * average }
        })
        .collect()
}

async fn summary(who: Identity) -> Result<Json<Summary>, ApiError> {
    who.require(Role::Manager)?;
    let points = series(30);
    let total_orders: u32 = points.iter().map(|p| p.orders).sum();
    let revenue_cents: u64 = points.iter().map(|p| p.revenue_cents).sum();
    Ok(Json(Summary {
        total_orders,
        revenue_cents,
        average_order_cents: revenue_cents / total_orders.max(1) as u64,
        active_users: 128,
    }))
}

async fn daily(who: Identity, Query(query): Query<DailyQuery>) -> Result<Json<Vec<DayPoint>>, ApiError> {
    who.require(Role::Manager)?;
    Ok(Json(series(query.days.unwrap_or(14).clamp(1, 90))))
}

pub fn routes() -> Router {
    Router::new().route("/api/analytics/summary", get(summary)).route("/api/analytics/daily", get(daily))
}

#[tokio::main]
async fn main() {
    svc_kit::init_tracing("analytics_svc=info,tower_http=info");
    let port = svc_kit::port_from_env(9102);
    let info = ServiceInfo::from_env("analytics-svc", port);
    tracing::info!(served_by = %info.served_by(), "starting");
    svc_kit::serve(svc_kit::app(info, routes()), port).await;
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn the_series_is_deterministic_and_ordered() {
        let a = series(14);
        assert_eq!(a, series(14));
        assert_eq!(a.len(), 14);
        assert_eq!(a.first().unwrap().day_offset, 13);
        assert_eq!(a.last().unwrap().day_offset, 0);
    }

    async fn get_as(role: Role, uri: &str) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder().uri(uri);
        for (k, v) in svc_kit::identity_headers(5, role) {
            req = req.header(k, v);
        }
        let res = routes().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn managers_see_numbers_viewers_do_not() {
        let (status, body) = get_as(Role::Manager, "/api/analytics/daily?days=7").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 7);
        let (status, _) = get_as(Role::Viewer, "/api/analytics/summary").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn days_are_clamped() {
        let (_, body) = get_as(Role::Admin, "/api/analytics/daily?days=5000").await;
        assert_eq!(body.as_array().unwrap().len(), 90);
    }
}
