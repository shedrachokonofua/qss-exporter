//! A fresh state directory must not synthesize transition events.

#![cfg(feature = "fixtures")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

#[tokio::test]
async fn e2e_fresh_state_has_no_phantom_events() {
    let runtime = common::start_runtime().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut complete = false;
    while tokio::time::Instant::now() < deadline {
        let mut lldp = false;
        let mut fdb = false;
        for path in common::sealed_files(&runtime.obs_dir) {
            let content = std::fs::read_to_string(path).expect("sealed file");
            lldp |= content.contains(r#""collector":"lldp""#)
                && content.contains(r#""status":"complete""#);
            fdb |= content.contains(r#""collector":"mac_fdb""#)
                && content.contains(r#""status":"complete""#);
        }
        complete = lldp && fdb;
        if complete {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(complete, "complete LLDP/FDB snapshots were not sealed");

    let transition_events = [
        "lldp_neighbor_appeared",
        "lldp_neighbor_changed",
        "lldp_neighbor_disappeared",
        "fdb_entry_appeared",
        "fdb_entry_moved",
        "fdb_entry_disappeared",
        "device_identity_changed",
    ];
    for path in common::sealed_files(&runtime.obs_dir) {
        let content = std::fs::read_to_string(&path).expect("sealed file");
        for event in transition_events {
            assert!(
                !content.contains(event),
                "phantom {event} in fresh-state file {}",
                path.display()
            );
        }
    }

    runtime.handle.shutdown();
    runtime.handle.wait().await;
}
