//! API client abstraction.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::time::Duration;

pub mod client;
pub mod endpoints;
#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures;
pub mod session;

pub use endpoints::Endpoint;

use crate::error::ErrorClass;

/// A successfully fetched response, with metadata.
#[derive(Debug, Clone)]
pub struct Payload {
    pub bytes: Vec<u8>,
    pub endpoint: &'static str,
    pub started_at: DateTime<Utc>,
    pub duration: Duration,
}

/// Errors that can occur when talking to the switch API.
#[derive(Debug, thiserror::Error, Clone)]
pub enum ApiError {
    #[error("request timed out")]
    Timeout,
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("HTTP error: {0}")]
    HttpStatus(u16),
    #[error("API envelope error: {code}")]
    ApiEnvelope { code: i64 },
    #[error("response too large")]
    TooLarge,
    #[error("unsupported API version: {0}")]
    VersionUnsupported(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl ApiError {
    pub fn class(&self) -> ErrorClass {
        match self {
            ApiError::Timeout => ErrorClass::Timeout,
            ApiError::Connect(_) => ErrorClass::Connect,
            ApiError::Auth(_) => ErrorClass::Auth,
            ApiError::HttpStatus(_) => ErrorClass::HttpStatus,
            ApiError::ApiEnvelope { .. } => ErrorClass::ApiError,
            ApiError::TooLarge => ErrorClass::TooLarge,
            ApiError::VersionUnsupported(_) => ErrorClass::VersionUnsupported,
            ApiError::Io(_) => ErrorClass::Io,
            ApiError::Parse(_) => ErrorClass::Parse,
            ApiError::Internal(_) => ErrorClass::Internal,
        }
    }
}

/// Async trait implemented by the production HTTP client and the fixture client.
#[async_trait]
pub trait ApiClient: Send + Sync + 'static {
    /// Version detection + login. FixtureClient returns `Ok(())`.
    async fn preflight(&self) -> Result<(), ApiError>;
    /// Fetch a single endpoint.
    async fn get(&self, ep: &'static Endpoint) -> Result<Payload, ApiError>;
    /// Best-effort `users/exit` (2 s timeout). FixtureClient is a no-op.
    async fn close(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_classes_match() {
        assert_eq!(ApiError::Timeout.class().as_str(), "timeout");
        assert_eq!(ApiError::HttpStatus(500).class().as_str(), "http_status");
        assert_eq!(
            ApiError::ApiEnvelope { code: 123 }.class().as_str(),
            "api_error"
        );
    }
}
