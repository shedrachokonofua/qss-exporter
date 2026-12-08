//! Prometheus metrics infrastructure.

use arc_swap::ArcSwapOption;
use prometheus_client::collector::Collector;
use prometheus_client::encoding::text::encode;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::{ConstGauge, Gauge};
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;
use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::api::client::RequestMetrics;
use crate::api::session::SessionMetrics;
use crate::error::ErrorClass;

// --- Metric labels ---

/// Labels for build info metric.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct BuildInfoLabels {
    pub version: &'static str,
    pub revision: &'static str,
}

/// Labels for collector run status metrics.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct CollectorRunLabels {
    pub collector: &'static str,
    pub result: &'static str,
}

/// Labels identifying a single collector.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct CollectorLabels {
    pub collector: &'static str,
}

/// Labels for observation counts.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct ObservationLabels {
    pub collector: &'static str,
    pub kind: &'static str,
    pub result: &'static str,
}

/// Labels for observation record writing.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct ObservationWriteLabels {
    pub kind: &'static str,
    pub result: &'static str,
}

/// Labels for rotation/sealing outcomes.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct RotationLabels {
    pub result: &'static str,
}

/// Labels for login and API request outcomes.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct ResultLabels {
    pub result: &'static str,
}

/// Labels for API request outcomes by endpoint.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct ApiRequestLabels {
    pub endpoint: &'static str,
    pub result: &'static str,
}

/// Labels for observation cap counters.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct ObservationCapLabels {
    pub collector: &'static str,
}

/// Labels for the data-age custom collector.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct DataAgeLabels {
    collector: &'static str,
}

// --- Self metrics ---

/// The set of all self-monitoring metrics for the exporter itself.
#[derive(Clone)]
pub struct SelfMetrics {
    pub build_info: Family<BuildInfoLabels, Gauge>,
    pub collector_runs: Family<CollectorRunLabels, Counter>,
    pub collector_duration: Family<CollectorLabels, Histogram>,
    pub collector_last_success: Family<CollectorLabels, Gauge>,
    pub collector_consecutive_failures: Family<CollectorLabels, Gauge>,
    pub observations: Family<ObservationLabels, Counter>,
    pub observation_file_bytes: Gauge,
    pub observation_records_written: Family<ObservationWriteLabels, Counter>,
    pub observation_last_write: Gauge,
    pub observation_rotations: Family<RotationLabels, Counter>,
    pub observation_sealed_files: Gauge,
    pub observation_sealed_bytes: Gauge,
    pub observation_oldest_sealed_age: Gauge,
    pub observation_emergency_deletions: Counter,
    pub observation_data_loss_records: Counter,
    pub observation_staging_quarantined: Counter,
    pub observation_write_failures: Counter,
    pub observation_last_seal: Gauge,
    pub observation_staging_files: Gauge,
    pub state_store_failures: Family<CollectorLabels, Counter>,
    pub session_logged_in: Gauge,
    pub logins: Family<ResultLabels, Counter>,
    pub relogins: Counter,
    pub api_requests: Family<ApiRequestLabels, Counter>,
    pub api_request_duration: Histogram,
    pub inflight_requests: Gauge,
    pub observations_capped: Family<ObservationCapLabels, Counter>,
}

fn duration_histogram() -> Histogram {
    Histogram::new(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0])
}

// Keep HELP/TYPE descriptors for empty families, as emitted before 0.26.
#[derive(Debug)]
struct EmitEmpty<M>(M);

impl<M: EncodeMetric> EncodeMetric for EmitEmpty<M> {
    fn encode(
        &self,
        encoder: prometheus_client::encoding::MetricEncoder<'_>,
    ) -> Result<(), std::fmt::Error> {
        self.0.encode(encoder)
    }

    fn metric_type(&self) -> prometheus_client::metrics::MetricType {
        self.0.metric_type()
    }
}

impl SelfMetrics {
    /// Registers all self-metrics in the given registry and returns the handle.
    pub fn new(registry: &mut Registry) -> Self {
        let build_info = Family::<BuildInfoLabels, Gauge>::default();
        registry.register(
            "qss_exporter_build_info",
            "Exporter build version metadata",
            EmitEmpty(build_info.clone()),
        );

        let collector_runs = Family::<CollectorRunLabels, Counter>::default();
        registry.register(
            "qss_exporter_collector_runs",
            "Cumulative runs of exporter collectors by outcome",
            EmitEmpty(collector_runs.clone()),
        );

        let collector_duration =
            Family::<CollectorLabels, Histogram>::new_with_constructor(duration_histogram);
        registry.register(
            "qss_exporter_collector_duration_seconds",
            "Histogram of collector execution durations in seconds",
            EmitEmpty(collector_duration.clone()),
        );

        let collector_last_success = Family::<CollectorLabels, Gauge>::default();
        registry.register(
            "qss_exporter_collector_last_success_timestamp_seconds",
            "Epoch timestamp of the last successful run of each collector",
            EmitEmpty(collector_last_success.clone()),
        );

        let collector_consecutive_failures = Family::<CollectorLabels, Gauge>::default();
        registry.register(
            "qss_exporter_collector_consecutive_failures",
            "Current consecutive execution failures of each collector",
            EmitEmpty(collector_consecutive_failures.clone()),
        );

        let observations = Family::<ObservationLabels, Counter>::default();
        registry.register(
            "qss_exporter_observations",
            "Total observation events logged by collector, kind, and result",
            EmitEmpty(observations.clone()),
        );

        let observation_file_bytes = Gauge::default();
        registry.register(
            "qss_exporter_observation_file_bytes",
            "Byte size of the most recently sealed observation file",
            observation_file_bytes.clone(),
        );

        let observation_records_written = Family::<ObservationWriteLabels, Counter>::default();
        registry.register(
            "qss_exporter_observation_records_written",
            "Total observation records successfully written by kind and result",
            EmitEmpty(observation_records_written.clone()),
        );

        let observation_last_write = Gauge::default();
        registry.register(
            "qss_exporter_observation_last_write_timestamp_seconds",
            "Epoch timestamp of the last written observation record",
            observation_last_write.clone(),
        );

        let observation_rotations = Family::<RotationLabels, Counter>::default();
        registry.register(
            "qss_exporter_observation_rotations",
            "Total runs of file rotation / sealing by result",
            EmitEmpty(observation_rotations.clone()),
        );

        let observation_sealed_files = Gauge::default();
        registry.register(
            "qss_exporter_observation_sealed_files",
            "Current count of sealed observation files awaiting collection",
            observation_sealed_files.clone(),
        );

        let observation_sealed_bytes = Gauge::default();
        registry.register(
            "qss_exporter_observation_sealed_bytes",
            "Current total bytes of sealed observation files",
            observation_sealed_bytes.clone(),
        );

        let observation_oldest_sealed_age = Gauge::default();
        registry.register(
            "qss_exporter_observation_oldest_sealed_age_seconds",
            "Age of the oldest sealed observation file on disk",
            observation_oldest_sealed_age.clone(),
        );

        let observation_emergency_deletions = Counter::default();
        registry.register(
            "qss_exporter_observation_emergency_deletions",
            "Cumulative emergency deletion events due to age/byte bounds",
            observation_emergency_deletions.clone(),
        );

        let observation_data_loss_records = Counter::default();
        registry.register(
            "qss_exporter_observation_data_loss_records",
            "Total count of observation records lost due to emergency deletions",
            observation_data_loss_records.clone(),
        );

        let observation_staging_quarantined = Counter::default();
        registry.register(
            "qss_exporter_observation_staging_quarantined",
            "Total count of leftover staging files moved to quarantine on startup",
            observation_staging_quarantined.clone(),
        );

        let observation_write_failures = Counter::default();
        registry.register(
            "qss_exporter_observation_write_failures",
            "Total failures attempting to write/stage observation records",
            observation_write_failures.clone(),
        );

        let observation_last_seal = Gauge::default();
        registry.register(
            "qss_exporter_observation_last_seal_timestamp_seconds",
            "Epoch timestamp of the last successfully sealed observation file",
            observation_last_seal.clone(),
        );

        let observation_staging_files = Gauge::default();
        registry.register(
            "qss_exporter_observation_staging_files",
            "Current count of active staging (.tmp) files",
            observation_staging_files.clone(),
        );

        let state_store_failures = Family::<CollectorLabels, Counter>::default();
        registry.register(
            "qss_exporter_state_store_failures",
            "Total failures persisting collector baseline state to disk",
            EmitEmpty(state_store_failures.clone()),
        );

        let session_logged_in = Gauge::default();
        registry.register(
            "qss_exporter_session_logged_in",
            "Whether the QSS API session is currently authenticated (0 or 1)",
            session_logged_in.clone(),
        );

        let logins = Family::<ResultLabels, Counter>::default();
        registry.register(
            "qss_exporter_logins",
            "Total QSS API login attempts by outcome",
            EmitEmpty(logins.clone()),
        );

        let relogins = Counter::default();
        registry.register(
            "qss_exporter_relogins",
            "Total reactive QSS API re-login attempts",
            relogins.clone(),
        );

        let api_requests = Family::<ApiRequestLabels, Counter>::default();
        registry.register(
            "qss_exporter_api_requests",
            "Total QSS API requests by endpoint and outcome",
            EmitEmpty(api_requests.clone()),
        );

        let api_request_duration =
            Histogram::new(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0]);
        registry.register(
            "qss_exporter_api_request_duration_seconds",
            "Histogram of QSS API request durations in seconds",
            api_request_duration.clone(),
        );

        let inflight_requests = Gauge::default();
        registry.register(
            "qss_exporter_inflight_requests",
            "Current number of in-flight QSS API requests",
            inflight_requests.clone(),
        );

        let observations_capped = Family::<ObservationCapLabels, Counter>::default();
        registry.register(
            "qss_exporter_observations_capped",
            "Total observation records dropped by collector cap",
            EmitEmpty(observations_capped.clone()),
        );

        let metrics = SelfMetrics {
            build_info,
            collector_runs,
            collector_duration,
            collector_last_success,
            collector_consecutive_failures,
            observations,
            observation_file_bytes,
            observation_records_written,
            observation_last_write,
            observation_rotations,
            observation_sealed_files,
            observation_sealed_bytes,
            observation_oldest_sealed_age,
            observation_emergency_deletions,
            observation_data_loss_records,
            observation_staging_quarantined,
            observation_write_failures,
            observation_last_seal,
            observation_staging_files,
            state_store_failures,
            session_logged_in,
            logins,
            relogins,
            api_requests,
            api_request_duration,
            inflight_requests,
            observations_capped,
        };

        metrics
            .build_info
            .get_or_create(&BuildInfoLabels {
                version: env!("QSS_EXPORTER_BUILD_VERSION"),
                revision: env!("QSS_EXPORTER_GIT_REV"),
            })
            .set(1);

        metrics
    }
}

impl SessionMetrics for SelfMetrics {
    fn record_login(&self, result: ErrorClass) {
        self.logins
            .get_or_create(&ResultLabels {
                result: result.as_str(),
            })
            .inc();
    }

    fn record_relogin(&self) {
        self.relogins.inc();
    }

    fn set_logged_in(&self, logged_in: bool) {
        self.session_logged_in.set(i64::from(logged_in));
    }
}

impl RequestMetrics for SelfMetrics {
    fn record_request(&self, endpoint: &'static str, result: ErrorClass, duration: Duration) {
        self.api_requests
            .get_or_create(&ApiRequestLabels {
                endpoint,
                result: result.as_str(),
            })
            .inc();
        self.api_request_duration.observe(duration.as_secs_f64());
    }

    fn inc_inflight(&self) {
        self.inflight_requests.inc();
    }

    fn dec_inflight(&self) {
        self.inflight_requests.dec();
    }
}

/// Renders the registry metrics into an OpenMetrics text format string.
/// Leverages a pre-sized string buffer utilizing the provided size hint.
pub fn render(registry: &Registry, size_hint: &AtomicUsize) -> String {
    let mut buf = String::new();
    let hint = size_hint.load(Ordering::Relaxed);
    if hint > 0 {
        buf.reserve(hint);
    }

    if encode(&mut buf, registry).is_ok() {
        size_hint.store(buf.len(), Ordering::Relaxed);
    }
    buf
}

/// A cache holding the last successful typed result of a collector run.
/// Scrapes read this lock-free; collectors overwrite it via `store()`.
#[derive(Debug)]
pub struct CachedSnapshot<T> {
    inner: ArcSwapOption<(Instant, T)>,
}

impl<T> CachedSnapshot<T> {
    /// Creates a new empty `CachedSnapshot`.
    pub fn new() -> Self {
        Self {
            inner: ArcSwapOption::new(None),
        }
    }

    /// Stores a new result with the current monotonic timestamp.
    pub fn store(&self, data: T) {
        self.inner.store(Some(Arc::new((Instant::now(), data))));
    }

    /// Returns the cached snapshot, if present.
    pub fn load(&self) -> Option<Arc<(Instant, T)>> {
        self.inner.load_full()
    }

    /// Returns the cached snapshot only if it is younger than `max_age`.
    pub fn load_fresh(&self, max_age: Duration) -> Option<Arc<(Instant, T)>> {
        let snap = self.inner.load_full()?;
        if snap.0.elapsed() <= max_age {
            Some(snap)
        } else {
            None
        }
    }

    /// Clears the cached snapshot.
    pub fn clear(&self) {
        self.inner.store(None);
    }
}

impl<T> Default for CachedSnapshot<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// A source snapshot that can report its age to the data-age collector.
pub trait SnapshotAge: Send + Sync {
    fn age(&self) -> Option<Duration>;
}

impl<T: Send + Sync> SnapshotAge for CachedSnapshot<T> {
    fn age(&self) -> Option<Duration> {
        self.inner.load_full().map(|snapshot| snapshot.0.elapsed())
    }
}

/// Custom registry collector exposing the age of every populated source snapshot.
/// A stale snapshot remains visible: freshness is enforced by each domain renderer,
/// while this signal shows how long the last successful source data has been absent.
pub struct DataAgeRender {
    entries: Vec<(&'static str, Arc<dyn SnapshotAge>)>,
}

impl DataAgeRender {
    pub fn new(entries: Vec<(&'static str, Arc<dyn SnapshotAge>)>) -> Self {
        Self { entries }
    }

    pub fn add(&mut self, collector: &'static str, snapshot: Arc<dyn SnapshotAge>) {
        self.entries.push((collector, snapshot));
    }

    pub fn entries(&self) -> &[(&'static str, Arc<dyn SnapshotAge>)] {
        &self.entries
    }
}

impl Debug for DataAgeRender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataAgeRender")
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl Collector for DataAgeRender {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let mut metric_encoder = encoder.encode_descriptor(
            "qss_exporter_collector_data_age_seconds",
            "Age in seconds of the latest successful collector snapshot",
            None,
            ConstGauge::<f64>::new(0.0).metric_type(),
        )?;
        for (collector, snapshot) in &self.entries {
            if let Some(age) = snapshot.age() {
                let labels = DataAgeLabels { collector };
                let value = ConstGauge::new(age.as_secs_f64());
                value.encode(metric_encoder.encode_family(&labels)?)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn self_metrics_register_with_qss_names() {
        let mut registry = Registry::default();
        let _metrics = SelfMetrics::new(&mut registry);

        let size_hint = AtomicUsize::new(0);
        let rendered = render(&registry, &size_hint);
        assert!(rendered.contains("qss_exporter_build_info"));
        assert!(rendered.contains("qss_exporter_session_logged_in"));
        assert!(rendered.contains("qss_exporter_api_requests"));
        assert!(rendered.contains("version="));
        assert!(size_hint.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn cached_snapshot_and_age() {
        let cache: Arc<CachedSnapshot<u64>> = Arc::new(CachedSnapshot::new());
        assert!(cache.load().is_none());
        assert!(cache.age().is_none());

        cache.store(42);
        let loaded = cache.load().unwrap();
        assert_eq!(loaded.1, 42);
        assert!(cache.age().is_some());

        let mut registry = Registry::default();
        registry.register_collector(Box::new(DataAgeRender::new(vec![("test", cache.clone())])));
        let rendered = render(&registry, &AtomicUsize::new(0));
        assert!(rendered.contains("qss_exporter_collector_data_age_seconds"));
        assert!(rendered.contains("collector=\"test\""));

        cache.clear();
        let rendered = render(&registry, &AtomicUsize::new(0));
        assert!(!rendered.contains("collector=\"test\""));
    }
}
