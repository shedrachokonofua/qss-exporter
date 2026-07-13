//! HTTP server infrastructure for qss-exporter.

use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use prometheus_client::registry::Registry;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::net::TcpListener;

/// Shared state for the HTTP server.
#[derive(Clone)]
pub struct HttpState {
    pub registry: Arc<Registry>,
    pub ready: Arc<AtomicBool>,
    pub size_hint: Arc<AtomicUsize>,
}

/// Runs the HTTP server on an already-bound listener.
pub async fn run_server(
    listener: TcpListener,
    state: HttpState,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<(), std::io::Error> {
    let app = Router::new()
        .route("/metrics", get(handle_metrics))
        .route("/healthz", get(handle_healthz))
        .route("/readyz", get(handle_readyz))
        .route("/", get(handle_index))
        .fallback(handle_404)
        .with_state(state);

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.changed().await;
        })
        .await?;

    Ok(())
}

async fn handle_metrics(State(state): State<HttpState>) -> impl IntoResponse {
    let body = super::prometheus::render(&state.registry, &state.size_hint);
    Response::builder()
        .header(
            "Content-Type",
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
        )
        .body(body)
        .unwrap_or_else(|_| Response::new(String::new()))
}

async fn handle_healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn handle_readyz(State(state): State<HttpState>) -> impl IntoResponse {
    if state.ready.load(Ordering::Relaxed) {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "starting")
    }
}

async fn handle_index() -> impl IntoResponse {
    let body = format!(
        r#"<!DOCTYPE html>
<html>
<head><title>qss-exporter</title></head>
<body>
<h1>qss-exporter</h1>
<p>Version: {} ({})</p>
<ul>
  <li><a href="/metrics">/metrics</a></li>
  <li><a href="/healthz">/healthz</a></li>
  <li><a href="/readyz">/readyz</a></li>
</ul>
</body>
</html>"#,
        env!("QSS_EXPORTER_BUILD_VERSION"),
        env!("QSS_EXPORTER_GIT_REV")
    );
    Html(body)
}

async fn handle_404() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, "Not Found")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::sync::watch;

    #[tokio::test]
    async fn test_http_server_bind_and_graceful() {
        let registry = Arc::new(Registry::default());
        let ready = Arc::new(AtomicBool::new(false));
        let size_hint = Arc::new(AtomicUsize::new(0));

        let state = HttpState {
            registry,
            ready,
            size_hint,
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let listener = TcpListener::bind(addr).await.unwrap();

        let server_state = state.clone();
        let server_task =
            tokio::spawn(async move { run_server(listener, server_state, shutdown_rx).await });

        shutdown_tx.send(true).unwrap();

        let res = server_task.await.unwrap();
        assert!(res.is_ok());
    }
}
