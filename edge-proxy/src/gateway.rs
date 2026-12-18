//! The request path. Pingora calls these hooks, in this order, for every request:
//!
//! 1. `request_filter`: our front door. Built-in endpoints, rate limit, route lookup,
//!    cookie verification, role check, CSRF. May answer the request itself.
//! 2. `upstream_peer`: pick a healthy backend from the route's pool.
//! 3. `upstream_request_filter`: scrub client-sent identity headers, add the verified ones.
//! 4. `response_filter`: add request id and security headers.
//! 5. `logging`: one access-log line and the metrics. Always runs, even for early answers.
//!
//! Failures go through `fail_to_connect` (retry on another member) and `fail_to_proxy`
//! (turn the error into a clean JSON or HTML answer, 504 for timeouts).

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;
use edge_jwt::Keys;
use edge_types::{
    AuthMode, CSRF_HEADER, CSRF_VALUE, HDR_INTERNAL_TOKEN, HDR_REQUEST_ID, HDR_USER_EMAIL, HDR_USER_ID,
    HDR_USER_ROLE, Lane, Role, SESSION_COOKIE,
};
use pingora::{
    Error, ErrorSource, ErrorType, Result,
    http::{RequestHeader, ResponseHeader},
    lb::Backend,
    prelude::HttpPeer,
    proxy::{FailToProxy, ProxyHttp, Session},
};
use pingora_limits::rate::Rate;

use crate::{
    metrics::Metrics,
    table::{LiveTable, Shared},
};

/// Per-request state shared between the hooks.
pub struct Ctx {
    request_id: String,
    started: Instant,
    wants_html: bool,
    live: Option<Arc<LiveTable>>,
    route: Option<usize>,
    user: Option<Identity>,
    tried: Vec<String>,
    backend: Option<String>,
    counted_in_flight: bool,
    /// The request's `Origin`, if it is on the CORS allowlist.
    cors_origin: Option<String>,
}

#[derive(Clone)]
struct Identity {
    id: u32,
    role: Role,
    email: String,
}

pub struct Gateway {
    pub lane: Lane,
    pub shared: Arc<Shared>,
    pub keys: Keys,
    pub token: String,
    pub limiter: Rate,
    pub rate_max: isize,
    pub rate_window: Duration,
    pub metrics: Arc<Metrics>,
    pub cors_origins: Vec<String>,
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Minimal percent-encoding for the `next` query parameter.
fn encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn header_str<'a>(req: &'a RequestHeader, name: &str) -> Option<&'a str> {
    req.headers.get(name).and_then(|v| v.to_str().ok())
}

fn session_token(req: &RequestHeader) -> Option<String> {
    for value in req.headers.get_all("cookie") {
        let Ok(text) = value.to_str() else { continue };
        for part in text.split(';') {
            if let Some(token) = part.trim().strip_prefix(SESSION_COOKIE).and_then(|r| r.strip_prefix('=')) {
                return Some(token.to_string());
            }
        }
    }
    None
}

fn is_safe_method(req: &RequestHeader) -> bool {
    matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS")
}

/// Adds the CORS answer headers when the request came from an allowed origin.
/// The origin is echoed (never `*`) because the browser is sending cookies.
fn add_cors(header: &mut ResponseHeader, ctx: &Ctx) -> Result<()> {
    if let Some(origin) = &ctx.cors_origin {
        header.insert_header("access-control-allow-origin", origin)?;
        header.insert_header("access-control-allow-credentials", "true")?;
        header.append_header("vary", "origin")?;
    }
    Ok(())
}

fn html_error(status: u16, message: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>{status}</title>\
         <body style=\"font-family:system-ui;padding:3rem;max-width:40rem;margin:auto\">\
         <h1>{status}</h1><p>{message}</p><p><a href=\"/\">Back to the console</a></p></body>"
    )
}

fn json_error(message: &str) -> String {
    serde_json::json!({ "message": message }).to_string()
}

impl Gateway {
    /// Writes a complete response and finishes the request.
    async fn respond(
        &self,
        session: &mut Session,
        ctx: &Ctx,
        status: u16,
        content_type: &str,
        body: String,
        extra: &[(&'static str, String)],
    ) -> Result<()> {
        let mut header = ResponseHeader::build(status, Some(8))?;
        header.insert_header("content-type", content_type)?;
        header.insert_header("content-length", body.len().to_string())?;
        header.insert_header("cache-control", "no-store")?;
        header.insert_header(HDR_REQUEST_ID, &ctx.request_id)?;
        header.insert_header("server", "aarambh-edge")?;
        for (name, value) in extra {
            header.insert_header(*name, value)?;
        }
        add_cors(&mut header, ctx)?;
        let empty = body.is_empty();
        session.write_response_header(Box::new(header), empty).await?;
        if !empty {
            session.write_response_body(Some(Bytes::from(body)), true).await?;
        }
        Ok(())
    }

    /// An error answer: HTML for browsers navigating the frontend lane, JSON for everyone else.
    async fn fail(&self, session: &mut Session, ctx: &Ctx, status: u16, message: &str) -> Result<()> {
        self.fail_with(session, ctx, status, message, &[]).await
    }

    async fn fail_with(
        &self,
        session: &mut Session,
        ctx: &Ctx,
        status: u16,
        message: &str,
        extra: &[(&'static str, String)],
    ) -> Result<()> {
        if ctx.wants_html {
            self.respond(session, ctx, status, "text/html; charset=utf-8", html_error(status, message), extra)
                .await
        } else {
            self.respond(session, ctx, status, "application/json", json_error(message), extra).await
        }
    }

    async fn redirect(&self, session: &mut Session, ctx: &Ctx, location: &str) -> Result<()> {
        self.respond(
            session,
            ctx,
            302,
            "text/plain; charset=utf-8",
            String::new(),
            &[("location", location.to_string())],
        )
        .await
    }

    /// `/healthz`, `/__edge/metrics` and `/__edge/status`. Returns `true` if the path was one of them.
    async fn builtin(&self, session: &mut Session, ctx: &Ctx, path: &str) -> Result<bool> {
        if path == "/healthz" {
            self.respond(session, ctx, 200, "text/plain; charset=utf-8", "ok".into(), &[]).await?;
            return Ok(true);
        }
        let Some(which) = path.strip_prefix("/__edge/") else { return Ok(false) };

        let given = header_str(session.req_header(), HDR_INTERNAL_TOKEN).unwrap_or_default();
        if !constant_time_eq(given, &self.token) {
            self.respond(
                session,
                ctx,
                401,
                "application/json",
                json_error("Missing or wrong internal token"),
                &[],
            )
            .await?;
            return Ok(true);
        }
        let live = self.shared.live.load();
        match which {
            "metrics" => {
                let text = self.metrics.render(self.lane.as_str(), live.table.version, &live.health());
                self.respond(session, ctx, 200, "text/plain; version=0.0.4; charset=utf-8", text, &[])
                    .await?;
            }
            "status" => {
                let backends: Vec<_> = live
                    .health()
                    .into_iter()
                    .map(|(service, addr, healthy)| serde_json::json!({ "service": service, "addr": addr, "healthy": healthy }))
                    .collect();
                let body = serde_json::json!({
                    "lane": self.lane,
                    "table_version": live.table.version,
                    "loaded": self.shared.loaded.load(Ordering::Acquire),
                    "routes": live.table.routes.len(),
                    "backends": backends,
                });
                self.respond(session, ctx, 200, "application/json", body.to_string(), &[]).await?;
            }
            _ => {
                self.respond(session, ctx, 404, "application/json", json_error("Unknown edge endpoint"), &[])
                    .await?
            }
        }
        Ok(true)
    }
}

// ---------------------------------------------------------------------------
// The hooks
// ---------------------------------------------------------------------------

#[async_trait]
impl ProxyHttp for Gateway {
    type CTX = Ctx;

    fn new_ctx(&self) -> Ctx {
        Ctx {
            request_id: uuid::Uuid::new_v4().to_string(),
            started: Instant::now(),
            wants_html: false,
            live: None,
            route: None,
            user: None,
            tried: Vec::new(),
            backend: None,
            counted_in_flight: false,
            cors_origin: None,
        }
    }

    async fn request_filter(&self, session: &mut Session, ctx: &mut Ctx) -> Result<bool> {
        self.metrics.in_flight.fetch_add(1, Ordering::Relaxed);
        ctx.counted_in_flight = true;

        let (path, path_and_query, safe, accepts_html, csrf_ok) = {
            let req = session.req_header();
            let accepts_html = header_str(req, "accept").is_some_and(|v| v.contains("text/html"));
            (
                req.uri.path().to_string(),
                req.uri.path_and_query().map(|pq| pq.as_str().to_string()).unwrap_or_else(|| "/".into()),
                is_safe_method(req),
                accepts_html,
                header_str(req, CSRF_HEADER) == Some(CSRF_VALUE),
            )
        };
        // Only browsers navigating the frontend lane get redirects and HTML error pages.
        ctx.wants_html = self.lane == Lane::Frontend && safe && accepts_html;
        ctx.cors_origin = {
            let req = session.req_header();
            header_str(req, "origin")
                .map(|o| o.trim_end_matches('/'))
                .filter(|o| self.cors_origins.iter().any(|allowed| allowed == o))
                .map(str::to_string)
        };

        // 1. Our own endpoints (not rate limited, so health checks never fail under load).
        if self.builtin(session, ctx, &path).await? {
            return Ok(true);
        }

        // 2. Rate limit per client IP.
        let ip = session
            .client_addr()
            .and_then(|addr| addr.as_inet())
            .map(|inet| inet.ip().to_string())
            .unwrap_or_else(|| "unknown".into());
        if self.limiter.observe(&ip, 1) > self.rate_max {
            self.metrics.rate_limited.fetch_add(1, Ordering::Relaxed);
            let retry_after = self.rate_window.as_secs().max(1).to_string();
            self.fail_with(
                session,
                ctx,
                429,
                "Too many requests, slow down",
                &[("retry-after", retry_after)],
            )
            .await?;
            return Ok(true);
        }

        // 2b. CORS preflight from an allowed origin: answer here, with no auth and no upstream call.
        if ctx.cors_origin.is_some()
            && session.req_header().method.as_str() == "OPTIONS"
            && header_str(session.req_header(), "access-control-request-method").is_some()
        {
            self.respond(
                session,
                ctx,
                204,
                "text/plain; charset=utf-8",
                String::new(),
                &[
                    ("access-control-allow-methods", "GET, POST, PUT, DELETE, OPTIONS".into()),
                    ("access-control-allow-headers", "content-type, x-requested-with".into()),
                    ("access-control-max-age", "600".into()),
                ],
            )
            .await?;
            return Ok(true);
        }

        // 3. Route lookup against one consistent snapshot of the table.
        if !self.shared.loaded.load(Ordering::Acquire) {
            self.fail(session, ctx, 503, "The route table has not loaded yet").await?;
            return Ok(true);
        }
        let live = self.shared.live.load_full();
        let Some(index) = live.table.find(&path) else {
            let message = format!("No route for {path} in the {} lane", self.lane);
            self.fail(session, ctx, 404, &message).await?;
            return Ok(true);
        };
        let route = live.table.routes[index].clone();
        let enabled = live.table.services.get(&route.service).is_some_and(|s| s.enabled);
        ctx.live = Some(live);
        ctx.route = Some(index);
        if !enabled {
            self.fail(session, ctx, 503, "This service is temporarily disabled").await?;
            return Ok(true);
        }

        // 4. Who is calling? The token is verified here, locally. No network call.
        if route.auth != AuthMode::Public {
            ctx.user = session_token(session.req_header())
                .and_then(|token| self.keys.verify(&token))
                .map(|claims| Identity { id: claims.uid, role: claims.role, email: claims.email });
        }

        if route.auth == AuthMode::Required {
            let Some(user) = ctx.user.clone() else {
                if ctx.wants_html {
                    let location = format!("/login?next={}", encode_component(&path_and_query));
                    self.redirect(session, ctx, &location).await?;
                } else {
                    self.fail(session, ctx, 401, "Authentication required").await?;
                }
                return Ok(true);
            };
            // Role enforcement lives here, on the server. A UI check inside an app is only cosmetic.
            if user.role < route.min_role {
                if ctx.wants_html {
                    self.redirect(session, ctx, &format!("/forbidden?app={}", route.name)).await?;
                } else {
                    self.fail(session, ctx, 403, "Your role may not use this").await?;
                }
                return Ok(true);
            }
            // The cookie is sent automatically by browsers, so changes need our custom header.
            if !safe && !csrf_ok {
                self.fail(session, ctx, 403, "Missing CSRF header").await?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn upstream_peer(&self, _session: &mut Session, ctx: &mut Ctx) -> Result<Box<HttpPeer>> {
        let live =
            ctx.live.clone().ok_or_else(|| Error::explain(ErrorType::HTTPStatus(500), "no route table"))?;
        let route = &live.table.routes[ctx.route.unwrap_or_default()];
        let pool = live
            .pools
            .get(&route.service)
            .ok_or_else(|| Error::explain(ErrorType::HTTPStatus(503), "no pool for this service"))?;

        // On a retry, skip the members that already failed this request.
        let tried = &ctx.tried;
        let backend: Backend = pool
            .lb
            .select_with(b"", 256, |backend, healthy| healthy && !tried.contains(&backend.addr.to_string()))
            .ok_or_else(|| Error::explain(ErrorType::HTTPStatus(503), "no healthy backend available"))?;

        let addr = backend.addr.to_string();
        ctx.backend = Some(pool.label_of(&addr));
        ctx.tried.push(addr);

        let mut peer = HttpPeer::new(backend, false, String::new());
        peer.options.connection_timeout = Some(Duration::from_secs(1));
        peer.options.total_connection_timeout = Some(Duration::from_secs(2));
        peer.options.read_timeout = Some(Duration::from_millis(route.timeout_ms));
        peer.options.write_timeout = Some(Duration::from_millis(route.timeout_ms));
        Ok(Box::new(peer))
    }

    async fn upstream_request_filter(
        &self,
        session: &mut Session,
        upstream: &mut RequestHeader,
        ctx: &mut Ctx,
    ) -> Result<()> {
        // Never trust identity headers that came from the outside world.
        for name in [
            HDR_USER_ID,
            HDR_USER_ROLE,
            HDR_USER_EMAIL,
            HDR_INTERNAL_TOKEN,
            HDR_REQUEST_ID,
            "x-forwarded-for",
            "x-forwarded-host",
        ] {
            upstream.remove_header(name);
        }
        if let Some(user) = &ctx.user {
            upstream.insert_header(HDR_USER_ID, user.id.to_string())?;
            upstream.insert_header(HDR_USER_ROLE, user.role.as_str())?;
            upstream.insert_header(HDR_USER_EMAIL, &user.email)?;
        }
        upstream.insert_header(HDR_REQUEST_ID, &ctx.request_id)?;
        if let Some(inet) = session.client_addr().and_then(|a| a.as_inet()) {
            upstream.insert_header("x-forwarded-for", inet.ip().to_string())?;
        }
        if let Some(host) = header_str(session.req_header(), "host") {
            let host = host.to_string();
            upstream.insert_header("x-forwarded-host", host)?;
        }
        Ok(())
    }

    async fn response_filter(
        &self,
        _session: &mut Session,
        response: &mut ResponseHeader,
        ctx: &mut Ctx,
    ) -> Result<()> {
        add_cors(response, ctx)?;
        if ctx.cors_origin.is_some() {
            response.insert_header("access-control-expose-headers", "x-served-by, x-request-id")?;
        }
        response.insert_header(HDR_REQUEST_ID, &ctx.request_id)?;
        response.insert_header("server", "aarambh-edge")?;
        for (name, value) in [
            ("x-content-type-options", "nosniff"),
            ("x-frame-options", "SAMEORIGIN"),
            ("referrer-policy", "same-origin"),
        ] {
            if response.headers.get(name).is_none() {
                response.insert_header(name, value)?;
            }
        }
        Ok(())
    }

    fn fail_to_connect(
        &self,
        session: &mut Session,
        _peer: &HttpPeer,
        ctx: &mut Ctx,
        mut e: Box<Error>,
    ) -> Box<Error> {
        // A failed connection means nothing was sent yet, so trying another member is safe for any method.
        let allowed =
            ctx.live.as_ref().and_then(|live| ctx.route.map(|i| live.table.routes[i].retry)).unwrap_or(0);
        if (ctx.tried.len() as u32) <= allowed {
            self.metrics.retries.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(request_id = %ctx.request_id, path = %session.req_header().uri.path(), error = %e, "connect failed, retrying on another member");
            e.set_retry(true);
        }
        e
    }

    async fn fail_to_proxy(&self, session: &mut Session, e: &Error, ctx: &mut Ctx) -> FailToProxy {
        let code: u16 = match e.etype() {
            ErrorType::HTTPStatus(code) => *code,
            ErrorType::ReadTimedout | ErrorType::WriteTimedout | ErrorType::ConnectTimedout => 504,
            _ => match e.esource() {
                ErrorSource::Upstream => 502,
                ErrorSource::Downstream => match e.etype() {
                    ErrorType::WriteError | ErrorType::ReadError | ErrorType::ConnectionClosed => 0,
                    _ => 400,
                },
                _ => 500,
            },
        };
        if code > 0 {
            let message = match code {
                503 => "No healthy backend is available right now",
                504 => "The backend took too long to answer",
                502 => "The backend did not answer correctly",
                400 => "Bad request",
                _ => "Internal gateway error",
            };
            tracing::warn!(request_id = %ctx.request_id, status = code, error = %e, "request failed");
            if let Err(err) = self.fail(session, ctx, code, message).await {
                tracing::debug!(%err, "could not write the error response");
            }
        }
        FailToProxy { error_code: code, can_reuse_downstream: false }
    }

    async fn logging(&self, session: &mut Session, _e: Option<&Error>, ctx: &mut Ctx) {
        if ctx.counted_in_flight {
            self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
        }
        let status = session.response_written().map(|r| r.status.as_u16()).unwrap_or(0);
        let elapsed = ctx.started.elapsed();
        let route = match (&ctx.live, ctx.route) {
            (Some(live), Some(i)) => live.table.routes[i].name.clone(),
            _ => "none".to_string(),
        };
        // Skip the noise of health checks in the access log, but still count them.
        let path = session.req_header().uri.path();
        if path != "/healthz" {
            tracing::info!(
                target: "access",
                lane = %self.lane,
                id = %ctx.request_id,
                method = %session.req_header().method,
                path = %path,
                status,
                ms = elapsed.as_millis() as u64,
                route = %route,
                backend = ctx.backend.as_deref().unwrap_or("-"),
                user = ctx.user.as_ref().map(|u| u.email.as_str()).unwrap_or("-"),
            );
        }
        self.metrics.observe(&route, status, elapsed.as_secs_f64());
    }
}
