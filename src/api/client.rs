//! Production HTTP client for the QSS REST API.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use reqwest::redirect::Policy;
use reqwest::{Certificate, Client, ClientBuilder};
use serde::Deserialize;
use tokio::sync::{Mutex, Semaphore};
use tracing::{trace, warn};

use crate::api::endpoints::Endpoint;
use crate::api::session::{SessionManager, SessionMetrics};
use crate::api::{ApiClient, ApiError, Payload};
use crate::config::{Credentials, SwitchConfig};
use crate::error::ErrorClass;

/// Hooks for API request self-metrics.
pub trait RequestMetrics: Send + Sync + 'static {
    /// Record a completed request with its endpoint name, error class, and duration.
    fn record_request(&self, endpoint: &'static str, result: ErrorClass, duration: Duration);
    /// Increment the in-flight request counter.
    fn inc_inflight(&self);
    /// Decrement the in-flight request counter.
    fn dec_inflight(&self);
}

/// No-op metrics handle for tests and early phases.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoOpRequestMetrics;

impl RequestMetrics for NoOpRequestMetrics {
    fn record_request(&self, _endpoint: &'static str, _result: ErrorClass, _duration: Duration) {}
    fn inc_inflight(&self) {}
    fn dec_inflight(&self) {}
}

/// RAII guard that increments the in-flight counter on creation and decrements on drop.
struct InflightGuard {
    metrics: Arc<dyn RequestMetrics>,
}

impl InflightGuard {
    fn new(metrics: Arc<dyn RequestMetrics>) -> Self {
        metrics.inc_inflight();
        Self { metrics }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.metrics.dec_inflight();
    }
}

const AUTH_BODY_CODES: &[i64] = &[401];

/// Production API client.
pub struct ProductionClient {
    client: Client,
    base_url: Arc<str>,
    session: SessionManager,
    semaphore: Semaphore,
    spacing_gate: Mutex<Instant>,
    request_metrics: Arc<dyn RequestMetrics>,
    min_request_spacing: Duration,
}

/// Trim trailing `/` so concatenation with the leading-slash endpoint paths yields exactly one separator.
fn normalize_base_url(url: &str) -> String {
    url.trim_end_matches('/').to_string()
}

impl ProductionClient {
    /// Build a new production client from validated switch config and credentials.
    pub fn new(
        config: &SwitchConfig,
        credentials: &Credentials,
        request_metrics: Arc<dyn RequestMetrics>,
        session_metrics: Arc<dyn SessionMetrics>,
    ) -> Result<Self, ApiError> {
        let base_url = normalize_base_url(&config.url);
        let base_url: Arc<str> = Arc::from(base_url);

        let mut builder = ClientBuilder::new()
            .timeout(config.request_timeout)
            .redirect(Policy::none())
            .http1_only();

        if config.url.starts_with("https://") {
            if config.tls_insecure {
                warn!("tls_insecure = true: accepting any TLS certificate (accepted risk)");
                builder = builder.danger_accept_invalid_certs(true);
            } else if !config.tls_ca_file.as_os_str().is_empty() {
                let pem =
                    std::fs::read(&config.tls_ca_file).map_err(|e| ApiError::Io(e.to_string()))?;
                let cert = Certificate::from_pem(&pem).map_err(|e| ApiError::Io(e.to_string()))?;
                builder = builder
                    .add_root_certificate(cert)
                    .tls_built_in_root_certs(false);
            }
        }

        let client = builder.build().map_err(|e| ApiError::Io(e.to_string()))?;
        let session = SessionManager::new(
            Arc::from(credentials.username.as_str()),
            Arc::from(credentials.password.as_str()),
            Arc::clone(&base_url),
            session_metrics,
        );

        Ok(Self {
            client,
            base_url,
            session,
            semaphore: Semaphore::new(config.max_in_flight),
            spacing_gate: Mutex::new(Instant::now()),
            request_metrics,
            min_request_spacing: config.min_request_spacing,
        })
    }

    async fn do_get(
        &self,
        ep: &'static Endpoint,
        token: Option<Arc<str>>,
    ) -> Result<Payload, ApiError> {
        let started_at = Utc::now();
        let start = Instant::now();

        let result = self.inner_do_get(ep, token).await;
        let duration = start.elapsed();

        match &result {
            Ok(payload) => {
                self.request_metrics
                    .record_request(ep.name, ErrorClass::Ok, duration);
                trace!(
                    endpoint = ep.name,
                    body_snippet = %self.trace_body(&payload.bytes),
                    "API response"
                );
            }
            Err(e) => {
                self.request_metrics
                    .record_request(ep.name, e.class(), duration);
            }
        }

        result.map(|mut payload| {
            payload.duration = duration;
            payload.started_at = started_at;
            payload
        })
    }

    async fn inner_do_get(
        &self,
        ep: &'static Endpoint,
        token: Option<Arc<str>>,
    ) -> Result<Payload, ApiError> {
        let url = format!("{}{}", self.base_url, ep.path);
        let mut req = self.client.get(&url);
        if ep.auth
            && let Some(t) = token
        {
            req = req.bearer_auth(t.as_ref());
        }

        let mut resp = req.send().await.map_err(map_reqwest_err)?;
        let status = resp.status();

        let mut body = Vec::with_capacity(8192);
        loop {
            let chunk = resp.chunk().await.map_err(|e| {
                if e.is_timeout() {
                    ApiError::Timeout
                } else {
                    map_reqwest_err(e)
                }
            })?;
            let Some(chunk) = chunk else { break };
            if body.len() + chunk.len() > ep.max_bytes {
                // Drain remaining bytes to close the connection cleanly.
                while resp.chunk().await.map_err(map_reqwest_err)?.is_some() {}
                return Err(ApiError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }

        // Auth peek: 2xx with small body and an envelope auth code.
        if status.is_success()
            && body.len() <= 4096
            && let Ok(peek) = serde_json::from_slice::<Peek>(&body)
            && AUTH_BODY_CODES.contains(&peek.error_code)
        {
            return Err(ApiError::Auth(format!(
                "body error_code {}",
                peek.error_code
            )));
        }

        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(ApiError::Auth(format!("HTTP {}", status.as_u16())));
        }

        if !status.is_success() {
            return Err(ApiError::HttpStatus(status.as_u16()));
        }

        Ok(Payload {
            bytes: body,
            endpoint: ep.name,
            started_at: Utc::now(),
            duration: Duration::ZERO,
        })
    }

    /// Sanitized body snippet for trace logging.
    fn trace_body(&self, bytes: &[u8]) -> String {
        let limit = 512usize.min(bytes.len());
        String::from_utf8_lossy(&bytes[..limit]).replace('\n', "\\n")
    }

    /// Perform one explicit login for the preflight check command.
    pub async fn login(&self) -> Result<(), ApiError> {
        self.session.login(&self.client).await
    }

    /// Notify the switch that the session is ending and return any failure.
    pub async fn exit_for_check(&self) -> Result<(), ApiError> {
        self.session.exit_checked(&self.client).await
    }
}

#[async_trait::async_trait]
impl ApiClient for ProductionClient {
    async fn preflight(&self) -> Result<(), ApiError> {
        use crate::api::endpoints::ABOUT;

        let payload = self.do_get(ABOUT, None).await?;
        // The device wraps the payload in {error_code, error_message, result}.
        // Accept both the enveloped form and a bare object so the startup gate
        // matches the envelope-tolerant collector parse path.
        let value: serde_json::Value =
            serde_json::from_slice(&payload.bytes).map_err(|e| ApiError::Parse(e.to_string()))?;
        let body = value.get("result").unwrap_or(&value);
        let api_version = body
            .get("ApiVersion")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| ApiError::Parse("about: missing ApiVersion".to_string()))?
            .to_string();
        struct About {
            api_version: String,
        }
        let about = About { api_version };
        if about.api_version != "v2" {
            return Err(ApiError::VersionUnsupported(about.api_version));
        }
        self.session.login(&self.client).await
    }

    async fn get(&self, ep: &'static Endpoint) -> Result<Payload, ApiError> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| ApiError::Internal("semaphore closed".to_string()))?;
        let _inflight = InflightGuard::new(Arc::clone(&self.request_metrics));

        let mut token = if ep.auth {
            self.session.token().await
        } else {
            None
        };

        // Ensure we have a token before sending a request to an authenticated endpoint.
        if ep.auth && token.is_none() {
            token = Some(self.session.ensure_token(&self.client).await?);
        }

        let mut attempts = 0;
        loop {
            // Pass the spacing gate before every request attempt.
            {
                let mut next = self.spacing_gate.lock().await;
                let now = Instant::now();
                if *next > now {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(*next)).await;
                }
                *next = Instant::now() + self.min_request_spacing;
            }

            attempts += 1;
            match self.do_get(ep, token.clone()).await {
                Ok(payload) => {
                    return Ok(payload);
                }
                Err(ApiError::Auth(_)) if attempts == 1 => {
                    let seen = token.clone().unwrap_or_else(|| Arc::from(""));
                    token = Some(self.session.relogin_once(&self.client, &seen).await?);
                }
                Err(e) => {
                    return Err(e);
                }
            }
        }
    }

    async fn close(&self) {
        self.session.exit(&self.client).await;
    }
}

#[derive(Deserialize)]
struct Peek {
    error_code: i64,
}

fn map_reqwest_err(e: reqwest::Error) -> ApiError {
    if e.is_timeout() {
        ApiError::Timeout
    } else if e.is_connect() {
        ApiError::Connect(e.to_string())
    } else {
        ApiError::Io(e.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn auth_body_codes_contains_401() {
        assert!(AUTH_BODY_CODES.contains(&401));
    }
}
