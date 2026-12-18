//! Aarambh Edge data plane.
//!
//! One process serves one lane. Start it twice for the full system:
//!
//! ```text
//! edge-proxy --lane frontend --listen 127.0.0.1:8080
//! edge-proxy --lane api      --listen 127.0.0.1:8090
//! ```

mod config;
mod gateway;
mod metrics;
mod sync;
mod table;

use std::{sync::Arc, time::Duration};

use clap::Parser;
use pingora::{
    prelude::Opt,
    proxy::http_proxy_service,
    server::{Server, configuration::ServerConf},
    services::background::background_service,
};
use tracing_subscriber::{EnvFilter, fmt};

use crate::{config::Args, gateway::Gateway, metrics::Metrics, sync::Syncer, table::Shared};

fn main() {
    let args = Args::parse();

    fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,pingora_core=warn")),
        )
        .init();

    let keys = match edge_jwt::Keys::new(&args.jwt_secret) {
        Ok(keys) => keys,
        Err(err) => {
            eprintln!("configuration error: {err}");
            std::process::exit(2);
        }
    };
    if args.internal_token.len() < 16 {
        eprintln!("configuration error: INTERNAL_TOKEN must be at least 16 characters long");
        std::process::exit(2);
    }

    // Each lane gets its own pid file and upgrade socket, so two instances never collide
    // and a graceful upgrade finds the right old process.
    let conf = ServerConf {
        threads: args.threads.max(1),
        pid_file: format!("/tmp/edge-proxy-{}.pid", args.lane),
        upgrade_sock: format!("/tmp/edge-proxy-{}-upgrade.sock", args.lane),
        grace_period_seconds: Some(5),
        graceful_shutdown_timeout_seconds: Some(10),
        ..ServerConf::default()
    };

    let opt = Opt { upgrade: args.upgrade, daemon: false, nocapture: false, test: args.test, conf: None };
    let mut server = Server::new_with_opt_and_conf(opt, conf);
    server.bootstrap();

    let shared = Shared::new(args.lane);
    let metrics = Arc::new(Metrics::default());

    let gateway = Gateway {
        lane: args.lane,
        shared: shared.clone(),
        keys,
        token: args.internal_token.clone(),
        limiter: pingora_limits::rate::Rate::new(Duration::from_secs(args.rate_limit_window_secs.max(1))),
        rate_max: args.rate_limit_max,
        rate_window: Duration::from_secs(args.rate_limit_window_secs.max(1)),
        metrics,
        cors_origins: args
            .cors_origins
            .iter()
            .map(|o| o.trim().trim_end_matches('/').to_string())
            .filter(|o| !o.is_empty() && o != "*")
            .collect(),
    };

    let mut proxy = http_proxy_service(&server.configuration, gateway);
    proxy.add_tcp(&args.listen);
    server.add_service(proxy);
    server.add_service(background_service("route-sync", Syncer::new(shared, &args)));

    tracing::info!(lane = %args.lane, listen = %args.listen, control = %args.control_url, instance = %args.instance_name(), "edge-proxy starting");
    server.run_forever();
}
