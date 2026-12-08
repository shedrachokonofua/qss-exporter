//! Persisted per-collector state for transition-event derivation.
//!
//! State is committed only after the corresponding observation snapshot has
//! been durably sealed. A missing or corrupt state file therefore suppresses
//! transition derivation rather than resurrecting phantom events.

use crate::domain::snapshot::SnapshotStatus;
use jiff::Timestamp;
use serde::{Serialize, de::DeserializeOwned};
use std::path::{Path, PathBuf};
use tracing::warn;

/// Previous-cycle state persisted for one collector.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PrevState<T> {
    pub snapshot_id: String,
    #[serde(with = "crate::clock::serde_timestamp")]
    pub completed_at: Timestamp,
    pub status: SnapshotStatus,
    pub data: T,
}

/// Persistent state storage rooted at the runtime's state subdirectory.
pub struct StateStore {
    state_dir: PathBuf,
}

impl StateStore {
    pub fn new(state_dir: PathBuf) -> Self {
        Self { state_dir }
    }

    fn path_for(&self, collector: &str) -> PathBuf {
        self.state_dir.join(format!("{collector}.json"))
    }

    /// Load previous state. Missing and corrupt files are treated as absent.
    pub fn load<T: DeserializeOwned>(&self, collector: &str) -> Option<PrevState<T>> {
        let path = self.path_for(collector);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(
                    "state load: unavailable state file {}: {error}; treating as absent",
                    path.display()
                );
                return None;
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(state) => Some(state),
            Err(error) => {
                warn!(
                    "state load: corrupt state file {}: {error}; treating as absent",
                    path.display()
                );
                None
            }
        }
    }

    /// Persist new state with a temporary file, fsync, atomic rename, and
    /// directory fsync so a crash cannot expose a partially-written state.
    pub fn store<T: Serialize>(
        &self,
        collector: &str,
        state: &PrevState<T>,
    ) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        let path = self.path_for(collector);
        let tmp_path = self.state_dir.join(format!("{collector}.json.tmp"));
        let bytes = serde_json::to_vec(state)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        write_and_sync(&tmp_path, &bytes)?;
        std::fs::rename(&tmp_path, &path)?;
        sync_dir(&self.state_dir)
    }
}

fn write_and_sync(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.sync_all()
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    let file = std::fs::File::open(dir)?;
    rustix::fs::fsync(&file).map_err(std::io::Error::from)
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample(data: BTreeMap<String, String>) -> PrevState<BTreeMap<String, String>> {
        PrevState {
            snapshot_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
            completed_at: Timestamp::now(),
            status: SnapshotStatus::Complete,
            data,
        }
    }

    #[test]
    fn missing_state_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        let store = StateStore::new(directory.path().to_path_buf());
        let loaded: Option<PrevState<BTreeMap<String, String>>> = store.load("lldp");
        assert!(loaded.is_none());
    }

    #[test]
    fn store_load_roundtrip_is_atomic() {
        let directory = tempfile::tempdir().unwrap();
        let store = StateStore::new(directory.path().to_path_buf());
        let mut data = BTreeMap::new();
        data.insert("identity".to_string(), "content".to_string());
        let state = sample(data.clone());
        store.store("lldp", &state).unwrap();
        let loaded: PrevState<BTreeMap<String, String>> = store.load("lldp").unwrap();
        assert_eq!(loaded.snapshot_id, state.snapshot_id);
        assert_eq!(loaded.data, data);
        assert!(!directory.path().join("lldp.json.tmp").exists());
    }

    #[test]
    fn persisted_timestamps_keep_chrono_precision() {
        for (nanos, expected) in [
            (0, "2025-07-12T00:01:23Z"),
            (456_000_000, "2025-07-12T00:01:23.456Z"),
            (456_100_000, "2025-07-12T00:01:23.456100Z"),
            (456_789_123, "2025-07-12T00:01:23.456789123Z"),
        ] {
            let mut state = sample(BTreeMap::new());
            state.completed_at = Timestamp::new(1_752_278_483, nanos).unwrap();
            let json = serde_json::to_value(&state).unwrap();
            assert_eq!(json["completed_at"], expected);
            let decoded: PrevState<BTreeMap<String, String>> =
                serde_json::from_value(json).unwrap();
            assert_eq!(decoded.completed_at, state.completed_at);
        }
    }

    #[test]
    fn corrupt_state_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("lldp.json"), b"not-json").unwrap();
        let store = StateStore::new(directory.path().to_path_buf());
        let loaded: Option<PrevState<BTreeMap<String, String>>> = store.load("lldp");
        assert!(loaded.is_none());
    }
}
