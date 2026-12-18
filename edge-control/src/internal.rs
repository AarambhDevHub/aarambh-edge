//! Endpoints for the proxies only. Protected by the shared internal token.
//!
//! * `GET  /internal/routes?lane=api|frontend`  the route table, with an `ETag`
//! * `POST /internal/health`                     a proxy's backend health report

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use edge_types::{HDR_INTERNAL_TOKEN, HealthReport, Lane};
use serde::Deserialize;

use crate::{AppState, error::ApiError};

/// Compares in constant time so the token cannot be guessed byte by byte.
fn token_matches(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn require_token(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let given = headers.get(HDR_INTERNAL_TOKEN).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if token_matches(given, &state.config.internal_token) {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::UNAUTHORIZED, "Missing or wrong internal token"))
    }
}

#[derive(Debug, Deserialize)]
pub struct LaneQuery {
    pub lane: Lane,
}

pub async fn routes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<LaneQuery>,
) -> Result<Response, ApiError> {
    require_token(&state, &headers)?;
    let table = state.store.table(query.lane);
    let etag = format!("\"{}-{}\"", query.lane, table.version);

    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        let mut res = StatusCode::NOT_MODIFIED.into_response();
        res.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).expect("etag is ascii"));
        return Ok(res);
    }
    let mut res = Json(table).into_response();
    res.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).expect("etag is ascii"));
    Ok(res)
}

pub async fn health(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(report): Json<HealthReport>,
) -> Result<StatusCode, ApiError> {
    require_token(&state, &headers)?;
    state.store.record_health(report);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_comparison() {
        assert!(token_matches("abcdef0123456789", "abcdef0123456789"));
        assert!(!token_matches("abcdef0123456788", "abcdef0123456789"));
        assert!(!token_matches("short", "abcdef0123456789"));
        assert!(!token_matches("", "abcdef0123456789"));
    }
}
