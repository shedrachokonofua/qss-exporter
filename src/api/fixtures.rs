//! Fixture-backed API client for unit and integration testing.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use jiff::Timestamp;

use crate::api::endpoints::Endpoint;
use crate::api::{ApiClient, ApiError, Payload};

/// Fixture client that yields static payloads from directory files or test overrides.
pub struct FixtureClient {
    root: PathBuf,
    payloads: Mutex<HashMap<String, Vec<u8>>>,
    errors: Mutex<HashMap<String, ApiError>>,
    delays: Mutex<HashMap<String, Duration>>,
}

impl FixtureClient {
    /// Creates a new `FixtureClient` pointing to a directory.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            payloads: Mutex::new(HashMap::new()),
            errors: Mutex::new(HashMap::new()),
            delays: Mutex::new(HashMap::new()),
        }
    }

    /// Override the payload returned for a specific endpoint name.
    pub fn with_payload(&self, name: &str, bytes: Vec<u8>) {
        let mut p = self.payloads.lock().unwrap_or_else(|err| err.into_inner());
        p.insert(name.to_string(), bytes);
    }

    /// Inject an error for a specific endpoint name.
    pub fn with_error(&self, name: &str, error: ApiError) {
        let mut e = self.errors.lock().unwrap_or_else(|err| err.into_inner());
        e.insert(name.to_string(), error);
    }

    /// Inject a delay before answering for a specific endpoint name.
    pub fn with_delay(&self, name: &str, delay: Duration) {
        let mut d = self.delays.lock().unwrap_or_else(|err| err.into_inner());
        d.insert(name.to_string(), delay);
    }

    /// Reset all overrides.
    pub fn reset(&self) {
        self.payloads
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.errors
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.delays
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
    }
}

#[async_trait]
impl ApiClient for FixtureClient {
    async fn preflight(&self) -> Result<(), ApiError> {
        Ok(())
    }

    async fn get(&self, ep: &'static Endpoint) -> Result<Payload, ApiError> {
        let started_at = Timestamp::now();
        let start = Instant::now();

        // 1. Apply optional delay.
        let delay = {
            let d = self.delays.lock().unwrap_or_else(|err| err.into_inner());
            d.get(ep.name).copied()
        };
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }

        // 2. Check error injection.
        let error = {
            let e = self.errors.lock().unwrap_or_else(|err| err.into_inner());
            e.get(ep.name).cloned()
        };
        if let Some(err) = error {
            return Err(err);
        }

        // 3. Check payload override.
        let payload_override = {
            let p = self.payloads.lock().unwrap_or_else(|err| err.into_inner());
            p.get(ep.name).cloned()
        };

        let bytes = if let Some(p) = payload_override {
            p
        } else {
            let path = self.root.join(format!("{}.json", ep.name));
            tokio::fs::read(&path)
                .await
                .map_err(|_| ApiError::Connect("fixture not found".to_string()))?
        };

        if bytes.len() > ep.max_bytes {
            return Err(ApiError::TooLarge);
        }

        Ok(Payload {
            bytes,
            endpoint: ep.name,
            started_at,
            duration: start.elapsed(),
        })
    }

    async fn close(&self) {
        // no-op
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::api::endpoints;
    use tempfile::TempDir;

    #[tokio::test]
    async fn fixture_client_loads_file() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("about.json");
        tokio::fs::write(&path, br#"{"ApiVersion":"v2"}"#)
            .await
            .expect("write fixture");

        let client = FixtureClient::new(dir.path().to_path_buf());
        let payload = client.get(endpoints::ABOUT).await.expect("get fixture");
        assert_eq!(payload.bytes, br#"{"ApiVersion":"v2"}"#);
    }

    #[tokio::test]
    async fn fixture_client_override_payload() {
        let dir = TempDir::new().expect("temp dir");
        let client = FixtureClient::new(dir.path().to_path_buf());
        client.with_payload("about", b"overridden".to_vec());
        let payload = client.get(endpoints::ABOUT).await.expect("get fixture");
        assert_eq!(payload.bytes, b"overridden");
    }

    #[tokio::test]
    async fn fixture_client_override_error() {
        let dir = TempDir::new().expect("temp dir");
        let client = FixtureClient::new(dir.path().to_path_buf());
        client.with_error("about", ApiError::HttpStatus(500));
        let err = client
            .get(endpoints::ABOUT)
            .await
            .expect_err("expected error");
        assert!(matches!(err, ApiError::HttpStatus(500)));
    }

    #[tokio::test]
    async fn fixture_client_missing_file() {
        let dir = TempDir::new().expect("temp dir");
        let client = FixtureClient::new(dir.path().to_path_buf());
        let err = client
            .get(endpoints::ABOUT)
            .await
            .expect_err("expected error");
        assert!(matches!(err, ApiError::Connect(_)));
    }
}
