//! Copper cable diagnostics collector.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, LenientString, ObservationPolicy,
    as_str, fetch_json, field,
};
use crate::api::endpoints::PORTS_CABLE;
use crate::domain::ports::parse_port_key;
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::CachedSnapshot;
use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// SFP/media info reported by the switch's cable-status endpoint.
#[derive(Debug, Clone, Default)]
pub struct CableValue {
    pub speed: Option<String>,
    pub cable_type: Option<String>,
}
#[derive(Debug, Clone, Default)]
pub struct CableData(pub BTreeMap<u8, CableValue>);

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct CableWireValue {
    #[serde(default, rename = "CableSpeed")]
    pub cable_speed: Option<LenientString>,
    #[serde(default, rename = "CableType")]
    pub cable_type: Option<LenientString>,
}

pub(crate) fn parse_cable(bytes: &[u8]) -> Result<Vec<Keyed<CableWireValue>>, String> {
    super::parse_endpoint(bytes)
}
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct CableInfoLabel {
    port: String,
    cable_type: String,
    cable_speed: String,
}
#[derive(Debug)]
pub struct CableRenderer {
    cache: Arc<CachedSnapshot<CableData>>,
    max_age: Duration,
}
impl PromCollector for CableRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let info = Family::<CableInfoLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (p, v) in &snap.1.0 {
            // Only ports reporting a media type (a plugged transceiver) get a series.
            let Some(cable_type) = v.cable_type.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            info.get_or_create(&CableInfoLabel {
                port: p.to_string(),
                cable_type: cable_type.to_string(),
                cable_speed: v.speed.clone().unwrap_or_default(),
            })
            .set(1.0);
        }
        let d = encoder.encode_descriptor(
            "qss_port_cable_info",
            "Cable/media info per port (value is always 1)",
            None,
            info.metric_type(),
        )?;
        info.encode(d)?;
        Ok(())
    }
}
pub struct CableCollector {
    cache: Arc<CachedSnapshot<CableData>>,
    interval: Duration,
    timeout: Duration,
}
impl CableCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, CableRenderer, Arc<CachedSnapshot<CableData>>) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            CableRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
#[async_trait]
impl Collector for CableCollector {
    fn name(&self) -> &'static str {
        "cable"
    }
    fn interval(&self) -> Duration {
        self.interval
    }
    fn timeout(&self) -> Duration {
        self.timeout
    }
    fn source_type(&self) -> Option<&'static str> {
        None
    }
    fn observation_policy(&self) -> ObservationPolicy {
        ObservationPolicy::MetricsOnly
    }
    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        _: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let rows: Vec<Value> = fetch_json(ctx, PORTS_CABLE).await?;
        let had_rows = !rows.is_empty();
        let mut out = BTreeMap::new();
        for value in rows {
            let row: Keyed<Value> = match serde_json::from_value(value) {
                Ok(row) => row,
                Err(error) => {
                    tracing::debug!(
                        collector = "cable",
                        error = %error,
                        "skipping malformed cable row"
                    );
                    continue;
                }
            };
            let val: Map<String, Value> = match serde_json::from_value(row.val) {
                Ok(val) => val,
                Err(error) => {
                    tracing::debug!(
                        collector = "cable",
                        error = %error,
                        "skipping malformed cable value"
                    );
                    continue;
                }
            };
            let Some(p) = parse_port_key(&row.key) else {
                continue;
            };
            let speed = as_str(field(&val, &["CableSpeed"]))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let cable_type = as_str(field(&val, &["CableType"]))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            out.insert(p, CableValue { speed, cable_type });
        }
        // Every port is reported (most with empty media fields); the renderer
        // emits only ports with a populated CableType. Zero parsed rows on a
        // non-empty response is still a shape failure.
        if had_rows && out.is_empty() {
            return Err(CollectorError::VersionUnsupported(
                "ports_cable: no rows resolved".into(),
            ));
        }
        self.cache.store(CableData(out));
        Ok(CycleReport::default())
    }
}
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::api::fixtures::FixtureClient;
    use crate::clock::FakeClock;
    use crate::config::Config;
    use crate::outputs::prometheus::SelfMetrics;
    use crate::outputs::state_store::StateStore;
    use prometheus_client::registry::Registry;
    use std::path::Path;
    use tempfile::TempDir;

    fn context(client: Arc<FixtureClient>, state_dir: &Path) -> CollectorCtx {
        let mut config: Config = toml::from_str(
            r#"
            [switch]
            instance = "switch"
            url = "http://127.0.0.1"
            username_file = "/tmp/username"
            password_file = "/tmp/password"
            state_directory = "/tmp/state"
            "#,
        )
        .expect("test config");
        config.post_process();
        let mut registry = Registry::default();
        CollectorCtx {
            client,
            config,
            clock: Arc::new(FakeClock::new(chrono::Utc::now())),
            observations: None,
            state: Arc::new(StateStore::new(state_dir.to_path_buf())),
            self_metrics: SelfMetrics::new(&mut registry),
            instance: Arc::from("switch"),
        }
    }

    fn meta(now: chrono::DateTime<chrono::Utc>) -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: ulid::Ulid::new(),
            collector: "cable",
            source_type: "qss_switch",
            source_instance: Arc::from("switch"),
            started_at: now,
            submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[tokio::test]
    async fn parses_cable_media_from_fixture() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
        ));
        let ctx = context(client, temp.path());
        let (collector, _, cache) =
            CableCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let now = ctx.now();
        collector
            .run_cycle(&ctx, &meta(now))
            .await
            .expect("cable cycle");
        let snapshot = cache
            .load_fresh(Duration::from_secs(30))
            .expect("cable snapshot");
        // Port 9 has a fibre SFP; ports without a module report empty strings.
        let nine = snapshot.1.0.get(&9).expect("port 9 present");
        assert_eq!(nine.cable_type.as_deref(), Some("Fiber"));
        assert_eq!(nine.speed.as_deref(), Some("10000"));
        let one = snapshot.1.0.get(&1).expect("port 1 present");
        assert_eq!(one.cable_type, None);
    }

    #[tokio::test]
    async fn malformed_cable_row_skipped() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        client.with_payload(
            "ports_cable",
            br#"[{"key":"9","val":{"CableSpeed":"10000","CableType":"Fiber"}},{"key":"malformed","val":"not an object"},{"key":"1","val":{"CableSpeed":"","CableType":""}}]"#.to_vec(),
        );
        let ctx = context(client, temp.path());
        let (collector, _, cache) =
            CableCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let now = ctx.now();
        collector
            .run_cycle(&ctx, &meta(now))
            .await
            .expect("cable cycle");
        let snapshot = cache
            .load_fresh(Duration::from_secs(30))
            .expect("cable snapshot");
        assert_eq!(
            snapshot.1.0.get(&9).and_then(|v| v.cable_type.as_deref()),
            Some("Fiber")
        );
        // The empty-media port parses but carries no cable_type.
        assert_eq!(
            snapshot.1.0.get(&1).and_then(|v| v.cable_type.as_deref()),
            None
        );
    }
}
