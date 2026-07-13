//! Emergency observation bounds delete old sealed files and emit a gap event.

#![cfg(feature = "fixtures")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

/// Pre-seed the observation directory with an oversized sealed file, then
/// start the runtime with a bound smaller than the preseed.  The actor
/// deletes the preseed on its first emergency pass; the next cycle produces
/// a normal-sized sealed file containing the gap event.
#[tokio::test]
async fn e2e_emergency_deletion_and_gap_record() {
    // Pre-seed with a 2 MiB sealed file — well above the 1 MiB bound.
    // The callback runs on the real obs_dir before the delivery actor starts.
    let runtime =
        common::start_runtime_with_obs_and_prep("emergency_max_bytes = 1048576", |obs_dir| {
            common::preseed_sealed_file(obs_dir, 2 * 1024 * 1024);
            assert_eq!(
                common::sealed_files(obs_dir).len(),
                1,
                "preseed file missing before start"
            );
        })
        .await;
    let addr = runtime.handle.local_addr();
    let obs_dir = &runtime.obs_dir;

    // Step 1: the preseed exceeds the bound, so the data-loss metric must
    // appear once the actor runs its emergency pass.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut data_loss = false;
    while tokio::time::Instant::now() < deadline {
        let metrics = common::scrape_metrics(addr).await;
        data_loss = metrics
            .lines()
            .find(|line| line.starts_with("qss_exporter_observation_data_loss_records_total"))
            .and_then(|line| line.split_whitespace().last())
            .and_then(|value| value.parse::<f64>().ok())
            .is_some_and(|value| value > 0.0);
        if data_loss {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(data_loss, "emergency data-loss metric did not increase");

    // Step 2: the preseed must have been deleted.
    let sealed = common::sealed_files(obs_dir);
    for path in &sealed {
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(
            !name.starts_with("preseed-"),
            "preseed file was not deleted: {name}"
        );
    }

    // Step 3: the next surviving sealed file must contain the gap event.
    // Normal fixture snapshots are small (well under 1 MiB), so they survive
    // the bound and the gap event persists.
    let gap_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut gap_seen = false;
    while tokio::time::Instant::now() < gap_deadline {
        for path in common::sealed_files(obs_dir) {
            let content = std::fs::read_to_string(&path).expect("sealed file");
            if content.contains("observation_delivery_gap") {
                gap_seen = true;
                break;
            }
        }
        if gap_seen {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        gap_seen,
        "surviving sealed file did not contain a gap event"
    );

    runtime.handle.shutdown();
    runtime.handle.wait().await;
}
