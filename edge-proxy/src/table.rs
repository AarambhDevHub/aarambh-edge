//! The live routing state: the route table plus one health-checked pool per service.
//!
//! The table sits behind an [`ArcSwap`], so request handling never takes a lock, and
//! a new table is swapped in atomically while old requests finish on the old one.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use arc_swap::ArcSwap;
use edge_types::{Lane, RouteTable};
use pingora::{
    lb::{LoadBalancer, health_check::HttpHealthCheck, selection::RoundRobin},
    services::background::BackgroundService,
};
use tokio::sync::watch;

/// What identifies a pool. If the key did not change, the old pool (and its health
/// state) is reused when a new table arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolKey {
    /// `(label as written in the registry, resolved address)`, sorted.
    pub addrs: Vec<(String, SocketAddr)>,
    pub health_path: String,
}

/// A group of interchangeable backends with round-robin selection and active health checks.
pub struct Pool {
    pub lb: Arc<LoadBalancer<RoundRobin>>,
    /// Resolved `ip:port` -> label from the registry (`orders-svc:9101`), for logs and the dashboard.
    labels: HashMap<String, String>,
    key: PoolKey,
    /// Dropping the pool stops its health-check task.
    stop: watch::Sender<bool>,
}

impl Drop for Pool {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

impl Pool {
    /// Must be called inside a Tokio runtime: it spawns the health-check task.
    pub async fn start(key: PoolKey, health_interval: Duration) -> Result<Arc<Pool>, String> {
        let resolved: Vec<String> = key.addrs.iter().map(|(_, addr)| addr.to_string()).collect();
        let mut lb = LoadBalancer::<RoundRobin>::try_from_iter(resolved).map_err(|e| e.to_string())?;

        let mut check = HttpHealthCheck::new("edge", false);
        let uri = key.health_path.parse().map_err(|e| format!("bad health path {}: {e}", key.health_path))?;
        check.req.set_uri(uri);
        // Two failed checks in a row take a backend out, one success brings it back.
        check.consecutive_failure = 2;
        check.consecutive_success = 1;
        lb.set_health_check(Box::new(check));
        lb.health_check_frequency = Some(health_interval);
        lb.parallel_health_check = true;

        let lb = Arc::new(lb);
        let (stop, shutdown) = watch::channel(false);
        let background = lb.clone();
        tokio::spawn(async move { background.start(shutdown).await });

        let labels = key.addrs.iter().map(|(label, addr)| (addr.to_string(), label.clone())).collect();
        Ok(Arc::new(Pool { lb, labels, key, stop }))
    }

    pub fn key(&self) -> &PoolKey {
        &self.key
    }

    /// The registry label for a resolved backend address.
    pub fn label_of(&self, addr: &str) -> String {
        self.labels.get(addr).cloned().unwrap_or_else(|| addr.to_string())
    }

    /// `(label, healthy)` for every member.
    pub fn snapshot(&self) -> Vec<(String, bool)> {
        let backends = self.lb.backends();
        let mut out: Vec<(String, bool)> = backends
            .get_backend()
            .iter()
            .map(|b| (self.label_of(&b.addr.to_string()), backends.ready(b)))
            .collect();
        out.sort();
        out
    }
}

/// Resolves `host:port` strings. Hostnames (Docker service names) can resolve to a new IP
/// when a container is recreated, which is why this runs again every few seconds.
pub async fn resolve(members: &[String]) -> Vec<(String, SocketAddr)> {
    let mut out = Vec::new();
    for member in members {
        match tokio::net::lookup_host(member.as_str()).await {
            Ok(mut addrs) => match addrs.next() {
                Some(addr) => out.push((member.clone(), addr)),
                None => tracing::warn!(%member, "member resolved to no address"),
            },
            Err(err) => tracing::warn!(%member, %err, "could not resolve member"),
        }
    }
    out.sort();
    out
}

pub struct LiveTable {
    pub table: RouteTable,
    pub pools: HashMap<String, Arc<Pool>>,
}

impl LiveTable {
    pub fn empty(lane: Lane) -> Self {
        Self { table: RouteTable::empty(lane), pools: HashMap::new() }
    }

    /// Builds the live state for `table`, **reusing** every pool of `previous` whose key is unchanged.
    pub async fn build(
        table: RouteTable,
        previous: Option<&LiveTable>,
        health_interval: Duration,
    ) -> LiveTable {
        let mut pools = HashMap::new();
        for (name, spec) in &table.services {
            let key = PoolKey { addrs: resolve(&spec.members).await, health_path: spec.health_path.clone() };
            if let Some(old) = previous.and_then(|p| p.pools.get(name)).filter(|p| *p.key() == key) {
                pools.insert(name.clone(), old.clone());
                continue;
            }
            match Pool::start(key, health_interval).await {
                Ok(pool) => {
                    pools.insert(name.clone(), pool);
                }
                Err(err) => tracing::error!(service = %name, %err, "could not build pool"),
            }
        }
        LiveTable { table, pools }
    }

    /// `(service, label, healthy)` for every backend of every pool.
    pub fn health(&self) -> Vec<(String, String, bool)> {
        let mut out = Vec::new();
        for (service, pool) in &self.pools {
            for (label, healthy) in pool.snapshot() {
                out.push((service.clone(), label, healthy));
            }
        }
        out.sort();
        out
    }
}

/// Shared between the request path and the background sync task.
pub struct Shared {
    pub live: ArcSwap<LiveTable>,
    /// `false` until the first route table has arrived.
    pub loaded: AtomicBool,
}

impl Shared {
    pub fn new(lane: Lane) -> Arc<Self> {
        Arc::new(Self { live: ArcSwap::from_pointee(LiveTable::empty(lane)), loaded: AtomicBool::new(false) })
    }
}
