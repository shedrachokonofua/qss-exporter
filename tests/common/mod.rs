//! Shared fixture-backed harness for QSS end-to-end integration tests.
//!
//! The harness deliberately uses the production collector/runtime wiring.  The
//! only test substitution is the `FixtureClient`, so e2e tests remain hermetic
//! and do not need a switch or credentials.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

#[cfg(feature = "fixtures")]
mod enabled {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use prometheus_client::registry::Registry;
    use qss_exporter::api::ApiClient;
    use qss_exporter::api::ApiError;
    use qss_exporter::api::Payload;
    use qss_exporter::api::endpoints::Endpoint;
    use qss_exporter::api::fixtures::FixtureClient;
    use qss_exporter::clock::{Clock, FakeClock};
    use qss_exporter::collectors::build_collectors;
    use qss_exporter::config::{Config, apply_collector_defaults};
    use qss_exporter::outputs::prometheus::{DataAgeRender, SelfMetrics};
    use qss_exporter::outputs::state_store::StateStore;
    use qss_exporter::runtime::{Runtime, RuntimeHandle};

    /// A live runtime and the fixture client that backs it.
    pub struct TestRuntime {
        pub handle: RuntimeHandle,
        pub client: Arc<dyn ApiClient>,
        pub fixture: Arc<FixtureClient>,
        pub state_dir: PathBuf,
        pub obs_dir: PathBuf,
        pub shutdown_timeout: Duration,
        pub clock: Arc<FakeClock>,
        pub _tmp: tempfile::TempDir,
    }

    /// Start a runtime with all collectors at a one-second cadence.
    pub async fn start_runtime() -> TestRuntime {
        start_runtime_with_obs("").await
    }

    /// Start a runtime while overriding fields in the `[observations]` table.
    pub async fn start_runtime_with_obs(obs_overrides: &str) -> TestRuntime {
        let tmp = tempfile::tempdir().expect("temporary test directory");
        let state_dir = tmp.path().join("state");
        let obs_dir = tmp.path().join("observations");
        let config = test_config(&state_dir, &obs_dir, obs_overrides);
        let fixture = Arc::new(FixtureClient::new(fixtures_dir()));
        let client: Arc<dyn ApiClient> = fixture.clone();
        start_with_config(tmp, state_dir, obs_dir, config, client, fixture).await
    }

    /// Start a runtime with observation overrides and a pre-start callback
    /// invoked on the observation directory before the delivery actor starts.
    pub async fn start_runtime_with_obs_and_prep(
        obs_overrides: &str,
        prep: impl FnOnce(&Path),
    ) -> TestRuntime {
        let tmp = tempfile::tempdir().expect("temporary test directory");
        let state_dir = tmp.path().join("state");
        let obs_dir = tmp.path().join("observations");
        std::fs::create_dir_all(&obs_dir).expect("obs dir");
        prep(&obs_dir);
        let config = test_config(&state_dir, &obs_dir, obs_overrides);
        let fixture = Arc::new(FixtureClient::new(fixtures_dir()));
        let client: Arc<dyn ApiClient> = fixture.clone();
        start_with_config(tmp, state_dir, obs_dir, config, client, fixture).await
    }

    /// Start a runtime with a caller-owned fixture client.
    pub async fn start_runtime_with_fixture(fixture: Arc<FixtureClient>) -> TestRuntime {
        let tmp = tempfile::tempdir().expect("temporary test directory");
        let state_dir = tmp.path().join("state");
        let obs_dir = tmp.path().join("observations");
        let config = test_config(&state_dir, &obs_dir, "");
        let client: Arc<dyn ApiClient> = fixture.clone();
        start_with_config(tmp, state_dir, obs_dir, config, client, fixture).await
    }

    /// Start a runtime with a caller-owned API client.
    pub async fn start_runtime_with_client(client: Arc<dyn ApiClient>) -> TestRuntime {
        let tmp = tempfile::tempdir().expect("temporary test directory");
        let state_dir = tmp.path().join("state");
        let obs_dir = tmp.path().join("observations");
        let config = test_config(&state_dir, &obs_dir, "");
        let fixture = Arc::new(FixtureClient::new(fixtures_dir()));
        start_with_config(tmp, state_dir, obs_dir, config, client, fixture).await
    }

    /// Build the common test configuration.
    pub fn test_config(state_dir: &Path, obs_dir: &Path, obs_overrides: &str) -> Config {
        let text = format!(
            r#"
[server]
listen = "127.0.0.1:0"
shutdown_timeout = "3s"

[switch]
instance = "test-switch"
url = "https://127.0.0.1"
username_file = "/dev/null"
password_file = "/dev/null"
tls_insecure = true
request_timeout = "5s"
max_in_flight = 1
min_request_spacing = "0ms"
state_directory = "{state}"

[observations]
enabled = true
directory = "{obs}"
staging_suffix = ".tmp"
sealed_suffix = ".ndjson"
max_records_per_file = 5000
max_open_duration = "2s"
emergency_max_age = "7d"
{obs_overrides}

[collectors.device_info]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.sensor]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.port_stats]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.port_status]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.ddm]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.cable]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.fec]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.lacp]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.lldp]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.mac_fdb]
enabled = true
interval = "1s"
timeout = "5s"
[collectors.syslog]
enabled = false
"#,
            state = state_dir.display(),
            obs = obs_dir.display(),
            obs_overrides = obs_overrides
        );
        let mut config: Config = toml::from_str(&text).expect("test TOML");
        apply_collector_defaults(&mut config);
        config.post_process();
        config
    }

    async fn start_with_config(
        tmp: tempfile::TempDir,
        state_dir: PathBuf,
        obs_dir: PathBuf,
        config: Config,
        client: Arc<dyn ApiClient>,
        fixture: Arc<FixtureClient>,
    ) -> TestRuntime {
        let clock = Arc::new(FakeClock::new(jiff::Timestamp::now()));
        let mut registry = Registry::default();
        let self_metrics = SelfMetrics::new(&mut registry);
        let state = Arc::new(StateStore::new(state_dir.join("state")));
        let mut data_age = DataAgeRender::new(Vec::new());
        let collectors = build_collectors(
            &config,
            client.clone(),
            clock.clone() as Arc<dyn Clock>,
            None,
            state,
            self_metrics.clone(),
            &mut registry,
            &mut data_age,
        );
        registry.register_collector(Box::new(data_age));
        let shutdown_timeout = config.server.shutdown_timeout;
        let handle = Runtime::start(
            config,
            client.clone(),
            clock.clone() as Arc<dyn Clock>,
            collectors,
            registry,
            self_metrics,
        )
        .await
        .expect("runtime start");
        wait_for_ready(handle.local_addr()).await;
        TestRuntime {
            handle,
            client,
            fixture,
            state_dir,
            obs_dir,
            shutdown_timeout,
            clock,
            _tmp: tmp,
        }
    }

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    /// Return the path to the built-in test fixtures directory.
    pub fn fixtures_dir_path() -> PathBuf {
        fixtures_dir()
    }

    /// Poll `/readyz` for at most 5 seconds.
    pub async fn wait_for_ready(addr: std::net::SocketAddr) {
        let url = format!("http://{addr}/readyz");
        for _ in 0..50 {
            if reqwest::get(&url)
                .await
                .is_ok_and(|response| response.status() == reqwest::StatusCode::OK)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("runtime did not become ready: {url}");
    }

    /// Fetch `/metrics` in the same way Prometheus does.
    pub async fn scrape_metrics(addr: std::net::SocketAddr) -> String {
        let url = format!("http://{addr}/metrics");
        reqwest::get(url)
            .await
            .expect("metrics request")
            .error_for_status()
            .expect("metrics status")
            .text()
            .await
            .expect("metrics response body")
    }

    /// Return the currently sealed observation files, sorted by filename.
    pub fn sealed_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .expect("observation directory")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".ndjson"))
            })
            .collect();
        files.sort();
        files
    }

    /// Write a deterministic oversized sealed file into `dir` so the
    /// emergency-bounds actor has a known file to delete.
    ///
    /// The file uses the production filename convention so startup
    /// reconciliation does not quarantine it.
    pub fn preseed_sealed_file(dir: &Path, target_bytes: usize) {
        use std::io::Write;
        let ts = jiff::Timestamp::now().as_millisecond();
        let path = dir.join(format!(
            "preseed-{ts}-00000000000000000000000000-0000.ndjson"
        ));
        let mut f = std::fs::File::create(&path).expect("preseed create");
        let data = r#"{"schema_version":1,"observation_id":"aabbccdd","snapshot_id":"00000000000000000000000000","source_instance":"test-switch","source_type":"qss_exporter","kind":"event","timestamp":"2026-01-01T00:00:00.000Z","valid_from":"2026-01-01T00:00:00.000Z","confidence":"strong","attributes":{}}"#;
        let control = r#"{"schema_version":1,"snapshot_id":"00000000000000000000000000","source_instance":"test-switch","source_type":"qss_exporter","kind":"snapshot_complete","status":"complete","record_count":1,"timestamp":"2026-01-01T00:00:00.000Z"}"#;
        // Trailing whitespace is valid JSON and pads the file to exactly target_bytes.
        let current = data.len() + 1 + control.len() + 1;
        let padding = target_bytes.saturating_sub(current);
        writeln!(f, "{}{}", data, " ".repeat(padding)).expect("preseed data");
        writeln!(f, "{control}").expect("preseed control");
        f.sync_all().expect("preseed sync");
    }

    /// An `ApiClient` wrapper that notifies when a watched endpoint's `get`
    /// is entered.  Used to prove a collector request is mid-flight before
    /// triggering shutdown.
    pub struct SignalClient {
        inner: Arc<dyn ApiClient>,
        watched: &'static str,
        started: Arc<tokio::sync::Notify>,
    }

    impl SignalClient {
        pub fn new(
            inner: Arc<dyn ApiClient>,
            watched: &'static str,
        ) -> (Self, Arc<tokio::sync::Notify>) {
            let started = Arc::new(tokio::sync::Notify::new());
            (
                Self {
                    inner,
                    watched,
                    started: started.clone(),
                },
                started,
            )
        }
    }

    #[async_trait]
    impl ApiClient for SignalClient {
        async fn preflight(&self) -> Result<(), ApiError> {
            self.inner.preflight().await
        }
        async fn get(&self, ep: &'static Endpoint) -> Result<Payload, ApiError> {
            if ep.name == self.watched {
                self.started.notify_one();
            }
            self.inner.get(ep).await
        }
        async fn close(&self) {
            self.inner.close().await
        }
    }
}

#[cfg(feature = "fixtures")]
#[allow(unused_imports)]
pub use enabled::{
    SignalClient, TestRuntime, fixtures_dir_path, preseed_sealed_file, scrape_metrics,
    sealed_files, start_runtime, start_runtime_with_client, start_runtime_with_fixture,
    start_runtime_with_obs, start_runtime_with_obs_and_prep, test_config, wait_for_ready,
};
