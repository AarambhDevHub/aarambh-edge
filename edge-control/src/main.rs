use std::sync::Arc;

use edge_control::{AppState, build_app, config::Config, store::Store};
use tracing_subscriber::{EnvFilter, fmt};

#[tokio::main]
async fn main() {
    fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("edge_control=info,tower_http=info")),
        )
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("configuration error: {err}");
            std::process::exit(2);
        }
    };

    let store =
        match Store::load(&config.registry_seed, config.registry_file.clone(), config.control_addr.clone()) {
            Ok(store) => Arc::new(store),
            Err(err) => {
                eprintln!("registry error: {err}");
                std::process::exit(2);
            }
        };

    // Keep the app manifests fresh. The first tick runs immediately.
    let refresher = store.clone();
    let interval = config.manifest_interval;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            refresher.refresh_manifests().await;
        }
    });

    let bind = config.bind;
    let state = AppState::new(config, store).expect("failed to seed users");
    let listener = tokio::net::TcpListener::bind(bind).await.expect("failed to bind");
    tracing::info!("control plane listening on http://{bind}  (dashboard: /admin)");

    axum::serve(listener, build_app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server error");
}

/// Ctrl+C in a terminal, or SIGTERM from `docker stop` and process managers.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
    tracing::info!("shutting down");
}
