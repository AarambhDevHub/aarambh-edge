//! Command-line flags. Every flag can also come from an environment variable,
//! which is how the Docker images are configured.

use std::time::Duration;

use clap::Parser;
use edge_types::Lane;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "edge-proxy",
    version,
    about = "Aarambh Edge data plane (Pingora). One instance serves one lane."
)]
pub struct Args {
    /// Which lane this instance serves: `frontend` (apps and shell) or `api` (microservices).
    #[arg(long, env = "EDGE_LANE")]
    pub lane: Lane,

    /// Address to listen on for client traffic.
    #[arg(long, env = "EDGE_LISTEN", default_value = "127.0.0.1:8080")]
    pub listen: String,

    /// Base URL of the control plane.
    #[arg(long, env = "CONTROL_URL", default_value = "http://127.0.0.1:9000")]
    pub control_url: String,

    /// Shared secret for the control plane and for this proxy's own `/__edge/*` endpoints.
    #[arg(long, env = "INTERNAL_TOKEN", hide_env_values = true)]
    pub internal_token: String,

    /// Secret used to verify the session cookie (the same one the control plane signs with).
    #[arg(long, env = "JWT_SECRET", hide_env_values = true)]
    pub jwt_secret: String,

    /// Browser origins allowed to call this lane with cookies (CORS), comma separated, exact match.
    /// Example: `http://127.0.0.1:8080`. Empty means no CORS headers at all. `*` is never accepted,
    /// because credentialed requests cannot use it.
    #[arg(long, env = "CORS_ORIGINS", value_delimiter = ',', default_value = "")]
    pub cors_origins: Vec<String>,

    /// Requests allowed per client IP in one window before answering 429.
    #[arg(long, env = "RATE_LIMIT_MAX", default_value_t = 300)]
    pub rate_limit_max: isize,

    /// Length of the rate limit window in seconds.
    #[arg(long, env = "RATE_LIMIT_WINDOW_SECS", default_value_t = 10)]
    pub rate_limit_window_secs: u64,

    /// How often to ask the control plane for a new route table.
    #[arg(long, env = "SYNC_INTERVAL_MS", default_value_t = 1000)]
    pub sync_interval_ms: u64,

    /// How often each backend is health checked.
    #[arg(long, env = "HEALTH_INTERVAL_MS", default_value_t = 1000)]
    pub health_interval_ms: u64,

    /// How often hostnames in pools are resolved again (containers get new IPs when recreated).
    #[arg(long, env = "RESOLVE_INTERVAL_SECS", default_value_t = 5)]
    pub resolve_interval_secs: u64,

    /// Worker threads for the proxy service.
    #[arg(long, env = "EDGE_THREADS", default_value_t = 2)]
    pub threads: usize,

    /// Name shown in the dashboard. Defaults to `<lane>-<pid>`.
    #[arg(long, env = "INSTANCE")]
    pub instance: Option<String>,

    /// Take over the listening sockets from a running old instance (zero-downtime upgrade).
    #[arg(long)]
    pub upgrade: bool,

    /// Check the configuration and exit.
    #[arg(long)]
    pub test: bool,
}

impl Args {
    pub fn instance_name(&self) -> String {
        self.instance.clone().unwrap_or_else(|| format!("{}-{}", self.lane, std::process::id()))
    }

    pub fn sync_interval(&self) -> Duration {
        Duration::from_millis(self.sync_interval_ms.max(100))
    }

    pub fn health_interval(&self) -> Duration {
        Duration::from_millis(self.health_interval_ms.max(200))
    }
}
