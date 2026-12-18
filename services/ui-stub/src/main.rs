//! ui-stub: stands in for the shell or one micro-frontend.
//!
//! It answers exactly like the real thing at the edge's boundary:
//!
//! * `shell`: a login form on `/login` and an app launcher everywhere else (like a SPA with a history fallback).
//! * `app <name>`: serves `/apps/<name>/manifest.json` plus an HTML page under `/apps/<name>/`.
//!
//! Each page prints the identity headers it received, which is a quick way to
//! *see* that the edge verified the cookie and forwarded who you are.
//! To run the real Leptos apps instead, point the registry at their dev servers or images.

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri, header},
    response::{Html, IntoResponse},
    routing::get,
};
use clap::{Parser, Subcommand};
use edge_types::{AppManifest, HDR_USER_EMAIL, HDR_USER_ID, HDR_USER_ROLE, Role};
use svc_kit::ServiceInfo;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Port to listen on.
    #[arg(long, env = "PORT", global = true)]
    port: Option<u16>,
    /// Port of the API lane. The app pages call it from the browser to show backend data.
    #[arg(long, env = "API_PORT", default_value_t = 8090, global = true)]
    api_port: u16,
}

#[derive(Subcommand)]
enum Cmd {
    /// Pretend to be the shell (login page and launcher).
    Shell,
    /// Pretend to be one micro-frontend served under /apps/<name>/.
    App {
        name: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, default_value = "*")]
        icon: String,
        #[arg(long, default_value = "A stand-in micro-frontend")]
        description: String,
        /// Viewer, Manager or Admin.
        #[arg(long, default_value = "Viewer", value_parser = parse_role)]
        min_role: Role,
        #[arg(long, default_value_t = 1)]
        order: u32,
        #[arg(long, default_value = "1.0.0")]
        version: String,
    },
}

fn parse_role(value: &str) -> Result<Role, String> {
    Role::parse(value).ok_or_else(|| format!("`{value}` is not Viewer, Manager or Admin"))
}

#[derive(Clone)]
struct Page {
    /// The app page with everything except the per-request identity filled in.
    template: String,
    manifest: Option<AppManifest>,
}

fn escape(input: &str) -> String {
    input.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("(none)")
}

fn app_template(name: &str, label: &str, icon: &str, served_by: &str, api_port: u16) -> String {
    include_str!("app.html")
        .replace("__LABEL__", &escape(label))
        .replace("__ICON__", &escape(icon))
        .replace("__NAME__", &escape(name))
        .replace("__SERVED_BY__", &escape(served_by))
        .replace("__API_PORT__", &api_port.to_string())
}

/// Every path under `/apps/<name>/` gets the same page (a SPA history fallback), plus the identity
/// the edge forwarded, so you can see the trust boundary working.
async fn page(State(page): State<Page>, headers: HeaderMap) -> impl IntoResponse {
    let identity = format!(
        "<p class=\"meta\">Identity the edge forwarded: {id_h} <b>{id}</b>, {role_h} <b>{role}</b>, \
         {email_h} <b>{email}</b>. (<code>(none)</code> means no valid session cookie reached the service.)</p>",
        id_h = HDR_USER_ID,
        role_h = HDR_USER_ROLE,
        email_h = HDR_USER_EMAIL,
        id = escape(header_value(&headers, HDR_USER_ID)),
        role = escape(header_value(&headers, HDR_USER_ROLE)),
        email = escape(header_value(&headers, HDR_USER_EMAIL)),
    );
    let body = page.template.replace("<div id=\"out\">", &format!("{identity}<div id=\"out\">"));
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], Html(body))
}

async fn manifest(State(page): State<Page>) -> Json<serde_json::Value> {
    Json(
        serde_json::to_value(page.manifest.expect("app pages have a manifest")).expect("manifest serializes"),
    )
}

const LOGIN_HTML: &str = include_str!("login.html");
const LAUNCHER_HTML: &str = include_str!("launcher.html");

/// The shell stand-in: a real login form on `/login`, an app launcher everywhere else.
async fn shell_page(uri: Uri) -> impl IntoResponse {
    let body = if uri.path() == "/login" { LOGIN_HTML } else { LAUNCHER_HTML };
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], Html(body))
}

fn build(cmd: &Cmd, port: u16, api_port: u16) -> Router {
    match cmd {
        Cmd::Shell => {
            let info = ServiceInfo::from_env("ui-shell", port);
            let routes = Router::new().fallback(get(shell_page));
            svc_kit::app(info, routes)
        }
        Cmd::App { name, label, icon, description, min_role, order, version } => {
            let info = ServiceInfo::from_env(&format!("ui-{name}"), port);
            let base = format!("/apps/{name}");
            let manifest_value = AppManifest {
                name: name.clone(),
                label: label.clone().unwrap_or_else(|| name.clone()),
                icon: icon.clone(),
                description: description.clone(),
                base_path: format!("{base}/"),
                version: version.clone(),
                min_role: *min_role,
                order: *order,
                available: true,
            };
            let state = Page {
                template: app_template(
                    name,
                    &manifest_value.label,
                    &manifest_value.icon,
                    &info.served_by(),
                    api_port,
                ),
                manifest: Some(manifest_value),
            };
            let routes = Router::new()
                .route(&format!("{base}/manifest.json"), get(manifest))
                .route(&base, get(page))
                .route(&format!("{base}/"), get(page))
                .route(&format!("{base}/{{*rest}}"), get(page))
                .with_state(state);
            svc_kit::app(info, routes)
        }
    }
}

#[tokio::main]
async fn main() {
    svc_kit::init_tracing("ui_stub=info,tower_http=info");
    let cli = Cli::parse();
    let default_port = match &cli.cmd {
        Cmd::Shell => 4100,
        Cmd::App { .. } => 4101,
    };
    let port = cli.port.unwrap_or(default_port);
    svc_kit::serve(build(&cli.cmd, port, cli.api_port), port).await;
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    fn orders() -> Cmd {
        Cmd::App {
            name: "orders".into(),
            label: Some("Orders".into()),
            icon: "O".into(),
            description: "d".into(),
            min_role: Role::Viewer,
            order: 1,
            version: "1.0.0".into(),
        }
    }

    async fn get_text(app: Router, uri: &str, extra: Option<(&str, &str)>) -> (u16, String) {
        let mut req = Request::builder().uri(uri);
        if let Some((k, v)) = extra {
            req = req.header(k, v);
        }
        let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = res.status().as_u16();
        (status, String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
    }

    #[tokio::test]
    async fn app_serves_manifest_and_spa_fallback() {
        let app = build(&orders(), 4101, 8090);
        let (status, body) = get_text(app.clone(), "/apps/orders/manifest.json", None).await;
        assert_eq!(status, 200);
        assert!(body.contains("\"base_path\":\"/apps/orders/\""), "{body}");
        let (status, body) =
            get_text(app, "/apps/orders/orders/1002", Some((HDR_USER_ROLE, "Manager"))).await;
        assert_eq!(status, 200);
        assert!(body.contains("<b>Manager</b>"));
        assert!(
            body.contains("http://\" + location.hostname") || body.contains(":8090"),
            "api port is injected"
        );
    }

    #[tokio::test]
    async fn shell_serves_a_login_form_and_a_launcher() {
        let app = build(&Cmd::Shell, 4100, 8090);
        let (status, body) = get_text(app.clone(), "/login", None).await;
        assert_eq!(status, 200);
        assert!(body.contains("/api/login") && body.contains("type=\"password\""));
        let (status, body) = get_text(app, "/anything/deep", None).await;
        assert_eq!(status, 200);
        assert!(body.contains("/api/apps"));
    }

    #[tokio::test]
    async fn app_pages_escape_forwarded_headers() {
        let app = build(&orders(), 4101, 8090);
        let (status, body) = get_text(app, "/apps/orders", Some((HDR_USER_EMAIL, "<img src=x>"))).await;
        assert_eq!(status, 200);
        assert!(body.contains("&lt;img src=x&gt;") && !body.contains("<img src=x>"));
    }
}
