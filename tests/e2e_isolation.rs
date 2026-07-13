//! A failing metrics-only collector must not poison healthy collectors.

#![cfg(feature = "fixtures")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use qss_exporter::api::ApiError;
use qss_exporter::api::fixtures::FixtureClient;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn e2e_collector_isolation() {
    let fixture = Arc::new(FixtureClient::new(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
    ));
    fixture.with_error("ports_statistics", ApiError::HttpStatus(500));
    let runtime = common::start_runtime_with_fixture(fixture).await;
    let addr = runtime.handle.local_addr();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    let metrics = loop {
        let current = common::scrape_metrics(addr).await;
        let failed = current.lines().any(|line| {
            line.contains(
                r#"qss_exporter_collector_runs_total{collector="port_stats",result="http_status"}"#,
            ) && line
                .split_whitespace()
                .last()
                .and_then(|value| value.parse::<f64>().ok())
                .is_some_and(|value| value >= 1.0)
        });
        let healthy = current
            .lines()
            .any(|line| line.contains(r#"qss_temperature_celsius{sensor="switch"}"#));
        if failed && healthy {
            break current;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "port_stats failure metric did not appear\n{current}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    assert!(
        metrics.contains(r#"qss_temperature_celsius{sensor="switch"}"#),
        "healthy sensor collector disappeared\n{metrics}"
    );
    assert!(
        metrics.contains(
            r#"qss_exporter_collector_runs_total{collector="port_stats",result="http_status"}"#
        ),
        "failure result label missing\n{metrics}"
    );
    assert!(
        !metrics.contains("qss_port_receive_bytes{"),
        "failed port_stats data must not be rendered\n{metrics}"
    );

    runtime.handle.shutdown();
    runtime.handle.wait().await;
}
