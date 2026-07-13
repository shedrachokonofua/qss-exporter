//! Copper cable diagnostics collector.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, LenientString, LenientU64,
    ObservationPolicy, as_str, as_u64_lenient, fetch_json, field,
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

#[derive(Debug, Clone, Default)]
pub struct CableValue {
    pub state: String,
    pub length: Option<u64>,
}
#[derive(Debug, Clone, Default)]
pub struct CableData(pub BTreeMap<u8, CableValue>);

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct CableWireValue {
    #[serde(
        default,
        rename = "Status",
        alias = "Result",
        alias = "State",
        alias = "TestResult"
    )]
    pub state: Option<LenientString>,
    #[serde(default, rename = "Length", alias = "CableLength", alias = "CableLen")]
    pub length: Option<LenientU64>,
}

pub(crate) fn parse_cable(bytes: &[u8]) -> Result<Vec<Keyed<CableWireValue>>, String> {
    super::parse_endpoint(bytes)
}
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct StateLabel {
    port: String,
    state: String,
}
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PortLabel {
    port: String,
}
#[derive(Debug)]
pub struct CableRenderer {
    cache: Arc<CachedSnapshot<CableData>>,
    max_age: Duration,
}
fn state(s: &str) -> &'static str {
    let s = s.to_ascii_lowercase();
    if s.contains("ok") || s.contains("normal") {
        "ok"
    } else if s.contains("open") {
        "open"
    } else if s.contains("short") {
        "short"
    } else if s.contains("cross") {
        "crosstalk"
    } else {
        "other"
    }
}
impl PromCollector for CableRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let sf = Family::<StateLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let lf = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (p, v) in &snap.1.0 {
            sf.get_or_create(&StateLabel {
                port: p.to_string(),
                state: v.state.clone(),
            })
            .set(1.0);
            if let Some(n) = v.length {
                lf.get_or_create(&PortLabel {
                    port: p.to_string(),
                })
                .set(n as f64);
            }
        }
        let d = encoder.encode_descriptor(
            "qss_port_cable_state",
            "Cable diagnostic state (one-hot)",
            None,
            sf.metric_type(),
        )?;
        sf.encode(d)?;
        let d = encoder.encode_descriptor(
            "qss_port_cable_length_meters",
            "Cable diagnostic length in meters",
            None,
            lf.metric_type(),
        )?;
        lf.encode(d)?;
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
            let Some(raw) = as_str(field(&val, &["Status", "Result", "State", "TestResult"]))
            else {
                continue;
            };
            out.insert(
                p,
                CableValue {
                    state: state(raw).into(),
                    length: as_u64_lenient(field(&val, &["Length", "CableLength", "CableLen"])),
                },
            );
        }
        if had_rows && out.is_empty() {
            return Err(CollectorError::VersionUnsupported(
                "ports_cable: no status field resolved".into(),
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

    #[test]
    fn states() {
        assert_eq!(state("cross talk"), "crosstalk");
        assert_eq!(state("bad"), "other");
    }

    #[tokio::test]
    async fn malformed_cable_row_skipped() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        client.with_payload(
            "ports_cable",
            br#"[{"key":"1","val":{"Status":"OK","Length":10}},{"key":"malformed","val":"not an object"},{"key":"2","val":{"Status":"Open","CableLength":"20"}}]"#.to_vec(),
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
            snapshot.1.0.get(&1).map(|value| value.state.as_str()),
            Some("ok")
        );
        assert_eq!(
            snapshot.1.0.get(&1).and_then(|value| value.length),
            Some(10)
        );
        assert_eq!(
            snapshot.1.0.get(&2).map(|value| value.state.as_str()),
            Some("open")
        );
        assert_eq!(
            snapshot.1.0.get(&2).and_then(|value| value.length),
            Some(20)
        );
    }
}
