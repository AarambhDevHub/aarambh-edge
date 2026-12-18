//! The service registry, the route-table builder, manifest aggregation and the
//! latest health reports. Everything the control plane *knows* lives here.
//!
//! Locking rule: the `RwLock` is only ever held for short, synchronous work.
//! Network calls happen with **no** lock held (see [`Store::refresh_manifests`]).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::RwLock,
    time::{Duration, Instant},
};

use edge_types::{
    AppManifest, AuthMode, HealthReport, Kind, Lane, Registry, Role, Route, RouteTable, ServiceDef,
    ServiceSpec, Slot,
};
use futures_util::future::join_all;

/// The service name used for the control plane's own routes (login, `/api/me`, ...).
pub const CONTROL_SERVICE: &str = "edge-control";

/// Paths the control plane owns on both lanes. A registry entry may not shadow them.
const RESERVED: [&str; 5] = ["/api", "/api/login", "/api/logout", "/api/me", "/api/apps"];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Invalid(String),
    #[error("service `{0}` not found")]
    NotFound(String),
    #[error("could not read or write the registry file: {0}")]
    Io(String),
}

#[derive(Debug, Clone)]
pub struct CachedManifest {
    pub manifest: AppManifest,
    /// `false` when the latest refresh failed (the stale copy is kept).
    pub available: bool,
}

struct Inner {
    registry: Registry,
    version: u64,
    manifests: HashMap<String, CachedManifest>,
    health: HashMap<Lane, (Instant, HealthReport)>,
}

pub struct Store {
    inner: RwLock<Inner>,
    state_file: Option<PathBuf>,
    control_addr: String,
    http: reqwest::Client,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 40 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `host:port`, no scheme, no path.
pub fn valid_member(member: &str) -> bool {
    match member.rsplit_once(':') {
        Some((host, port)) => {
            !host.is_empty()
                && port.parse::<u16>().is_ok()
                && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        }
        None => false,
    }
}

pub fn validate(registry: &Registry) -> Result<(), String> {
    let mut seen = HashSet::new();
    for svc in &registry.services {
        if !valid_name(&svc.name) {
            return Err(format!("`{}` is not a valid service name (letters, digits and dashes)", svc.name));
        }
        if svc.name == CONTROL_SERVICE || !seen.insert(svc.name.clone()) {
            return Err(format!("service name `{}` is reserved or duplicated", svc.name));
        }
        if !svc.prefix.starts_with('/') || (svc.prefix.len() > 1 && svc.prefix.ends_with('/')) {
            return Err(format!(
                "{}: prefix `{}` must start with / and not end with /",
                svc.name, svc.prefix
            ));
        }
        if RESERVED.contains(&svc.prefix.as_str()) {
            return Err(format!("{}: prefix `{}` is owned by the control plane", svc.name, svc.prefix));
        }
        match svc.kind {
            Kind::Shell if svc.prefix != "/" => {
                return Err(format!("{}: the shell must use prefix /", svc.name));
            }
            Kind::App if svc.prefix != format!("/apps/{}", svc.name) => {
                return Err(format!("{}: an app must use prefix /apps/{}", svc.name, svc.name));
            }
            Kind::Service if !svc.prefix.starts_with("/api/") => {
                return Err(format!("{}: a service prefix must start with /api/", svc.name));
            }
            _ => {}
        }
        if matches!(svc.kind, Kind::Shell | Kind::App) && svc.lane != Lane::Frontend {
            return Err(format!("{}: shells and apps belong to the frontend lane", svc.name));
        }
        if svc.kind == Kind::Service && svc.lane != Lane::Api {
            return Err(format!("{}: services belong to the api lane", svc.name));
        }
        if !(100..=120_000).contains(&svc.timeout_ms) || svc.retry > 3 {
            return Err(format!("{}: timeout_ms must be 100-120000 and retry at most 3", svc.name));
        }
        if !svc.health_path.starts_with('/') {
            return Err(format!("{}: health_path must start with /", svc.name));
        }
        for member in svc.blue.iter().chain(&svc.green) {
            if !valid_member(member) {
                return Err(format!("{}: `{member}` is not a host:port address", svc.name));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Route table
// ---------------------------------------------------------------------------

/// Builds the table for one lane. A pure function, so it is easy to test.
pub fn build_table(
    registry: &Registry,
    lane: Lane,
    version: u64,
    manifests: &HashMap<String, CachedManifest>,
    control_addr: &str,
) -> RouteTable {
    let mut table = RouteTable::empty(lane);
    table.version = version;

    // The control plane's own routes, present on both lanes.
    let mut control = vec![
        ("login", "/api/login", AuthMode::Public),
        ("logout", "/api/logout", AuthMode::Public),
        ("me", "/api/me", AuthMode::Optional),
    ];
    if lane == Lane::Frontend {
        // The shell needs the app list, and unknown /api paths must get a JSON 404 from the
        // control plane instead of the shell's HTML page.
        control.push(("apps", "/api/apps", AuthMode::Optional));
        control.push(("api", "/api", AuthMode::Optional));
    }
    for (name, prefix, auth) in control {
        table.routes.push(Route {
            name: name.into(),
            prefix: prefix.into(),
            service: CONTROL_SERVICE.into(),
            auth,
            min_role: Role::Viewer,
            timeout_ms: 5_000,
            retry: 0,
        });
    }
    table.services.insert(
        CONTROL_SERVICE.into(),
        ServiceSpec {
            enabled: true,
            active: Slot::Blue,
            members: vec![control_addr.to_string()],
            health_path: "/healthz".into(),
        },
    );

    for svc in registry.services.iter().filter(|s| s.lane == lane) {
        // For apps, the manifest (published by the app itself) decides who may open it.
        let min_role = match (svc.kind, manifests.get(&svc.name)) {
            (Kind::App, Some(cached)) => cached.manifest.min_role,
            _ => svc.min_role,
        };
        let auth = match svc.kind {
            Kind::Shell => AuthMode::Optional,
            Kind::App | Kind::Service => svc.auth,
        };
        table.routes.push(Route {
            name: svc.name.clone(),
            prefix: svc.prefix.clone(),
            service: svc.name.clone(),
            auth,
            min_role,
            timeout_ms: svc.timeout_ms,
            retry: svc.retry,
        });
        table.services.insert(
            svc.name.clone(),
            ServiceSpec {
                enabled: svc.enabled,
                active: svc.active,
                members: svc.active_members().to_vec(),
                health_path: svc.health_path.clone(),
            },
        );
    }
    table.sort();
    table
}

// ---------------------------------------------------------------------------
// The store
// ---------------------------------------------------------------------------

impl Store {
    /// Loads the registry from `state_file` if it exists, otherwise from `seed`.
    pub fn load(seed: &Path, state_file: Option<PathBuf>, control_addr: String) -> Result<Self, StoreError> {
        let source = match &state_file {
            Some(path) if path.exists() => path.clone(),
            _ => seed.to_path_buf(),
        };
        let raw = std::fs::read_to_string(&source)
            .map_err(|e| StoreError::Io(format!("{}: {e}", source.display())))?;
        let registry: Registry = serde_json::from_str(&raw)
            .map_err(|e| StoreError::Invalid(format!("{}: {e}", source.display())))?;
        Self::from_registry(registry, state_file, control_addr)
    }

    pub fn from_registry(
        registry: Registry,
        state_file: Option<PathBuf>,
        control_addr: String,
    ) -> Result<Self, StoreError> {
        validate(&registry).map_err(StoreError::Invalid)?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(Self {
            inner: RwLock::new(Inner {
                registry,
                version: 1,
                manifests: HashMap::new(),
                health: HashMap::new(),
            }),
            state_file,
            control_addr,
            http,
        })
    }

    pub fn version(&self) -> u64 {
        self.inner.read().expect("store lock").version
    }

    pub fn registry(&self) -> Registry {
        self.inner.read().expect("store lock").registry.clone()
    }

    pub fn table(&self, lane: Lane) -> RouteTable {
        let inner = self.inner.read().expect("store lock");
        build_table(&inner.registry, lane, inner.version, &inner.manifests, &self.control_addr)
    }

    // ----- mutations (each one validates, bumps the version and saves) -----

    fn mutate<T>(
        &self,
        change: impl FnOnce(&mut Registry) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut inner = self.inner.write().expect("store lock");
        let mut candidate = inner.registry.clone();
        let out = change(&mut candidate)?;
        validate(&candidate).map_err(StoreError::Invalid)?;
        self.save(&candidate)?;
        inner.registry = candidate;
        inner.version += 1;
        Ok(out)
    }

    fn save(&self, registry: &Registry) -> Result<(), StoreError> {
        let Some(path) = &self.state_file else { return Ok(()) };
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| StoreError::Io(e.to_string()))?;
        }
        let json = serde_json::to_string_pretty(registry).map_err(|e| StoreError::Io(e.to_string()))?;
        // Write to a temp file and rename, so a crash never leaves half a registry behind.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| StoreError::Io(e.to_string()))?;
        std::fs::rename(&tmp, path).map_err(|e| StoreError::Io(e.to_string()))
    }

    fn find_mut<'a>(registry: &'a mut Registry, name: &str) -> Result<&'a mut ServiceDef, StoreError> {
        registry.services.iter_mut().find(|s| s.name == name).ok_or_else(|| StoreError::NotFound(name.into()))
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<ServiceDef, StoreError> {
        self.mutate(|registry| {
            let svc = Self::find_mut(registry, name)?;
            svc.enabled = enabled;
            Ok(svc.clone())
        })
    }

    /// Blue/green switch. The target slot must have at least one member.
    pub fn set_active_slot(&self, name: &str, slot: Slot) -> Result<ServiceDef, StoreError> {
        self.mutate(|registry| {
            let svc = Self::find_mut(registry, name)?;
            if svc.members(slot).is_empty() {
                return Err(StoreError::Invalid(format!("the {slot} slot of `{name}` has no members")));
            }
            svc.active = slot;
            Ok(svc.clone())
        })
    }

    pub fn set_members(
        &self,
        name: &str,
        slot: Slot,
        members: Vec<String>,
    ) -> Result<ServiceDef, StoreError> {
        self.mutate(|registry| {
            let svc = Self::find_mut(registry, name)?;
            if members.is_empty() && svc.active == slot {
                return Err(StoreError::Invalid("the active slot must keep at least one member".into()));
            }
            *svc.members_mut(slot) = members;
            Ok(svc.clone())
        })
    }

    // ----- health -----

    pub fn record_health(&self, report: HealthReport) {
        self.inner.write().expect("store lock").health.insert(report.lane, (Instant::now(), report));
    }

    /// Health of `service`'s members as the proxy of its lane last reported it.
    pub fn health_of(&self, lane: Lane, service: &str) -> BTreeMap<String, bool> {
        let inner = self.inner.read().expect("store lock");
        match inner.health.get(&lane) {
            Some((_, report)) => report
                .backends
                .iter()
                .filter(|b| b.service == service)
                .map(|b| (b.addr.clone(), b.healthy))
                .collect(),
            None => BTreeMap::new(),
        }
    }

    /// `(lane, instance, table_version, age_seconds)` for each proxy that has reported.
    pub fn proxies(&self) -> Vec<(Lane, String, u64, f64)> {
        let inner = self.inner.read().expect("store lock");
        let mut out: Vec<_> = inner
            .health
            .iter()
            .map(|(lane, (at, r))| (*lane, r.instance.clone(), r.table_version, at.elapsed().as_secs_f64()))
            .collect();
        out.sort_by_key(|(lane, ..)| lane.as_str());
        out
    }

    // ----- manifests -----

    /// Fetches every app's `manifest.json` (no lock held during the network calls), then
    /// stores the results. Bumps the version when an app's `min_role` changed, because
    /// the proxies enforce it.
    pub async fn refresh_manifests(&self) {
        let targets: Vec<(String, String, Vec<String>)> = {
            let inner = self.inner.read().expect("store lock");
            inner
                .registry
                .services
                .iter()
                .filter(|s| s.kind == Kind::App && s.enabled)
                .map(|s| (s.name.clone(), s.prefix.clone(), s.active_members().to_vec()))
                .collect()
        };

        let fetched = join_all(targets.iter().map(|(name, prefix, members)| async move {
            (name.clone(), self.fetch_manifest(name, prefix, members).await)
        }))
        .await;

        let mut inner = self.inner.write().expect("store lock");
        let mut changed = false;
        for (name, result) in fetched {
            match result {
                Ok(manifest) => {
                    let previous = inner.manifests.get(&name).map(|c| (c.manifest.min_role, c.available));
                    if previous.map(|(role, _)| role) != Some(manifest.min_role) {
                        changed = true;
                    }
                    inner.manifests.insert(name, CachedManifest { manifest, available: true });
                }
                Err(err) => {
                    tracing::warn!(app = %name, %err, "manifest fetch failed");
                    if let Some(cached) = inner.manifests.get_mut(&name) {
                        cached.available = false;
                    }
                }
            }
        }
        if changed {
            inner.version += 1;
        }
    }

    async fn fetch_manifest(
        &self,
        name: &str,
        prefix: &str,
        members: &[String],
    ) -> Result<AppManifest, String> {
        let mut last_error = "no members".to_string();
        for member in members {
            let url = format!("http://{member}{prefix}/manifest.json");
            match self.http.get(&url).send().await {
                Ok(res) if res.status().is_success() => match res.json::<AppManifest>().await {
                    Ok(mut manifest) => {
                        // The manifest cannot lie about who it is: the registry decides name and path.
                        manifest.name = name.to_string();
                        manifest.base_path = format!("{prefix}/");
                        manifest.available = true;
                        return Ok(manifest);
                    }
                    Err(e) => last_error = format!("{url}: bad manifest: {e}"),
                },
                Ok(res) => last_error = format!("{url}: status {}", res.status()),
                Err(e) => last_error = format!("{url}: {e}"),
            }
        }
        Err(last_error)
    }

    /// The apps `role` may open, sorted for the navigation.
    pub fn apps_for(&self, role: Role) -> Vec<AppManifest> {
        let inner = self.inner.read().expect("store lock");
        let mut apps: Vec<AppManifest> = inner
            .registry
            .services
            .iter()
            .filter(|s| s.kind == Kind::App && s.enabled)
            .filter_map(|s| inner.manifests.get(&s.name))
            .filter(|c| role >= c.manifest.min_role)
            .map(|c| AppManifest { available: c.available, ..c.manifest.clone() })
            .collect();
        apps.sort_by(|a, b| (a.order, &a.name).cmp(&(b.order, &b.name)));
        apps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> Registry {
        serde_json::from_str(include_str!("../../config/registry.json")).expect("seed registry parses")
    }

    #[test]
    fn the_seed_registry_is_valid() {
        validate(&seed()).unwrap();
    }

    #[test]
    fn the_compose_registry_is_valid_and_uses_service_names() {
        let registry: Registry =
            serde_json::from_str(include_str!("../../deploy/registry.compose.json")).unwrap();
        validate(&registry).unwrap();
        let orders = registry.services.iter().find(|s| s.name == "orders-svc").unwrap();
        assert_eq!(orders.blue, vec!["orders-svc-blue:9101"]);
        assert_eq!(orders.green, vec!["orders-svc-green:9201"]);
        assert_eq!(registry.services.len(), seed().services.len());
    }

    #[test]
    fn frontend_table_has_apps_shell_and_control_routes() {
        let table = build_table(&seed(), Lane::Frontend, 3, &HashMap::new(), "127.0.0.1:9000");
        assert_eq!(table.version, 3);
        let names: Vec<_> = table.routes.iter().map(|r| r.name.as_str()).collect();
        for expected in ["shell", "orders", "analytics", "users", "login", "logout", "me", "apps", "api"] {
            assert!(names.contains(&expected), "{expected} missing from {names:?}");
        }
        assert!(!names.contains(&"orders-svc"), "api-lane services must not appear in the frontend lane");
        // Longest prefixes first, and the shell catch-all last.
        assert_eq!(table.routes.last().unwrap().prefix, "/");
        let hit = &table.routes[table.find("/apps/orders/main.wasm").unwrap()];
        assert_eq!(hit.name, "orders");
        let hit = &table.routes[table.find("/api/orders").unwrap()];
        assert_eq!(hit.service, CONTROL_SERVICE, "unknown /api paths go to the control plane's JSON 404");
    }

    #[test]
    fn api_table_has_services_and_only_the_session_routes() {
        let table = build_table(&seed(), Lane::Api, 1, &HashMap::new(), "127.0.0.1:9000");
        let hit = &table.routes[table.find("/api/users/3/role").unwrap()];
        assert_eq!((hit.name.as_str(), hit.min_role), ("users-svc", Role::Admin));
        assert!(table.find("/apps/orders/").is_none(), "no frontend routes in the api lane");
        assert!(table.find("/api/apps").is_none());
        assert_eq!(table.services["orders-svc"].members, vec!["127.0.0.1:9101"]);
    }

    #[test]
    fn switching_the_slot_changes_the_members_the_proxy_sees() {
        let store = Store::from_registry(seed(), None, "127.0.0.1:9000".into()).unwrap();
        let v = store.version();
        store.set_active_slot("orders-svc", Slot::Green).unwrap();
        assert_eq!(store.version(), v + 1);
        let table = store.table(Lane::Api);
        assert_eq!(table.services["orders-svc"].members, vec!["127.0.0.1:9201"]);
        assert_eq!(table.services["orders-svc"].active, Slot::Green);
    }

    #[test]
    fn invalid_changes_are_refused_and_do_not_bump_the_version() {
        let store = Store::from_registry(seed(), None, "127.0.0.1:9000".into()).unwrap();
        let v = store.version();
        assert!(store.set_members("orders-svc", Slot::Green, vec!["not an address".into()]).is_err());
        assert!(
            store.set_members("orders-svc", Slot::Blue, vec![]).is_err(),
            "active slot cannot be emptied"
        );
        store.set_members("orders-svc", Slot::Green, vec![]).unwrap();
        assert!(store.set_active_slot("orders-svc", Slot::Green).is_err(), "cannot switch to an empty slot");
        assert!(matches!(store.set_enabled("nope", true), Err(StoreError::NotFound(_))));
        assert_eq!(store.version(), v + 1, "only the one valid change counted");
    }

    #[test]
    fn manifest_min_role_overrides_the_registry_default() {
        let mut manifests = HashMap::new();
        manifests.insert(
            "orders".to_string(),
            CachedManifest {
                manifest: AppManifest {
                    name: "orders".into(),
                    label: "Orders".into(),
                    icon: "o".into(),
                    description: "d".into(),
                    base_path: "/apps/orders/".into(),
                    version: "1".into(),
                    min_role: Role::Manager,
                    order: 1,
                    available: true,
                },
                available: true,
            },
        );
        let table = build_table(&seed(), Lane::Frontend, 1, &manifests, "127.0.0.1:9000");
        let route = table.routes.iter().find(|r| r.name == "orders").unwrap();
        assert_eq!(route.min_role, Role::Manager);
    }

    #[test]
    fn registry_rules() {
        let mut reg = seed();
        reg.services[0].prefix = "/api".into();
        assert!(validate(&reg).is_err(), "reserved prefix");
        let mut reg = seed();
        reg.services[4].prefix = "/orders".into();
        assert!(validate(&reg).is_err(), "service prefix must be under /api/");
        let mut reg = seed();
        reg.services[1].prefix = "/apps/other".into();
        assert!(validate(&reg).is_err(), "app prefix must match its name");
        assert!(valid_member("orders-svc:9101") && valid_member("127.0.0.1:80"));
        assert!(!valid_member("http://x:1") && !valid_member("x") && !valid_member("x:99999"));
    }

    #[test]
    fn changes_are_saved_and_loaded_again() {
        let dir = std::env::temp_dir().join(format!("edge-store-{}", std::process::id()));
        let state = dir.join("registry.json");
        let _ = std::fs::remove_dir_all(&dir);
        let seed_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../config/registry.json");
        let store = Store::load(&seed_path, Some(state.clone()), "127.0.0.1:9000".into()).unwrap();
        store.set_active_slot("users-svc", Slot::Green).unwrap();
        let again = Store::load(&seed_path, Some(state), "127.0.0.1:9000".into()).unwrap();
        let svc = again.registry().services.into_iter().find(|s| s.name == "users-svc").unwrap();
        assert_eq!(svc.active, Slot::Green);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
