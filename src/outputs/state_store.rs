//! Persistent collector state primitives.

use serde::{Serialize, de::DeserializeOwned};
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum StateStoreError {
    #[error("state store I/O error: {0}")]
    Io(String),
    #[error("state store serialization error: {0}")]
    Parse(String),
}

#[derive(Debug, Clone)]
pub struct StateStore {
    directory: PathBuf,
}

impl StateStore {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn load<T: DeserializeOwned>(&self, collector: &str) -> Result<Option<T>, StateStoreError> {
        let path = self.directory.join(format!("{collector}.json"));
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| StateStoreError::Parse(error.to_string())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(StateStoreError::Io(error.to_string())),
        }
    }

    pub fn store<T: Serialize>(&self, collector: &str, state: &T) -> Result<(), StateStoreError> {
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| StateStoreError::Io(error.to_string()))?;
        let bytes =
            serde_json::to_vec(state).map_err(|error| StateStoreError::Parse(error.to_string()))?;
        std::fs::write(self.directory.join(format!("{collector}.json")), bytes)
            .map_err(|error| StateStoreError::Io(error.to_string()))
    }
}
