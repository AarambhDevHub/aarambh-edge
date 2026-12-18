//! The background task that keeps the proxy in step with the control plane:
//!
//! * polls `GET /internal/routes` (cheap: an `ETag` answers `304` when nothing changed),
//! * rebuilds pools when hostnames start resolving to new addresses,
//! * reports backend health to `POST /internal/health` for the dashboard.
//!
//! If the control plane is down the proxy simply keeps serving the last good table.

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use edge_types::{BackendHealth, HDR_INTERNAL_TOKEN, HealthReport, Lane, RouteTable};
use pingora::{server::ShutdownWatch, services::background::BackgroundService};
use reqwest::StatusCode;

use crate::{
    config::Args,
    table::{LiveTable, Shared},
};

pub struct Syncer {
    shared: Arc<Shared>,
    lane: Lane,
    instance: String,
    control_url: String,
    token: String,
    sync_interval: Duration,
    health_interval: Duration,
    resolve_interval: Duration,
    client: reqwest::Client,
}

impl Syncer {
    pub fn new(shared: Arc<Shared>, args: &Args) -> Self {
        Self {
            shared,
            lane: args.lane,
            instance: args.instance_name(),
            control_url: args.control_url.trim_end_matches('/').to_string(),
            token: args.internal_token.clone(),
            sync_interval: args.sync_interval(),
            health_interval: args.health_interval(),
            resolve_interval: Duration::from_secs(args.resolve_interval_secs.max(1)),
            client: reqwest::Client::builder().timeout(Duration::from_secs(3)).build().expect("http client"),
        }
    }

    /// Returns the new ETag when a table arrived, `Ok(None)` when nothing changed.
    async fn fetch(&self, etag: Option<&str>) -> Result<Option<(RouteTable, Option<String>)>, String> {
        let url = format!("{}/internal/routes?lane={}", self.control_url, self.lane);
        let mut request = self.client.get(&url).header(HDR_INTERNAL_TOKEN, &self.token);
        if let Some(etag) = etag {
            request = request.header("if-none-match", etag);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        match response.status() {
            StatusCode::NOT_MODIFIED => Ok(None),
            StatusCode::OK => {
                let etag = response.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_string);
                let table: RouteTable = response.json().await.map_err(|e| format!("bad route table: {e}"))?;
                if table.lane != self.lane {
                    return Err(format!(
                        "the control plane sent a {} table to a {} proxy",
                        table.lane, self.lane
                    ));
                }
                Ok(Some((table, etag)))
            }
            other => Err(format!("control plane answered {other}")),
        }
    }

    async fn report(&self) {
        let live = self.shared.live.load();
        let report = HealthReport {
            lane: self.lane,
            instance: self.instance.clone(),
            table_version: live.table.version,
            backends: live
                .health()
                .into_iter()
                .map(|(service, addr, healthy)| BackendHealth { service, addr, healthy })
                .collect(),
        };
        let url = format!("{}/internal/health", self.control_url);
        if let Err(err) =
            self.client.post(&url).header(HDR_INTERNAL_TOKEN, &self.token).json(&report).send().await
        {
            tracing::debug!(%err, "could not report health");
        }
    }
}

#[async_trait]
impl BackgroundService for Syncer {
    async fn start(&self, mut shutdown: ShutdownWatch) {
        let mut ticker = tokio::time::interval(self.sync_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut etag: Option<String> = None;
        let mut last_resolve = Instant::now();
        let mut last_report = Instant::now() - Duration::from_secs(3600);
        let mut failing = false;

        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                    continue;
                }
                _ = ticker.tick() => {}
            }

            match self.fetch(etag.as_deref()).await {
                Ok(Some((table, new_etag))) => {
                    if failing {
                        tracing::info!("control plane is reachable again");
                        failing = false;
                    }
                    let version = table.version;
                    let previous = self.shared.live.load_full();
                    let live = LiveTable::build(table, Some(&previous), self.health_interval).await;
                    self.shared.live.store(Arc::new(live));
                    self.shared.loaded.store(true, Ordering::Release);
                    etag = new_etag;
                    last_resolve = Instant::now();
                    tracing::info!(version, lane = %self.lane, "route table updated");
                }
                Ok(None) => {
                    if failing {
                        tracing::info!("control plane is reachable again");
                        failing = false;
                    }
                    // Nothing changed, but container IPs might have: re-resolve now and then.
                    if last_resolve.elapsed() >= self.resolve_interval {
                        last_resolve = Instant::now();
                        let previous = self.shared.live.load_full();
                        let live =
                            LiveTable::build(previous.table.clone(), Some(&previous), self.health_interval)
                                .await;
                        self.shared.live.store(Arc::new(live));
                    }
                }
                Err(err) => {
                    if !failing {
                        tracing::warn!(%err, "cannot reach the control plane, serving the last good table");
                        failing = true;
                    }
                }
            }

            if last_report.elapsed() >= Duration::from_secs(2) {
                last_report = Instant::now();
                self.report().await;
            }
        }
    }
}
