//! Full fixture-backed runtime metrics and HTTP endpoint test.

#![cfg(feature = "fixtures")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

async fn wait_for_metrics(addr: std::net::SocketAddr, needles: &[&str]) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let metrics = common::scrape_metrics(addr).await;
        if needles
            .iter()
            .all(|needle| metrics.lines().any(|line| line.starts_with(needle)))
        {
            return metrics;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "metrics did not appear: {needles:?}\n{metrics}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn assert_value(metrics: &str, prefix: &str, expected: f64) {
    let line = metrics
        .lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing metric {prefix}\n{metrics}"));
    let value = line
        .split_whitespace()
        .last()
        .expect("metric value")
        .parse::<f64>()
        .expect("numeric metric value");
    assert!(
        (value - expected).abs() < f64::EPSILON,
        "{prefix}: expected {expected}, got {value}; line={line}"
    );
}

#[tokio::test]
async fn e2e_metrics_and_http_endpoints() {
    let runtime = common::start_runtime().await;
    let addr = runtime.handle.local_addr();

    let healthz = reqwest::get(format!("http://{addr}/healthz"))
        .await
        .expect("healthz");
    assert_eq!(healthz.status(), reqwest::StatusCode::OK);

    let root = reqwest::get(format!("http://{addr}/"))
        .await
        .expect("index");
    assert_eq!(root.status(), reqwest::StatusCode::OK);
    let root_body = root.text().await.expect("index body");
    assert!(root_body.contains("qss-exporter"));
    assert!(root_body.contains("0.1.0"));

    let metrics = wait_for_metrics(
        addr,
        &[
            "qss_temperature_celsius",
            r#"qss_port_receive_bytes{port="1",kind="rj45"}"#,
            r#"qss_sfp_voltage_volts{port="9"}"#,
            "qss_lldp_neighbor_count",
        ],
    )
    .await;
    assert_value(
        &metrics,
        r#"qss_temperature_celsius{sensor="switch"}"#,
        48.0,
    );
    assert_value(
        &metrics,
        r#"qss_port_receive_bytes{port="1",kind="rj45"}"#,
        6_416_488_521_050.0,
    );
    assert_value(&metrics, r#"qss_sfp_voltage_volts{port="9"}"#, 3.26);
    assert_value(&metrics, "qss_lldp_neighbor_count", 1.0);

    // At least two independent collector families and exporter self-metrics
    // must be present in the same scrape.
    assert!(metrics.contains("qss_port_transmit_bytes"));
    assert!(metrics.contains("qss_exporter_build_info"));
    assert!(metrics.contains("qss_exporter_collector_runs_total"));
    assert!(metrics.contains("qss_exporter_session_logged_in"));

    runtime.handle.shutdown();
    runtime.handle.wait().await;
}
