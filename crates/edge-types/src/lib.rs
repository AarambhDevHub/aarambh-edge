//! Types shared by every Aarambh Edge component.
//!
//! The control plane (Axum) produces a [`RouteTable`], the data plane (Pingora)
//! consumes it, and the backend services read the identity headers defined here.
//! Keeping these in one small crate means the binaries cannot disagree about
//! the wire format.

use std::{collections::BTreeMap, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Wire constants
// ---------------------------------------------------------------------------

/// Name of the HTTP-only cookie that carries the session JWT. Same name as the
/// Aarambh Console project, so its Leptos apps work unchanged behind this gateway.
pub const SESSION_COOKIE: &str = "console_session";

/// Header every state-changing authenticated call must send (a simple CSRF defence
/// on top of `SameSite=Lax`).
pub const CSRF_HEADER: &str = "x-requested-with";
pub const CSRF_VALUE: &str = "aarambh-console";

/// Identity headers. Only the edge may set them: it strips any client copy first.
pub const HDR_USER_ID: &str = "x-user-id";
pub const HDR_USER_ROLE: &str = "x-user-role";
pub const HDR_USER_EMAIL: &str = "x-user-email";
pub const HDR_REQUEST_ID: &str = "x-request-id";
/// Shared secret between the proxy and the control plane (and for the proxy's own status endpoints).
pub const HDR_INTERNAL_TOKEN: &str = "x-internal-token";

// ---------------------------------------------------------------------------
// Users and roles
// ---------------------------------------------------------------------------

/// Roles are ordered: `Viewer < Manager < Admin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Role {
    Viewer,
    Manager,
    Admin,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Viewer, Role::Manager, Role::Admin];

    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Viewer => "Viewer",
            Role::Manager => "Manager",
            Role::Admin => "Admin",
        }
    }

    pub fn parse(value: &str) -> Option<Role> {
        match value {
            "Viewer" => Some(Role::Viewer),
            "Manager" => Some(Role::Manager),
            "Admin" => Some(Role::Admin),
            _ => None,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The signed-in user, as returned by `GET /api/me`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: u32,
    pub name: String,
    pub email: String,
    pub role: Role,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

/// JSON error body used by every endpoint in the system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiMessage {
    pub message: String,
}

fn default_true() -> bool {
    true
}

/// Each micro-frontend ships a `manifest.json` that looks like this. The control
/// plane aggregates them at `GET /api/apps` so the shell builds its navigation
/// without being redeployed. Identical to the Aarambh Console format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppManifest {
    pub name: String,
    pub label: String,
    pub icon: String,
    pub description: String,
    pub base_path: String,
    pub version: String,
    pub min_role: Role,
    pub order: u32,
    #[serde(default = "default_true")]
    pub available: bool,
}

// ---------------------------------------------------------------------------
// Lanes, slots and routes
// ---------------------------------------------------------------------------

/// Each proxy instance serves exactly one lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lane {
    Frontend,
    Api,
}

impl Lane {
    pub fn as_str(&self) -> &'static str {
        match self {
            Lane::Frontend => "frontend",
            Lane::Api => "api",
        }
    }
}

impl fmt::Display for Lane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Lane {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "frontend" => Ok(Lane::Frontend),
            "api" => Ok(Lane::Api),
            other => Err(format!("unknown lane `{other}` (expected `frontend` or `api`)")),
        }
    }
}

/// Blue/green: a service has two member lists and exactly one is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    #[default]
    Blue,
    Green,
}

impl Slot {
    pub fn as_str(&self) -> &'static str {
        match self {
            Slot::Blue => "blue",
            Slot::Green => "green",
        }
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Slot {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "blue" => Ok(Slot::Blue),
            "green" => Ok(Slot::Green),
            other => Err(format!("unknown slot `{other}` (expected `blue` or `green`)")),
        }
    }
}

/// How a route treats the session cookie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// No check. Identity headers are still stripped.
    Public,
    /// Verify the cookie if there is one and forward the identity, but allow anonymous callers.
    Optional,
    /// A valid cookie and `min_role` are required.
    #[default]
    Required,
}

/// What kind of thing sits behind a registry entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The shell: login page and launcher. Catch-all route.
    Shell,
    /// A micro-frontend served under `/apps/<name>/` with a `manifest.json`.
    App,
    /// A backend microservice served under `/api/<name>`.
    #[default]
    Service,
}

fn default_timeout_ms() -> u64 {
    5_000
}

fn default_health_path() -> String {
    "/health".to_string()
}

/// One entry of the service registry (the thing an operator edits).
///
/// Unknown fields are rejected: a typo such as `"retries"` instead of `"retry"` would otherwise be
/// ignored silently and the default would apply, which is the worst kind of configuration bug.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceDef {
    pub name: String,
    pub lane: Lane,
    #[serde(default)]
    pub kind: Kind,
    /// Path prefix, for example `/api/orders` or `/apps/orders`.
    pub prefix: String,
    #[serde(default)]
    pub auth: AuthMode,
    #[serde(default = "default_min_role")]
    pub min_role: Role,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// How many times a failed connection is retried on another member (idempotent requests only).
    #[serde(default)]
    pub retry: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub active: Slot,
    #[serde(default)]
    pub blue: Vec<String>,
    #[serde(default)]
    pub green: Vec<String>,
    #[serde(default = "default_health_path")]
    pub health_path: String,
}

fn default_min_role() -> Role {
    Role::Viewer
}

impl ServiceDef {
    pub fn members(&self, slot: Slot) -> &[String] {
        match slot {
            Slot::Blue => &self.blue,
            Slot::Green => &self.green,
        }
    }

    pub fn members_mut(&mut self, slot: Slot) -> &mut Vec<String> {
        match slot {
            Slot::Blue => &mut self.blue,
            Slot::Green => &mut self.green,
        }
    }

    pub fn active_members(&self) -> &[String] {
        self.members(self.active)
    }
}

/// The editable registry file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    pub services: Vec<ServiceDef>,
}

/// One routing rule in a [`RouteTable`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    /// Human name, also used in logs, metrics and the `/forbidden?app=` redirect.
    pub name: String,
    pub prefix: String,
    pub service: String,
    pub auth: AuthMode,
    pub min_role: Role,
    pub timeout_ms: u64,
    pub retry: u32,
}

/// The pool behind a service, as the data plane needs to see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceSpec {
    pub enabled: bool,
    pub active: Slot,
    /// Members of the **active** slot only. The idle slot is not the proxy's business.
    pub members: Vec<String>,
    pub health_path: String,
}

/// Everything one proxy instance needs to route traffic for its lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteTable {
    pub version: u64,
    pub lane: Lane,
    /// Sorted by prefix length, longest first.
    pub routes: Vec<Route>,
    pub services: BTreeMap<String, ServiceSpec>,
}

impl RouteTable {
    pub fn empty(lane: Lane) -> Self {
        Self { version: 0, lane, routes: Vec::new(), services: BTreeMap::new() }
    }

    /// Longest-prefix match on segment boundaries.
    pub fn find(&self, path: &str) -> Option<usize> {
        self.routes.iter().position(|route| prefix_matches(&route.prefix, path))
    }

    /// Sorts routes so that [`RouteTable::find`] can return the first hit.
    pub fn sort(&mut self) {
        self.routes.sort_by(|a, b| b.prefix.len().cmp(&a.prefix.len()).then_with(|| a.prefix.cmp(&b.prefix)));
    }
}

/// `/api/orders` matches `/api/orders` and `/api/orders/7`, but not `/api/orders2`.
/// `/` matches everything.
pub fn prefix_matches(prefix: &str, path: &str) -> bool {
    if prefix == "/" {
        return path.starts_with('/');
    }
    let prefix = prefix.trim_end_matches('/');
    match path.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => rest.starts_with('/'),
        None => false,
    }
}

/// What a proxy reports back to the control plane for the dashboard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthReport {
    pub lane: Lane,
    pub instance: String,
    pub table_version: u64,
    pub backends: Vec<BackendHealth>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendHealth {
    pub service: String,
    pub addr: String,
    pub healthy: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_matching_respects_segments() {
        assert!(prefix_matches("/api/orders", "/api/orders"));
        assert!(prefix_matches("/api/orders", "/api/orders/7"));
        assert!(prefix_matches("/api/orders", "/api/orders/"));
        assert!(!prefix_matches("/api/orders", "/api/orders2"));
        assert!(!prefix_matches("/api/orders", "/api"));
        assert!(prefix_matches("/", "/anything/at/all"));
        assert!(prefix_matches("/apps/orders/", "/apps/orders/x.wasm"));
    }

    fn route(prefix: &str) -> Route {
        Route {
            name: prefix.into(),
            prefix: prefix.into(),
            service: "s".into(),
            auth: AuthMode::Public,
            min_role: Role::Viewer,
            timeout_ms: 1000,
            retry: 0,
        }
    }

    #[test]
    fn longest_prefix_wins() {
        let mut table = RouteTable::empty(Lane::Frontend);
        table.routes = vec![route("/"), route("/api"), route("/api/orders")];
        table.sort();
        let hit = |p: &str| table.routes[table.find(p).unwrap()].prefix.clone();
        assert_eq!(hit("/api/orders/9"), "/api/orders");
        assert_eq!(hit("/api/other"), "/api");
        assert_eq!(hit("/login"), "/");
    }

    #[test]
    fn roles_are_ordered_and_round_trip() {
        assert!(Role::Viewer < Role::Manager && Role::Manager < Role::Admin);
        for role in Role::ALL {
            assert_eq!(Role::parse(role.as_str()), Some(role));
        }
        assert_eq!(Role::parse("viewer"), None);
    }

    #[test]
    fn registry_defaults_are_filled_in() {
        let json = r#"{"services":[{"name":"orders-svc","lane":"api","prefix":"/api/orders","blue":["127.0.0.1:9101"]}]}"#;
        let registry: Registry = serde_json::from_str(json).unwrap();
        let svc = &registry.services[0];
        assert_eq!(svc.kind, Kind::Service);
        assert_eq!(svc.auth, AuthMode::Required);
        assert_eq!(svc.min_role, Role::Viewer);
        assert_eq!(svc.timeout_ms, 5000);
        assert!(svc.enabled);
        assert_eq!(svc.active, Slot::Blue);
        assert_eq!(svc.health_path, "/health");
    }

    #[test]
    fn a_misspelled_registry_field_is_an_error_not_a_silent_default() {
        let json = r#"{"name":"x","lane":"api","kind":"service","prefix":"/api/x","retries":3}"#;
        let err = serde_json::from_str::<ServiceDef>(json).unwrap_err().to_string();
        assert!(err.contains("unknown field `retries`"), "{err}");
        let ok = r#"{"name":"x","lane":"api","kind":"service","prefix":"/api/x","retry":3}"#;
        assert_eq!(serde_json::from_str::<ServiceDef>(ok).unwrap().retry, 3);
    }
}
