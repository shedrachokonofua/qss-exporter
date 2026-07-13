//! Observation sealing, control records, deterministic IDs, and LLDP deltas.

#![cfg(feature = "fixtures")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashSet;
use std::time::Duration;

fn parse_lines(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .expect("sealed file")
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("valid NDJSON"))
        .collect()
}

async fn wait_for_collector_file(
    runtime: &common::TestRuntime,
    collector: &str,
) -> (std::path::PathBuf, Vec<serde_json::Value>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        for path in common::sealed_files(&runtime.obs_dir) {
            let lines = parse_lines(&path);
            if lines
                .last()
                .and_then(|line| line.get("collector"))
                .and_then(|v| v.as_str())
                == Some(collector)
                && lines
                    .last()
                    .and_then(|line| line.get("status"))
                    .and_then(|v| v.as_str())
                    == Some("complete")
            {
                return (path, lines);
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no complete {collector} snapshot"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn e2e_observations_seal_and_neighbor_disappearance() {
    let runtime = common::start_runtime().await;
    let (_, lldp_lines) = wait_for_collector_file(&runtime, "lldp").await;
    let (_, fdb_lines) = wait_for_collector_file(&runtime, "mac_fdb").await;

    for lines in [&lldp_lines, &fdb_lines] {
        assert!(lines.len() >= 2, "expected data record and control record");
        let control = lines.last().expect("control record");
        assert_eq!(control["kind"], "snapshot_complete");
        assert_eq!(control["status"], "complete");
        assert_eq!(
            control["record_count"].as_u64(),
            Some((lines.len() - 1) as u64)
        );
        let ids: HashSet<_> = lines[..lines.len() - 1]
            .iter()
            .filter_map(|line| line.get("observation_id").and_then(|value| value.as_str()))
            .collect();
        assert_eq!(ids.len(), lines.len() - 1, "observation IDs must be unique");
        assert!(
            ids.iter()
                .all(|id| id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())),
            "observation IDs must be deterministic 128-bit hex values"
        );
    }

    // Running the same identity/content through the public derivation helper
    // is the replay-stability contract used by both identity collectors.
    let stable = qss_exporter::domain::identity::derive_observation_id(
        "test-switch",
        "qss_lldp",
        "topology",
        "snapshot",
        "9|aa:bb:cc:dd:ee:ff|1",
        "Uplink|U7-Pro|192.168.1.20",
    );
    assert_eq!(
        stable,
        qss_exporter::domain::identity::derive_observation_id(
            "test-switch",
            "qss_lldp",
            "topology",
            "snapshot",
            "9|aa:bb:cc:dd:ee:ff|1",
            "Uplink|U7-Pro|192.168.1.20",
        )
    );

    runtime
        .fixture
        .with_payload("lldp_neighbors", b"[]".to_vec());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut disappeared = false;
    while tokio::time::Instant::now() < deadline {
        for path in common::sealed_files(&runtime.obs_dir) {
            let lines = parse_lines(&path);
            if lines.iter().any(|line| {
                line.get("event").and_then(|v| v.as_str()) == Some("lldp_neighbor_disappeared")
            }) {
                disappeared = true;
                break;
            }
        }
        if disappeared {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(disappeared, "LLDP disappearance event was not sealed");

    runtime.handle.shutdown();
    runtime.handle.wait().await;
}
