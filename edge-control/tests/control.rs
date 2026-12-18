//! Integration tests for the control plane: real router, real JWTs, no network.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use edge_control::{AppState, build_app, config::Config, store::Store};
use edge_types::{AppManifest, BackendHealth, HealthReport, Lane, Role, RouteTable, User};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "internal-token-1234";

fn config() -> Config {
    Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        jwt_secret: "0123456789abcdef0123456789abcdef".into(),
        cookie_secure: false,
        token_ttl: std::time::Duration::from_secs(60),
        demo_password: "demo-pass".into(),
        internal_token: TOKEN.into(),
        registry_seed: "unused".into(),
        registry_file: None,
        control_addr: "127.0.0.1:9000".into(),
        manifest_interval: std::time::Duration::from_secs(10),
    }
}

fn store() -> Arc<Store> {
    let registry = serde_json::from_str(include_str!("../../config/registry.json")).unwrap();
    Arc::new(Store::from_registry(registry, None, "127.0.0.1:9000".into()).unwrap())
}

fn app_with(store: Arc<Store>) -> Router {
    build_app(AppState::new(config(), store).unwrap())
}

fn app() -> Router {
    app_with(store())
}

struct Res {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

async fn send(app: &Router, mut req: Request<Body>) -> Res {
    req.headers_mut().entry("x-requested-with").or_insert("aarambh-console".parse().unwrap());
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Res { status, headers, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null) }
}

async fn login(app: &Router, email: &str, password: &str) -> Res {
    let req = Request::post("/api/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "email": email, "password": password }).to_string()))
        .unwrap();
    send(app, req).await
}

/// Logs in and returns the `Cookie` header value for later requests.
async fn cookie_for(app: &Router, email: &str) -> String {
    let res = login(app, email, "demo-pass").await;
    assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
    let set = res.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
    set.split(';').next().unwrap().to_string()
}

fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut req = Request::get(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    req.body(Body::empty()).unwrap()
}

fn post_json(uri: &str, cookie: &str, body: Value) -> Request<Body> {
    Request::post(uri)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

// ----- login -----

#[tokio::test]
async fn login_sets_a_secure_cookie_and_me_returns_the_user() {
    let app = app();
    let res = login(&app, "Manager@Aarambh.dev ", "demo-pass").await;
    assert_eq!(res.status, StatusCode::OK);
    let set_cookie = res.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(set_cookie.starts_with("console_session="), "{set_cookie}");
    assert!(
        set_cookie.contains("HttpOnly")
            && set_cookie.contains("SameSite=Lax")
            && set_cookie.contains("Path=/")
    );

    let cookie = set_cookie.split(';').next().unwrap();
    let me = send(&app, get("/api/me", Some(cookie))).await;
    let user: User = serde_json::from_value(me.body).unwrap();
    assert_eq!((user.email.as_str(), user.role), ("manager@aarambh.dev", Role::Manager));
}

#[tokio::test]
async fn bad_credentials_and_missing_cookie_are_401() {
    let app = app();
    assert_eq!(login(&app, "manager@aarambh.dev", "wrong").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(login(&app, "nobody@aarambh.dev", "demo-pass").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, get("/api/me", None)).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        send(&app, get("/api/me", Some("console_session=garbage"))).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn state_changing_calls_need_the_csrf_header() {
    let app = app();
    let req = Request::post("/api/login")
        .header("x-requested-with", "nope")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"email":"a","password":"b"}"#))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn logout_expires_the_cookie() {
    let app = app();
    let cookie = cookie_for(&app, "viewer@aarambh.dev").await;
    let req = Request::post("/api/logout").header(header::COOKIE, cookie).body(Body::empty()).unwrap();
    let res = send(&app, req).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert!(res.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap().contains("Max-Age=0"));
}

#[tokio::test]
async fn unknown_api_paths_get_a_json_404() {
    let app = app();
    let res = send(&app, get("/api/nope", None)).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(res.body["message"], "Unknown API route");
}

// ----- internal endpoints -----

fn internal_get(uri: &str, token: Option<&str>, etag: Option<&str>) -> Request<Body> {
    let mut req = Request::get(uri);
    if let Some(t) = token {
        req = req.header("x-internal-token", t);
    }
    if let Some(e) = etag {
        req = req.header(header::IF_NONE_MATCH, e);
    }
    req.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn route_tables_need_the_token_and_support_etags() {
    let app = app();
    assert_eq!(
        send(&app, internal_get("/internal/routes?lane=api", None, None)).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, internal_get("/internal/routes?lane=api", Some("wrong-wrong-wrong"), None)).await.status,
        StatusCode::UNAUTHORIZED
    );

    let res = send(&app, internal_get("/internal/routes?lane=api", Some(TOKEN), None)).await;
    assert_eq!(res.status, StatusCode::OK);
    let etag = res.headers.get(header::ETAG).unwrap().to_str().unwrap().to_string();
    let table: RouteTable = serde_json::from_value(res.body).unwrap();
    assert_eq!(table.lane, Lane::Api);
    assert!(table.routes.iter().any(|r| r.name == "orders-svc"));

    let again = send(&app, internal_get("/internal/routes?lane=api", Some(TOKEN), Some(&etag))).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    // The other lane has its own ETag, so the same value does not match.
    let other = send(&app, internal_get("/internal/routes?lane=frontend", Some(TOKEN), Some(&etag))).await;
    assert_eq!(other.status, StatusCode::OK);
}

// ----- admin -----

#[tokio::test]
async fn admin_endpoints_are_for_admins_only() {
    let app = app();
    assert_eq!(send(&app, get("/admin/api/services", None)).await.status, StatusCode::UNAUTHORIZED);
    let manager = cookie_for(&app, "manager@aarambh.dev").await;
    assert_eq!(send(&app, get("/admin/api/services", Some(&manager))).await.status, StatusCode::FORBIDDEN);
    let admin = cookie_for(&app, "admin@aarambh.dev").await;
    let res = send(&app, get("/admin/api/services", Some(&admin))).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["services"].as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn switching_a_slot_updates_the_route_table_and_the_etag() {
    let app = app();
    let admin = cookie_for(&app, "admin@aarambh.dev").await;

    let before = send(&app, internal_get("/internal/routes?lane=api", Some(TOKEN), None)).await;
    let etag = before.headers.get(header::ETAG).unwrap().to_str().unwrap().to_string();

    let res =
        send(&app, post_json("/admin/api/services/orders-svc/slot", &admin, json!({ "slot": "green" })))
            .await;
    assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
    assert_eq!(res.body["active"], "green");

    let after = send(&app, internal_get("/internal/routes?lane=api", Some(TOKEN), Some(&etag))).await;
    assert_eq!(after.status, StatusCode::OK, "the old ETag must no longer match");
    let table: RouteTable = serde_json::from_value(after.body).unwrap();
    assert_eq!(table.services["orders-svc"].members, vec!["127.0.0.1:9201"]);

    // The registry version is global, so the frontend lane's proxies also see a new ETag and re-fetch;
    // they get an identical table and keep their pools (the proxy reuses pools whose members did not change).
}

#[tokio::test]
async fn bad_admin_input_is_a_400_or_404() {
    let app = app();
    let admin = cookie_for(&app, "admin@aarambh.dev").await;
    let res =
        send(&app, post_json("/admin/api/services/nope/enabled", &admin, json!({ "enabled": false }))).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    let res = send(
        &app,
        Request::put("/admin/api/services/orders-svc/pool/green")
            .header(header::COOKIE, &admin)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "members": ["http://bad"] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    let res = send(&app, get("/admin/api/table/sideways", Some(&admin))).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn disabling_a_service_is_visible_to_the_proxy() {
    let app = app();
    let admin = cookie_for(&app, "admin@aarambh.dev").await;
    let res =
        send(&app, post_json("/admin/api/services/users-svc/enabled", &admin, json!({ "enabled": false })))
            .await;
    assert_eq!(res.status, StatusCode::OK);
    let table: RouteTable = serde_json::from_value(
        send(&app, internal_get("/internal/routes?lane=api", Some(TOKEN), None)).await.body,
    )
    .unwrap();
    assert!(!table.services["users-svc"].enabled);
}

#[tokio::test]
async fn proxy_health_reports_show_up_in_the_overview() {
    let app = app();
    let report = HealthReport {
        lane: Lane::Api,
        instance: "test-proxy".into(),
        table_version: 1,
        backends: vec![
            BackendHealth { service: "orders-svc".into(), addr: "127.0.0.1:9101".into(), healthy: true },
            BackendHealth { service: "users-svc".into(), addr: "127.0.0.1:9103".into(), healthy: false },
        ],
    };
    let req = Request::post("/internal/health")
        .header("x-internal-token", TOKEN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_string(&report).unwrap()))
        .unwrap();
    assert_eq!(send(&app, req).await.status, StatusCode::NO_CONTENT);

    // Without the token the report is refused.
    let req = Request::post("/internal/health")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_string(&report).unwrap()))
        .unwrap();
    assert_eq!(send(&app, req).await.status, StatusCode::UNAUTHORIZED);

    let admin = cookie_for(&app, "admin@aarambh.dev").await;
    let overview = send(&app, get("/admin/api/services", Some(&admin))).await.body;
    let orders = overview["services"].as_array().unwrap().iter().find(|s| s["name"] == "orders-svc").unwrap();
    assert_eq!(orders["health"]["127.0.0.1:9101"], true);
    let users = overview["services"].as_array().unwrap().iter().find(|s| s["name"] == "users-svc").unwrap();
    assert_eq!(users["health"]["127.0.0.1:9103"], false);
    assert_eq!(overview["proxies"][0]["instance"], "test-proxy");
}

#[tokio::test]
async fn the_dashboard_page_is_served() {
    let app = app();
    let res = app.clone().oneshot(get("/admin", None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let html = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(html.contains("Aarambh") && html.contains("/admin/api/services"));
}

// ----- manifests, against a real stub server -----

async fn stub_app_server(role: &str) -> std::net::SocketAddr {
    let manifest = AppManifest {
        name: "ignored".into(),
        label: "Orders".into(),
        icon: "o".into(),
        description: "d".into(),
        base_path: "/ignored/".into(),
        version: "9.9.9".into(),
        min_role: Role::parse(role).unwrap(),
        order: 2,
        available: true,
    };
    let router = Router::new().route(
        "/apps/orders/manifest.json",
        axum::routing::get(move || {
            let manifest = manifest.clone();
            async move { axum::Json(manifest) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

#[tokio::test]
async fn manifests_are_aggregated_filtered_by_role_and_drive_min_role() {
    let addr = stub_app_server("Manager").await;
    let mut registry: edge_types::Registry =
        serde_json::from_str(include_str!("../../config/registry.json")).unwrap();
    for svc in &mut registry.services {
        if svc.name == "orders" {
            svc.blue = vec![addr.to_string()];
        }
    }
    let store = Arc::new(Store::from_registry(registry, None, "127.0.0.1:9000".into()).unwrap());
    let v = store.version();
    store.refresh_manifests().await;
    assert_eq!(store.version(), v + 1, "a changed min_role bumps the version");

    let app = app_with(store.clone());
    let viewer = cookie_for(&app, "viewer@aarambh.dev").await;
    let manager = cookie_for(&app, "manager@aarambh.dev").await;

    assert_eq!(
        send(&app, get("/api/apps", Some(&viewer))).await.body,
        json!([]),
        "the viewer may not open Orders now"
    );
    let apps = send(&app, get("/api/apps", Some(&manager))).await.body;
    assert_eq!(apps.as_array().unwrap().len(), 1);
    assert_eq!(apps[0]["name"], "orders", "the registry decides the name");
    assert_eq!(apps[0]["base_path"], "/apps/orders/", "and the base path");
    assert_eq!(apps[0]["available"], true);

    // The proxies enforce the manifest's role.
    let table = store.table(Lane::Frontend);
    assert_eq!(table.routes.iter().find(|r| r.name == "orders").unwrap().min_role, Role::Manager);

    // A second refresh with nothing changed does not bump the version.
    let v = store.version();
    store.refresh_manifests().await;
    assert_eq!(store.version(), v);
}

#[tokio::test]
async fn an_app_that_goes_down_is_marked_unavailable_but_stays_listed() {
    let addr = stub_app_server("Viewer").await;
    let mut registry: edge_types::Registry =
        serde_json::from_str(include_str!("../../config/registry.json")).unwrap();
    registry.services.iter_mut().find(|s| s.name == "orders").unwrap().blue = vec![addr.to_string()];
    let store = Arc::new(Store::from_registry(registry, None, "127.0.0.1:9000".into()).unwrap());
    store.refresh_manifests().await;
    assert!(store.apps_for(Role::Viewer)[0].available);

    // Point the app at a dead port and refresh again.
    store.set_members("orders", edge_types::Slot::Blue, vec!["127.0.0.1:1".into()]).unwrap();
    store.refresh_manifests().await;
    let apps = store.apps_for(Role::Viewer);
    assert_eq!(apps.len(), 1, "the stale manifest is kept");
    assert!(!apps[0].available);
}
