//! Graceful shutdown while a collector request is in flight.

#![cfg(feature = "fixtures")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use qss_exporter::api::fixtures::FixtureClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

mod common;

/// Shutdown must complete within the configured timeout, leave no staging
/// files, and expose readyz=false (503) before the HTTP listener closes.
#[tokio::test]
async fn shutdown_mid_cycle_is_clean() {
    let fixture = Arc::new(FixtureClient::new(common::fixtures_dir_path()));
    fixture.with_delay("system_sensor", Duration::from_secs(30));

    let (signal_client, started) = common::SignalClient::new(fixture, "system_sensor");
    let signal_client = Arc::new(signal_client);
    let harness = common::start_runtime_with_client(signal_client).await;
    let addr = harness.handle.local_addr();
    let obs_dir = harness.obs_dir.clone();

    common::wait_for_ready(addr).await;
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("sensor request did not start");

    let mut readiness_probe = TcpStream::connect(addr)
        .await
        .expect("connect readiness probe");
    readiness_probe
        .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n")
        .await
        .expect("write partial readiness request");
    tokio::time::sleep(Duration::from_millis(10)).await;
    harness.handle.shutdown();

    let saw_503 = tokio::time::timeout(harness.shutdown_timeout + Duration::from_secs(2), async {
        readiness_probe
            .write_all(b"\r\n")
            .await
            .expect("complete readiness request");
        let mut response = Vec::new();
        readiness_probe
            .read_to_end(&mut response)
            .await
            .expect("read readiness response");
        response
            .windows(b"503 Service Unavailable".len())
            .any(|window| window == b"503 Service Unavailable")
    })
    .await
    .expect("readyz did not become unavailable");
    assert!(saw_503, "readyz should return 503 during shutdown");
    tokio::time::timeout(
        harness.shutdown_timeout + Duration::from_secs(5),
        harness.handle.wait(),
    )
    .await
    .expect("shutdown exceeded timeout");

    let staging_files: Vec<_> = std::fs::read_dir(obs_dir)
        .expect("observation directory")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        staging_files.is_empty(),
        "staging files left after shutdown: {staging_files:?}"
    );
}
