//! ProductionClient session/re-authentication test against a local QSS mock.

#![cfg(feature = "fixtures")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use prometheus_client::registry::Registry;
use qss_exporter::api::ApiClient;
use qss_exporter::api::client::ProductionClient;
use qss_exporter::api::endpoints::SYSTEM_INFO;
use qss_exporter::config::{Credentials, SwitchConfig};
use qss_exporter::outputs::prometheus::{SelfMetrics, render};

#[derive(Default)]
struct MockState {
    logins: AtomicUsize,
    info_requests: AtomicUsize,
    exits: AtomicUsize,
}

async fn about() -> &'static str {
    r#"{"ApiVersion":"v2","Hostname":"test-switch"}"#
}

async fn login(State(state): State<Arc<MockState>>) -> (StatusCode, String) {
    let generation = state.logins.fetch_add(1, Ordering::SeqCst) + 1;
    (
        StatusCode::OK,
        format!(r#"{{"error_code":200,"result":"tok-{generation}"}}"#),
    )
}

async fn system_info(State(state): State<Arc<MockState>>) -> (StatusCode, &'static str) {
    match state.info_requests.fetch_add(1, Ordering::SeqCst) {
        // First authenticated read after the initial login.
        0 | 2 | 4 => (
            StatusCode::OK,
            r#"{"hostname":"mock","mac":"aa:bb:cc:dd:ee:ff"}"#,
        ),
        // The first auth failure is an HTTP status.
        1 => (StatusCode::UNAUTHORIZED, r#"{"error":"expired"}"#),
        // The second auth failure is a successful HTTP response carrying an
        // auth envelope, exercising the body-peek path.
        3 => (StatusCode::OK, r#"{"error_code":401,"result":null}"#),
        _ => (
            StatusCode::OK,
            r#"{"hostname":"mock","mac":"aa:bb:cc:dd:ee:ff"}"#,
        ),
    }
}

async fn exit(State(state): State<Arc<MockState>>) -> StatusCode {
    state.exits.fetch_add(1, Ordering::SeqCst);
    StatusCode::OK
}

#[tokio::test]
async fn e2e_production_session_relogin_and_exit() {
    let state = Arc::new(MockState::default());
    let app = Router::new()
        .route("/api/about", get(about))
        .route("/api/v2/users/login", post(login))
        .route("/api/v2/system/info", get(system_info))
        .route("/api/v2/users/exit", post(exit))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock listener");
    let addr = listener.local_addr().expect("mock address");
    let server = tokio::spawn(axum::serve(listener, app).into_future());

    let switch = SwitchConfig {
        instance: "session-test".to_string(),
        url: format!("http://{addr}"),
        username_file: PathBuf::from("/dev/null"),
        password_file: PathBuf::from("/dev/null"),
        tls_ca_file: PathBuf::new(),
        tls_insecure: false,
        insecure_http: true,
        request_timeout: Duration::from_secs(5),
        max_in_flight: 1,
        min_request_spacing: Duration::ZERO,
        state_directory: PathBuf::from("/tmp/qss-exporter-session-test"),
    };
    let credentials = Credentials {
        username: "operator".to_string(),
        password: "password".to_string(),
    };
    let mut registry = Registry::default();
    let self_metrics = Arc::new(SelfMetrics::new(&mut registry));
    let client = ProductionClient::new(
        &switch,
        &credentials,
        self_metrics.clone(),
        self_metrics.clone(),
    )
    .expect("production client");

    client.preflight().await.expect("preflight");
    assert_eq!(state.logins.load(Ordering::SeqCst), 1);

    // One successful read, then an HTTP 401 + exactly one relogin/retry.
    client.get(SYSTEM_INFO).await.expect("first system info");
    client
        .get(SYSTEM_INFO)
        .await
        .expect("HTTP 401 should reauthenticate");
    // A 200 response containing error_code=401 follows the same path.
    client
        .get(SYSTEM_INFO)
        .await
        .expect("body-peek auth should reauthenticate");
    assert_eq!(state.logins.load(Ordering::SeqCst), 3);

    client.close().await;
    assert_eq!(state.exits.load(Ordering::SeqCst), 1);

    let hint = std::sync::atomic::AtomicUsize::new(0);
    let metrics = render(&registry, &hint);
    let relogins = metrics
        .lines()
        .find(|line| line.starts_with("qss_exporter_relogins_total"))
        .and_then(|line| line.split_whitespace().last())
        .and_then(|value| value.parse::<f64>().ok());
    assert_eq!(
        relogins,
        Some(2.0),
        "expected exactly two relogins\n{metrics}"
    );
    let logins = metrics
        .lines()
        .find(|line| line.starts_with(r#"qss_exporter_logins_total{result="ok"}"#))
        .and_then(|line| line.split_whitespace().last())
        .and_then(|value| value.parse::<f64>().ok());
    assert_eq!(
        logins,
        Some(3.0),
        "expected three successful logins\n{metrics}"
    );

    server.abort();
    let _ = server.await;
}
