//! Runtime supervisor and startup-gate execution.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tracing::{error, info, warn};

use crate::api::ApiClient;
use crate::api::endpoints::SYSTEM_INFO;
use crate::clock::Clock;
use crate::collectors::{Collector, CollectorCtx, ObservationPolicy};
use crate::config::Config;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::error::ErrorClass;
use crate::outputs::http::{HttpState, run_server};
use crate::outputs::observations::DeliveryHandle;
use crate::outputs::prometheus::SelfMetrics;
use crate::outputs::state_store::StateStore;

fn set_dir_private(dir: &std::path::Path) -> Result<(), RuntimeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| RuntimeError::Io(format!("set {} mode 0700: {e}", dir.display())))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("another qss-exporter instance holds the lock")]
    LockConflict,
    #[error("I/O error: {0}")]
    Io(String),
    #[error("HTTP listener bind failed: {0}")]
    HttpBindFailed(String),
    #[error("remote startup gate failed: {0}")]
    RemoteGate(String),
    #[error("internal runtime error: {0}")]
    Internal(String),
}

impl RuntimeError {
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::LockConflict | Self::Internal(_) => ErrorClass::Internal,
            Self::Io(_) | Self::HttpBindFailed(_) => ErrorClass::Io,
            Self::RemoteGate(_) => ErrorClass::Connect,
        }
    }
}

pub struct RuntimeHandle {
    pub local_addr: SocketAddr,
    pub shutdown_tx: watch::Sender<bool>,
    pub supervisor: JoinHandle<()>,
    pub _lock: Option<File>,
}

impl RuntimeHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub async fn wait(self) {
        let _ = self.supervisor.await;
    }
}

pub struct Runtime;

impl Runtime {
    /// Run all startup gates and spawn the HTTP/scheduler tasks after the
    /// remote authenticated system-info read succeeds.
    pub async fn start(
        config: Config,
        client: Arc<dyn ApiClient>,
        clock: Arc<dyn Clock>,
        collectors: Vec<Arc<dyn Collector>>,
        registry: prometheus_client::registry::Registry,
        self_metrics: SelfMetrics,
    ) -> Result<RuntimeHandle, RuntimeError> {
        let state_dir = config.switch.state_directory.clone();

        // Gate 2: private state directory and state/ subdirectory.
        fs::create_dir_all(&state_dir).map_err(|e| RuntimeError::Io(e.to_string()))?;
        set_dir_private(&state_dir)?;
        let state_subdir = state_dir.join("state");
        fs::create_dir_all(&state_subdir).map_err(|e| RuntimeError::Io(e.to_string()))?;
        set_dir_private(&state_subdir)?;

        // Gate 3: non-blocking process lock before observation/network side effects.
        let lock_path = state_dir.join("lock");
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| RuntimeError::Io(e.to_string()))?;
        #[cfg(unix)]
        let lock_handle = {
            rustix::fs::flock(
                &lock_file,
                rustix::fs::FlockOperation::NonBlockingLockExclusive,
            )
            .map_err(|_| RuntimeError::LockConflict)?;
            Some(lock_file)
        };
        #[cfg(not(unix))]
        let lock_handle = {
            let _ = lock_file;
            None
        };

        let (delivery_tx, delivery_rx) = tokio::sync::mpsc::channel(16);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // Gate 5: observation probe/recovery and delivery actor.
        let (delivery_actor, delivery_handle) = if config.observations.enabled {
            let directory = config.observations.directory.clone();
            fs::create_dir_all(&directory).map_err(|e| RuntimeError::Io(e.to_string()))?;
            set_dir_private(&directory)?;
            let probe =
                directory.join(format!("write-probe{}", config.observations.staging_suffix));
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&probe)
                .map_err(|e| RuntimeError::Io(format!("observation probe: {e}")))?;
            file.sync_all()
                .map_err(|e| RuntimeError::Io(e.to_string()))?;
            drop(file);
            fs::remove_file(&probe).map_err(|e| RuntimeError::Io(e.to_string()))?;

            let quarantine = directory.join("quarantine");
            fs::create_dir_all(&quarantine).map_err(|e| RuntimeError::Io(e.to_string()))?;
            set_dir_private(&quarantine)?;
            if let Ok(mut entries) = tokio::fs::read_dir(&directory).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    let staging =
                        path.is_file()
                            && path.file_name().and_then(|name| name.to_str()).is_some_and(
                                |name| name.ends_with(&config.observations.staging_suffix),
                            );
                    if staging {
                        let target = quarantine.join(entry.file_name());
                        if tokio::fs::rename(&path, &target).await.is_ok() {
                            self_metrics.observation_staging_quarantined.inc();
                        } else {
                            warn!(path = %path.display(), "failed to quarantine staging file");
                        }
                    }
                }
            }

            let actor_metrics = self_metrics.clone();
            let staging_suffix = config.observations.staging_suffix.clone();
            let sealed_suffix = config.observations.sealed_suffix.clone();
            let max_bytes = config.observations.emergency_max_bytes;
            let max_age = config.observations.emergency_max_age;
            let max_records = config.observations.max_records_per_file;
            let actor = tokio::spawn(async move {
                crate::outputs::delivery_files::run_delivery_actor(
                    delivery_rx,
                    directory,
                    staging_suffix,
                    sealed_suffix,
                    actor_metrics,
                    max_bytes,
                    max_age,
                    max_records,
                )
                .await;
            });
            (
                Some(actor),
                Some(DeliveryHandle::new(
                    delivery_tx,
                    config.observations.max_open_duration,
                )),
            )
        } else {
            (None, None)
        };

        // Gate 6: bind listener but do not serve it before remote readiness.
        let listener = TcpListener::bind(config.server.listen)
            .await
            .map_err(|e| RuntimeError::HttpBindFailed(e.to_string()))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| RuntimeError::Io(e.to_string()))?;

        remote_gate(&client).await?;

        let ready = Arc::new(AtomicBool::new(true));
        let size_hint = Arc::new(AtomicUsize::new(0));
        let http_state = HttpState {
            registry: Arc::new(registry),
            ready: ready.clone(),
            size_hint,
        };
        let http_handle = tokio::spawn(run_http(listener, http_state, shutdown_rx.clone()));

        let state_store = Arc::new(StateStore::new(state_subdir));
        let collector_ctx = CollectorCtx {
            client: Arc::clone(&client),
            config: config.clone(),
            clock,
            observations: delivery_handle,
            state: state_store,
            self_metrics: self_metrics.clone(),
            instance: Arc::from(config.switch.instance.as_str()),
        };
        let mut collector_set = JoinSet::new();
        for collector in collectors {
            collector_set.spawn(run_collector(
                collector,
                collector_ctx.clone(),
                shutdown_rx.clone(),
            ));
        }
        drop(collector_ctx);

        let _ = sd_notify::notify(&[
            sd_notify::NotifyState::Ready,
            sd_notify::NotifyState::Status("running"),
        ]);

        let shutdown_timeout = config.server.shutdown_timeout;
        let supervisor = tokio::spawn(supervise(
            shutdown_rx,
            shutdown_tx.clone(),
            shutdown_timeout,
            ready,
            http_handle,
            collector_set,
            delivery_actor,
            client,
            self_metrics,
        ));

        Ok(RuntimeHandle {
            local_addr,
            shutdown_tx,
            supervisor,
            _lock: lock_handle,
        })
    }
}

async fn remote_gate(client: &Arc<dyn ApiClient>) -> Result<(), RuntimeError> {
    if let Err(error) = client.preflight().await {
        client.close().await;
        return Err(RuntimeError::RemoteGate(error.to_string()));
    }
    let payload = match client.get(SYSTEM_INFO).await {
        Ok(payload) => payload,
        Err(error) => {
            client.close().await;
            return Err(RuntimeError::RemoteGate(error.to_string()));
        }
    };
    if let Err(error) = serde_json::from_slice::<serde_json::Value>(&payload.bytes) {
        client.close().await;
        return Err(RuntimeError::RemoteGate(format!(
            "system_info parse: {error}"
        )));
    }
    Ok(())
}

async fn run_http(listener: TcpListener, state: HttpState, shutdown_rx: watch::Receiver<bool>) {
    if let Err(error) = run_server(listener, state, shutdown_rx).await {
        error!("HTTP server exited with error: {error}");
    }
}

#[allow(clippy::too_many_arguments)]
async fn supervise(
    mut shutdown_rx: watch::Receiver<bool>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_timeout: Duration,
    ready: Arc<AtomicBool>,
    mut http_handle: JoinHandle<()>,
    mut collector_set: JoinSet<&'static str>,
    delivery_actor: Option<JoinHandle<()>>,
    client: Arc<dyn ApiClient>,
    self_metrics: SelfMetrics,
) {
    let mut watchdog = env::var("WATCHDOG_USEC")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map(|usec| tokio::time::interval(Duration::from_micros((usec / 2).max(1))));

    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

    loop {
        let http_alive = !http_handle.is_finished();
        let collectors_alive = !collector_set.is_empty();
        let actor_alive = delivery_actor
            .as_ref()
            .map(|actor| !actor.is_finished())
            .unwrap_or(true);
        tokio::select! {
            Some(result) = collector_set.join_next(), if collectors_alive => {
                match result {
                    Ok(name) => warn!("collector task {name} exited unexpectedly"),
                    Err(error) => error!("collector task panicked: {error}"),
                }
            }
            result = &mut http_handle, if http_alive => {
                if let Err(error) = result {
                    error!("HTTP server task failed: {error}");
                }
                ready.store(false, Ordering::Relaxed);
                let _ = shutdown_tx.send(true);
                break;
            }
            _ = shutdown_rx.changed() => break,
            _ = termination_signal(&mut sigterm, &mut sigint) => {
                let _ = shutdown_tx.send(true);
                break;
            }
            _ = async {
                if let Some(interval) = watchdog.as_mut() {
                    interval.tick().await;
                } else {
                    std::future::pending().await
                }
            } => {
                if watchdog_live(collectors_alive, actor_alive, http_alive) {
                    let _ = sd_notify::notify(&[sd_notify::NotifyState::Watchdog]);
                }
            }
        }
    }

    info!("graceful shutdown initiated");
    let _ = sd_notify::notify(&[sd_notify::NotifyState::Stopping]);
    ready.store(false, Ordering::Relaxed);
    let deadline = tokio::time::Instant::now() + shutdown_timeout;

    let wait_collectors = async { while collector_set.join_next().await.is_some() {} };
    let remaining = deadline
        .checked_duration_since(tokio::time::Instant::now())
        .unwrap_or(Duration::ZERO);
    if tokio::time::timeout(remaining, wait_collectors)
        .await
        .is_err()
    {
        collector_set.abort_all();
        while collector_set.join_next().await.is_some() {}
    }

    let remaining = deadline
        .checked_duration_since(tokio::time::Instant::now())
        .unwrap_or(Duration::ZERO);
    tokio::select! {
        _ = &mut http_handle => {},
        _ = tokio::time::sleep(remaining) => { http_handle.abort(); let _ = http_handle.await; }
    }

    if let Some(mut actor) = delivery_actor {
        let remaining = deadline
            .checked_duration_since(tokio::time::Instant::now())
            .unwrap_or(Duration::ZERO);
        tokio::select! {
            _ = &mut actor => {},
            _ = tokio::time::sleep(remaining) => { actor.abort(); let _ = actor.await; }
        }
    }

    let remaining = deadline
        .checked_duration_since(tokio::time::Instant::now())
        .unwrap_or(Duration::ZERO);
    if tokio::time::timeout(remaining, client.close())
        .await
        .is_err()
    {
        warn!("API client close exceeded shutdown deadline");
    }
    self_metrics.session_logged_in.set(0);
    info!("shutdown complete");
}

#[cfg(unix)]
async fn termination_signal(
    sigterm: &mut Option<tokio::signal::unix::Signal>,
    sigint: &mut Option<tokio::signal::unix::Signal>,
) {
    let term = async {
        if let Some(signal) = sigterm {
            signal.recv().await;
        } else {
            std::future::pending::<Option<()>>().await;
        }
    };
    let int = async {
        if let Some(signal) = sigint {
            signal.recv().await;
        } else {
            std::future::pending::<Option<()>>().await;
        }
    };
    tokio::select! { _ = term => {}, _ = int => {} }
}

#[cfg(not(unix))]
async fn termination_signal(_term: &mut Option<()>, _int: &mut Option<()>) {
    let _ = tokio::signal::ctrl_c().await;
}

async fn run_collector(
    collector: Arc<dyn Collector>,
    ctx: CollectorCtx,
    mut shutdown_rx: watch::Receiver<bool>,
) -> &'static str {
    let name = collector.name();
    let interval = collector.interval();
    let timeout = collector.timeout();
    let jitter = interval.min(Duration::from_secs(30));
    if jitter > Duration::ZERO {
        let millis = fastrand::u64(0..jitter.as_millis().max(1) as u64);
        tokio::time::sleep(Duration::from_millis(millis)).await;
    }

    let mut consecutive_failures = 0i64;
    let mut last_error_class = ErrorClass::Internal;
    let mut blind_spot_active = false;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let started_at = ctx.now();
        let meta = SnapshotMeta {
            snapshot_id: ulid::Ulid::from_datetime(crate::clock::system_time(started_at)),
            collector: name,
            source_type: collector.source_type().unwrap_or("qss_switch"),
            source_instance: ctx.instance.clone(),
            started_at,
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        };
        let monotonic = ctx.clock.monotonic();
        let result = tokio::time::timeout(timeout, collector.run_cycle(&ctx, &meta)).await;
        let duration = ctx.clock.monotonic().duration_since(monotonic);
        ctx.self_metrics
            .collector_duration
            .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
            .observe(duration.as_secs_f64());

        match result {
            Ok(Ok(_report)) => {
                consecutive_failures = 0;
                ctx.self_metrics
                    .collector_runs
                    .get_or_create(&crate::outputs::prometheus::CollectorRunLabels {
                        collector: name,
                        result: "ok",
                    })
                    .inc();
                ctx.self_metrics
                    .collector_last_success
                    .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
                    .set(crate::clock::unix_seconds(started_at));
                ctx.self_metrics
                    .collector_consecutive_failures
                    .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
                    .set(0);
                if blind_spot_active {
                    blind_spot_active = false;
                    emit_blind_spot_event(&ctx, name, "telemetry_blind_spot_resolved", "none", 0)
                        .await;
                }
            }
            Ok(Err(error)) => {
                let class = error.class();
                last_error_class = class;
                consecutive_failures += 1;
                record_failure(&ctx, name, class, consecutive_failures);
                if should_emit_failed_control(collector.observation_policy(), &meta) {
                    failed_control(&ctx, &meta, class).await;
                }
            }
            Err(_) => {
                last_error_class = ErrorClass::Timeout;
                consecutive_failures += 1;
                record_failure(&ctx, name, ErrorClass::Timeout, consecutive_failures);
                if should_emit_failed_control(collector.observation_policy(), &meta) {
                    failed_control(&ctx, &meta, ErrorClass::Timeout).await;
                }
            }
        }

        if !blind_spot_active && consecutive_failures >= 3 {
            blind_spot_active = true;
            emit_blind_spot_event(
                &ctx,
                name,
                "telemetry_blind_spot_started",
                last_error_class.as_str(),
                consecutive_failures,
            )
            .await;
        }

        tokio::select! {
            _ = tokio::time::sleep(interval) => {},
            _ = shutdown_rx.changed() => break,
        }
    }
    name
}

fn record_failure(ctx: &CollectorCtx, collector: &'static str, class: ErrorClass, failures: i64) {
    ctx.self_metrics
        .collector_runs
        .get_or_create(&crate::outputs::prometheus::CollectorRunLabels {
            collector,
            result: class.as_str(),
        })
        .inc();
    ctx.self_metrics
        .collector_consecutive_failures
        .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector })
        .set(failures);
}

fn watchdog_live(collectors_alive: bool, actor_alive: bool, http_alive: bool) -> bool {
    collectors_alive && actor_alive && http_alive
}

fn should_emit_failed_control(policy: ObservationPolicy, meta: &SnapshotMeta) -> bool {
    policy == ObservationPolicy::EveryCycle && !meta.submitted.load(Ordering::SeqCst)
}

async fn failed_control(ctx: &CollectorCtx, meta: &SnapshotMeta, class: ErrorClass) {
    if meta.submitted.load(Ordering::SeqCst) || meta.collector.is_empty() {
        return;
    }
    if let Some(observations) = &ctx.observations
        && let Err(error) = observations
            .write_snapshot(meta.failed(class), Vec::new(), ctx.now())
            .await
    {
        error!(collector = meta.collector, "failed control record: {error}");
        ctx.self_metrics.observation_write_failures.inc();
    }
}

async fn emit_blind_spot_event(
    ctx: &CollectorCtx,
    collector: &'static str,
    event: &'static str,
    error_class: &'static str,
    failures: i64,
) {
    let Some(observations) = &ctx.observations else {
        return;
    };
    let now = ctx.now();
    let snapshot_id = ulid::Ulid::from_datetime(crate::clock::system_time(now));
    let mut attributes = serde_json::Map::new();
    attributes.insert("collector".to_string(), serde_json::json!(collector));
    attributes.insert("error_class".to_string(), serde_json::json!(error_class));
    attributes.insert("failures".to_string(), serde_json::json!(failures));
    let record = crate::domain::observation::ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id: format!("{snapshot_id}-{collector}-{event}"),
        snapshot_id: snapshot_id.to_string(),
        source_instance: ctx.instance.clone(),
        source_type: "qss_exporter",
        kind: "event",
        event: Some(event),
        ip_address: None,
        mac_address: None,
        hostname: None,
        interface: None,
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "strong".to_string(),
        attributes,
    };
    let meta = SnapshotMeta {
        snapshot_id,
        collector: "telemetry",
        source_type: "qss_exporter",
        source_instance: ctx.instance.clone(),
        started_at: now,
        submitted: Arc::new(AtomicBool::new(false)),
        status: SnapshotStatus::Complete,
        error_class: None,
    };
    if let Err(error) = observations.write_snapshot(meta, vec![record], now).await {
        error!(collector, "failed to write blind-spot event: {error}");
        ctx.self_metrics.observation_write_failures.inc();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::api::endpoints::Endpoint;
    use crate::api::{ApiError, Payload};
    use crate::collectors::ObservationPolicy;
    use crate::config::{
        CollectorConfig, CollectorsConfig, ObservationsConfig, ServerConfig, SwitchConfig,
    };
    use crate::domain::snapshot::SnapshotMeta;
    use async_trait::async_trait;
    use jiff::Timestamp;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use tempfile::TempDir;

    struct TestClient {
        closed: Arc<AtomicBool>,
    }

    #[async_trait]
    impl ApiClient for TestClient {
        async fn preflight(&self) -> Result<(), ApiError> {
            Ok(())
        }

        async fn get(&self, ep: &'static Endpoint) -> Result<Payload, ApiError> {
            Ok(Payload {
                bytes: b"{}".to_vec(),
                endpoint: ep.name,
                started_at: Timestamp::now(),
                duration: Duration::ZERO,
            })
        }

        async fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    #[derive(Clone, Copy)]
    enum GateFailure {
        None,
        Preflight,
        Get,
        Parse,
    }

    struct GateClient {
        failure: GateFailure,
        close_calls: Arc<AtomicUsize>,
        close_delay: Duration,
    }

    #[async_trait]
    impl ApiClient for GateClient {
        async fn preflight(&self) -> Result<(), ApiError> {
            if matches!(self.failure, GateFailure::Preflight) {
                Err(ApiError::Auth("test preflight failure".to_string()))
            } else {
                Ok(())
            }
        }

        async fn get(&self, ep: &'static Endpoint) -> Result<Payload, ApiError> {
            if matches!(self.failure, GateFailure::Get) {
                return Err(ApiError::Timeout);
            }
            let bytes = if matches!(self.failure, GateFailure::Parse) {
                b"not-json".to_vec()
            } else {
                b"{}".to_vec()
            };
            Ok(Payload {
                bytes,
                endpoint: ep.name,
                started_at: Timestamp::now(),
                duration: Duration::ZERO,
            })
        }

        async fn close(&self) {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.close_delay).await;
        }
    }

    struct TestCollector {
        runs: Arc<AtomicUsize>,
        active: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Collector for TestCollector {
        fn name(&self) -> &'static str {
            "test"
        }

        fn interval(&self) -> Duration {
            Duration::from_millis(5)
        }

        fn timeout(&self) -> Duration {
            Duration::from_secs(1)
        }

        fn source_type(&self) -> Option<&'static str> {
            None
        }

        fn observation_policy(&self) -> ObservationPolicy {
            ObservationPolicy::MetricsOnly
        }

        async fn run_cycle(
            &self,
            _ctx: &CollectorCtx,
            _meta: &SnapshotMeta,
        ) -> Result<crate::collectors::CycleReport, crate::collectors::CollectorError> {
            assert_eq!(self.active.fetch_add(1, Ordering::SeqCst), 0);
            self.runs.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(15)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(crate::collectors::CycleReport::default())
        }
    }

    fn config(state_directory: PathBuf) -> Config {
        let observations = ObservationsConfig {
            enabled: false,
            ..ObservationsConfig::default()
        };
        Config {
            server: ServerConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
                shutdown_timeout: Duration::from_secs(2),
            },
            switch: SwitchConfig {
                instance: "test".to_string(),
                url: "http://127.0.0.1".to_string(),
                username_file: PathBuf::from("username"),
                password_file: PathBuf::from("password"),
                tls_ca_file: PathBuf::new(),
                tls_insecure: true,
                insecure_http: true,
                request_timeout: Duration::from_secs(1),
                max_in_flight: 1,
                min_request_spacing: Duration::ZERO,
                state_directory,
            },
            observations,
            collectors: CollectorsConfig {
                device_info: CollectorConfig::default(),
                sensor: CollectorConfig::default(),
                port_stats: CollectorConfig::default(),
                port_status: CollectorConfig::default(),
                ddm: CollectorConfig::default(),
                cable: CollectorConfig::default(),
                fec: CollectorConfig::default(),
                lacp: CollectorConfig::default(),
                lldp: CollectorConfig::default(),
                mac_fdb: CollectorConfig::default(),
                syslog: Default::default(),
            },
        }
    }

    #[tokio::test]
    async fn scheduler_does_not_overlap_and_closes_client() {
        let temp = TempDir::new().unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let client = Arc::new(TestClient {
            closed: closed.clone(),
        });
        let runs = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let collector = Arc::new(TestCollector {
            runs: runs.clone(),
            active,
        });
        let mut registry = prometheus_client::registry::Registry::default();
        let metrics = SelfMetrics::new(&mut registry);
        let handle = Runtime::start(
            config(temp.path().to_path_buf()),
            client,
            Arc::new(crate::clock::SystemClock),
            vec![collector],
            registry,
            metrics,
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        handle.shutdown();
        handle.wait().await;
        assert!(runs.load(Ordering::SeqCst) > 0);
        assert!(closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn lock_conflict_happens_before_second_startup() {
        let temp = TempDir::new().unwrap();
        let client = Arc::new(TestClient {
            closed: Arc::new(AtomicBool::new(false)),
        });
        let mut registry = prometheus_client::registry::Registry::default();
        let metrics = SelfMetrics::new(&mut registry);
        let first = Runtime::start(
            config(temp.path().to_path_buf()),
            client.clone(),
            Arc::new(crate::clock::SystemClock),
            Vec::new(),
            registry,
            metrics,
        )
        .await
        .unwrap();
        let mut registry = prometheus_client::registry::Registry::default();
        let metrics = SelfMetrics::new(&mut registry);
        let second = Runtime::start(
            config(temp.path().to_path_buf()),
            client,
            Arc::new(crate::clock::SystemClock),
            Vec::new(),
            registry,
            metrics,
        )
        .await;
        assert!(matches!(second, Err(RuntimeError::LockConflict)));
        first.shutdown();
        first.wait().await;
    }

    #[tokio::test]
    async fn startup_remote_gate_closes_client_on_each_failure() {
        let failures = [GateFailure::Preflight, GateFailure::Get, GateFailure::Parse];
        for failure in failures {
            let temp = TempDir::new().unwrap();
            let close_calls = Arc::new(AtomicUsize::new(0));
            let client = Arc::new(GateClient {
                failure,
                close_calls: close_calls.clone(),
                close_delay: Duration::ZERO,
            });
            let mut registry = prometheus_client::registry::Registry::default();
            let metrics = SelfMetrics::new(&mut registry);
            let result = Runtime::start(
                config(temp.path().to_path_buf()),
                client,
                Arc::new(crate::clock::SystemClock),
                Vec::new(),
                registry,
                metrics,
            )
            .await;
            assert!(matches!(result, Err(RuntimeError::RemoteGate(_))));
            assert_eq!(close_calls.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn shutdown_client_close_is_bounded_by_deadline() {
        let temp = TempDir::new().unwrap();
        let close_calls = Arc::new(AtomicUsize::new(0));
        let client = Arc::new(GateClient {
            failure: GateFailure::None,
            close_calls: close_calls.clone(),
            close_delay: Duration::from_secs(1),
        });
        let mut cfg = config(temp.path().to_path_buf());
        cfg.server.shutdown_timeout = Duration::from_millis(30);
        let mut registry = prometheus_client::registry::Registry::default();
        let metrics = SelfMetrics::new(&mut registry);
        let handle = Runtime::start(
            cfg,
            client,
            Arc::new(crate::clock::SystemClock),
            Vec::new(),
            registry,
            metrics,
        )
        .await
        .unwrap();
        handle.shutdown();
        let joined = tokio::time::timeout(Duration::from_millis(250), handle.wait()).await;
        assert!(joined.is_ok(), "shutdown exceeded its absolute deadline");
        assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn watchdog_requires_a_live_collector() {
        assert!(watchdog_live(true, true, true));
        assert!(!watchdog_live(false, true, true));
        assert!(!watchdog_live(true, false, true));
        assert!(!watchdog_live(true, true, false));
    }

    #[test]
    fn failed_control_requires_every_cycle_and_unsent_snapshot() {
        let submitted = Arc::new(AtomicBool::new(false));
        let meta = SnapshotMeta {
            snapshot_id: ulid::Ulid::generate(),
            collector: "test",
            source_type: "qss_switch",
            source_instance: Arc::from("test"),
            started_at: Timestamp::now(),
            submitted: submitted.clone(),
            status: SnapshotStatus::Complete,
            error_class: None,
        };
        assert!(should_emit_failed_control(
            ObservationPolicy::EveryCycle,
            &meta
        ));
        assert!(!should_emit_failed_control(
            ObservationPolicy::MetricsOnly,
            &meta
        ));
        submitted.store(true, Ordering::SeqCst);
        assert!(!should_emit_failed_control(
            ObservationPolicy::EveryCycle,
            &meta
        ));
    }
}
