//! JWT session management.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::api::ApiError;
use crate::error::ErrorClass;

/// Hooks for session-related self-metrics.
pub trait SessionMetrics: Send + Sync + 'static {
    /// Record a login attempt with its outcome class.
    fn record_login(&self, result: ErrorClass);
    /// Increment the relogin counter.
    fn record_relogin(&self);
    /// Set the session_logged_in gauge (0 or 1).
    fn set_logged_in(&self, logged_in: bool);
}

/// No-op metrics handle for tests and early phases.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoOpSessionMetrics;

impl SessionMetrics for NoOpSessionMetrics {
    fn record_login(&self, _result: ErrorClass) {}
    fn record_relogin(&self) {}
    fn set_logged_in(&self, _logged_in: bool) {}
}

const LOGIN_PATH: &str = "/api/v2/users/login";
const EXIT_PATH: &str = "/api/v2/users/exit";

/// Manages the JWT bearer token and login/logout lifecycle.
pub struct SessionManager {
    username: Arc<str>,
    encoded_password: Arc<str>,
    base_url: Arc<str>,
    token: tokio::sync::RwLock<Option<Arc<str>>>,
    login_gate: tokio::sync::Mutex<()>,
    metrics: Arc<dyn SessionMetrics>,
    exit_timeout: Duration,
}

impl SessionManager {
    pub fn new(
        username: Arc<str>,
        password: Arc<str>,
        base_url: Arc<str>,
        metrics: Arc<dyn SessionMetrics>,
    ) -> Self {
        Self {
            username,
            encoded_password: Arc::from(SessionManager::encode_password(password.as_ref())),
            base_url,
            token: tokio::sync::RwLock::new(None),
            login_gate: tokio::sync::Mutex::new(()),
            metrics,
            exit_timeout: Duration::from_secs(2),
        }
    }

    /// Encode the plain password with standard base64 and padding.
    pub fn encode_password(plain: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(plain)
    }

    /// Perform a fresh login and store the returned token.
    pub async fn login(&self, client: &reqwest::Client) -> Result<(), ApiError> {
        let result = self.inner_login(client).await;
        match result {
            Ok(token) => {
                *self.token.write().await = Some(Arc::from(token));
                self.metrics.record_login(ErrorClass::Ok);
                self.metrics.set_logged_in(true);
                debug!("QSS session established");
                Ok(())
            }
            Err(e) => {
                self.metrics.record_login(e.class());
                Err(e)
            }
        }
    }

    async fn inner_login(&self, client: &reqwest::Client) -> Result<String, ApiError> {
        let url = format!("{}{}", self.base_url, LOGIN_PATH);

        #[derive(Serialize)]
        struct Body<'a> {
            username: &'a str,
            password: &'a str,
        }

        let body = Body {
            username: &self.username,
            password: &self.encoded_password,
        };

        let resp = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(map_reqwest_err)?;

        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            let error = if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                ApiError::Auth(format!("HTTP {code}"))
            } else {
                ApiError::HttpStatus(code)
            };
            return Err(error);
        }

        #[derive(Deserialize)]
        struct LoginResponse {
            error_code: i64,
            result: String,
        }

        let text = resp.text().await.map_err(|e| ApiError::Io(e.to_string()))?;
        let parsed: LoginResponse =
            serde_json::from_str(&text).map_err(|e| ApiError::Parse(e.to_string()))?;

        if parsed.error_code != 200 {
            return Err(ApiError::Auth(format!("error_code {}", parsed.error_code)));
        }

        Ok(parsed.result)
    }

    /// Return the current token, logging in once when no session exists.
    ///
    /// This path is used when an authenticated request starts without a token.
    /// It is deliberately separate from [`Self::relogin_once`]: obtaining the
    /// initial token is not a re-login and must not increment relogin metrics.
    pub async fn ensure_token(&self, client: &reqwest::Client) -> Result<Arc<str>, ApiError> {
        let _guard = self.login_gate.lock().await;
        if let Some(token) = self.token.read().await.as_ref() {
            return Ok(Arc::clone(token));
        }

        self.login(client).await?;
        self.token
            .read()
            .await
            .clone()
            .ok_or_else(|| ApiError::Internal("token missing after successful login".to_string()))
    }

    /// Re-login if the current token is still the one we saw. Returns the current token.
    pub async fn relogin_once(
        &self,
        client: &reqwest::Client,
        seen: &Arc<str>,
    ) -> Result<Arc<str>, ApiError> {
        let _guard = self.login_gate.lock().await;
        {
            let current = self.token.read().await;
            if let Some(token) = current.as_ref()
                && token.as_ref() != seen.as_ref()
            {
                return Ok(Arc::clone(token));
            }
        }

        self.metrics.record_relogin();
        self.login(client).await?;
        self.token
            .read()
            .await
            .clone()
            .ok_or_else(|| ApiError::Internal("token missing after successful login".to_string()))
    }

    /// Return the current token, if any.
    pub async fn token(&self) -> Option<Arc<str>> {
        self.token.read().await.clone()
    }

    /// Notify the switch that the session is ending. Best-effort.
    pub async fn exit(&self, client: &reqwest::Client) {
        let url = format!("{}{}", self.base_url, EXIT_PATH);
        let token = self.token.read().await.clone();
        let result = tokio::time::timeout(self.exit_timeout, async {
            if let Some(t) = token {
                let resp = client
                    .post(&url)
                    .bearer_auth(t.as_ref())
                    .send()
                    .await
                    .map_err(map_reqwest_err)?;
                let status = resp.status();
                if !status.is_success() {
                    return Err(ApiError::HttpStatus(status.as_u16()));
                }
                Ok(())
            } else {
                Ok(())
            }
        })
        .await;

        *self.token.write().await = None;
        self.metrics.set_logged_in(false);

        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                warn!(
                    error_class = error.class().as_str(),
                    detail = %sanitize_error(&error),
                    "users/exit request failed"
                );
            }
            Err(_) => {
                warn!("users/exit timed out");
            }
        }
    }
    /// Notify the switch that the session is ending and return any transport
    /// or HTTP failure to callers that need to verify logout.
    pub async fn exit_checked(&self, client: &reqwest::Client) -> Result<(), ApiError> {
        let url = format!("{}{}", self.base_url, EXIT_PATH);
        let token = self.token.read().await.clone();
        let Some(token) = token else {
            *self.token.write().await = None;
            self.metrics.set_logged_in(false);
            return Err(ApiError::Auth("no session token".into()));
        };
        let result = tokio::time::timeout(self.exit_timeout, async {
            let resp = client
                .post(&url)
                .bearer_auth(token.as_ref())
                .send()
                .await
                .map_err(map_reqwest_err)?;
            let status = resp.status();
            if !status.is_success() {
                return Err(
                    if status == reqwest::StatusCode::UNAUTHORIZED
                        || status == reqwest::StatusCode::FORBIDDEN
                    {
                        ApiError::Auth(format!("HTTP {}", status.as_u16()))
                    } else {
                        ApiError::HttpStatus(status.as_u16())
                    },
                );
            }
            Ok(())
        })
        .await;

        *self.token.write().await = None;
        self.metrics.set_logged_in(false);

        match result {
            Ok(result) => result,
            Err(_) => Err(ApiError::Timeout),
        }
    }
}

fn map_reqwest_err(e: reqwest::Error) -> ApiError {
    if e.is_timeout() {
        ApiError::Timeout
    } else if e.is_connect() {
        ApiError::Connect(sanitize_error(&e))
    } else {
        ApiError::Io(sanitize_error(&e))
    }
}

fn sanitize_error(e: &dyn std::fmt::Display) -> String {
    e.to_string()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::post;
    use tokio::net::TcpListener;
    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    #[derive(Clone)]
    struct CaptureMakeWriter(Arc<Mutex<Vec<u8>>>);

    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl<'a> MakeWriter<'a> for CaptureMakeWriter {
        type Writer = CaptureWriter;

        fn make_writer(&'a self) -> Self::Writer {
            CaptureWriter(Arc::clone(&self.0))
        }
    }

    impl Write for CaptureWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut output = match self.0.lock() {
                Ok(output) => output,
                Err(poisoned) => poisoned.into_inner(),
            };
            output.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    async fn spawn_login_server(status: StatusCode) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(LOGIN_PATH, post(move || async move { status }));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), server)
    }

    async fn spawn_exit_server(status: StatusCode) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(EXIT_PATH, post(move || async move { status }));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), server)
    }

    fn session(base_url: impl Into<Arc<str>>) -> SessionManager {
        SessionManager::new(
            Arc::from("admin"),
            Arc::from("secret"),
            base_url.into(),
            Arc::new(NoOpSessionMetrics),
        )
    }

    #[test]
    fn password_encoded_with_padding() {
        assert_eq!(SessionManager::encode_password("admin"), "YWRtaW4=");
    }

    #[tokio::test]
    async fn login_http_500_is_http_status() {
        let (base_url, server) = spawn_login_server(StatusCode::INTERNAL_SERVER_ERROR).await;
        let result = session(base_url).login(&reqwest::Client::new()).await;
        server.abort();

        let error = result.unwrap_err();
        assert_eq!(error.class(), ErrorClass::HttpStatus);
        assert!(matches!(error, ApiError::HttpStatus(500)));
    }

    #[tokio::test]
    async fn login_http_401_is_auth() {
        let (base_url, server) = spawn_login_server(StatusCode::UNAUTHORIZED).await;
        let result = session(base_url).login(&reqwest::Client::new()).await;
        server.abort();

        let error = result.unwrap_err();
        assert_eq!(error.class(), ErrorClass::Auth);
        assert!(matches!(error, ApiError::Auth(_)));
    }

    #[tokio::test]
    async fn exit_http_500_logs_warning() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(CaptureMakeWriter(Arc::clone(&output)))
            .finish();
        let _default = tracing::subscriber::set_default(subscriber);

        let (base_url, server) = spawn_exit_server(StatusCode::INTERNAL_SERVER_ERROR).await;
        let session = session(base_url);
        *session.token.write().await = Some(Arc::from("opaque-token"));
        session.exit(&reqwest::Client::new()).await;
        server.abort();

        assert!(session.token().await.is_none());
        let logs = match output.lock() {
            Ok(logs) => logs.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        let logs = String::from_utf8(logs).unwrap();
        assert!(logs.contains("users/exit request failed"));
        assert!(logs.contains("error_class=\"http_status\""));
    }

    #[tokio::test]
    async fn exit_logs_warning_on_send_failure() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(CaptureMakeWriter(Arc::clone(&output)))
            .finish();
        let _default = tracing::subscriber::set_default(subscriber);

        let session = session("http://%");
        *session.token.write().await = Some(Arc::from("opaque-token"));
        session.exit(&reqwest::Client::new()).await;

        assert!(session.token().await.is_none());
        let logs = match output.lock() {
            Ok(logs) => logs.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        let logs = String::from_utf8(logs).unwrap();
        assert!(logs.contains("users/exit request failed"));
        assert!(logs.contains("error_class"));
    }
}
