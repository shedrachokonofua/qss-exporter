//! Forward-error-correction collector.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, LenientU64, ObservationPolicy,
    as_u64_lenient, fetch_json, field,
};
use crate::api::endpoints::PORTS_FEC;
use crate::domain::ports::{parse_port_key, port_kind};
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
pub struct FecValue {
    pub corrected: Option<u64>,
    pub uncorrected: Option<u64>,
}
#[derive(Debug, Clone, Default)]
pub struct FecData(pub BTreeMap<u8, FecValue>);

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct FecWireValue {
    #[serde(
        default,
        rename = "Corrected",
        alias = "CorrectedErrors",
        alias = "FecCorrected",
        alias = "corrected"
    )]
    pub corrected: Option<LenientU64>,
    #[serde(
        default,
        rename = "Uncorrected",
        alias = "UncorrectedErrors",
        alias = "FecUncorrected",
        alias = "uncorrected"
    )]
    pub uncorrected: Option<LenientU64>,
}

pub(crate) fn parse_fec(bytes: &[u8]) -> Result<Vec<Keyed<FecWireValue>>, String> {
    super::parse_endpoint(bytes)
}
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PortLabel {
    port: String,
    kind: String,
}
#[derive(Debug)]
pub struct FecRenderer {
    cache: Arc<CachedSnapshot<FecData>>,
    max_age: Duration,
}
impl PromCollector for FecRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let cf = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let uf = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (p, v) in &snap.1.0 {
            let Some(k) = port_kind(*p) else { continue };
            let l = PortLabel {
                port: p.to_string(),
                kind: k.as_str().into(),
            };
            if let Some(n) = v.corrected {
                cf.get_or_create(&l).set(n as f64);
            }
            if let Some(n) = v.uncorrected {
                uf.get_or_create(&l).set(n as f64);
            }
        }
        let d = encoder.encode_descriptor(
            "qss_port_fec_corrected",
            "raw device FEC corrected count exported as gauge; monotonicity unconfirmed",
            None,
            cf.metric_type(),
        )?;
        cf.encode(d)?;
        let d = encoder.encode_descriptor(
            "qss_port_fec_uncorrected",
            "raw device FEC uncorrected count exported as gauge; monotonicity unconfirmed",
            None,
            uf.metric_type(),
        )?;
        uf.encode(d)?;
        Ok(())
    }
}
pub struct FecCollector {
    cache: Arc<CachedSnapshot<FecData>>,
    interval: Duration,
    timeout: Duration,
}
impl FecCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, FecRenderer, Arc<CachedSnapshot<FecData>>) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            FecRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
#[async_trait]
impl Collector for FecCollector {
    fn name(&self) -> &'static str {
        "fec"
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
        let rows: Vec<Value> = fetch_json(ctx, PORTS_FEC).await?;
        let had_rows = !rows.is_empty();
        let mut out = BTreeMap::new();
        for value in rows {
            let row: Keyed<Value> = match serde_json::from_value(value) {
                Ok(row) => row,
                Err(error) => {
                    tracing::debug!(
                        collector = "fec",
                        error = %error,
                        "skipping malformed FEC row"
                    );
                    continue;
                }
            };
            let val: Map<String, Value> = match serde_json::from_value(row.val) {
                Ok(val) => val,
                Err(error) => {
                    tracing::debug!(
                        collector = "fec",
                        error = %error,
                        "skipping malformed FEC value"
                    );
                    continue;
                }
            };
            let Some(p) = parse_port_key(&row.key) else {
                continue;
            };
            let c = as_u64_lenient(field(
                &val,
                &["Corrected", "CorrectedErrors", "FecCorrected", "corrected"],
            ));
            let u = as_u64_lenient(field(
                &val,
                &[
                    "Uncorrected",
                    "UncorrectedErrors",
                    "FecUncorrected",
                    "uncorrected",
                ],
            ));
            if c.is_some() || u.is_some() {
                out.insert(
                    p,
                    FecValue {
                        corrected: c,
                        uncorrected: u,
                    },
                );
            }
        }
        if had_rows && out.is_empty() {
            return Err(CollectorError::VersionUnsupported(
                "ports_fec: no FEC field resolved".into(),
            ));
        }
        self.cache.store(FecData(out));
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
            collector: "fec",
            source_type: "qss_switch",
            source_instance: Arc::from("switch"),
            started_at: now,
            submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[test]
    fn fec_lenient() {
        let v = serde_json::json!("12");
        assert_eq!(as_u64_lenient(Some(&v)), Some(12));
    }

    #[tokio::test]
    async fn malformed_fec_row_skipped() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        client.with_payload(
            "ports_fec",
            br#"[{"key":"1","val":{"Corrected":11,"Uncorrected":2}},{"key":"malformed","val":"not an object"},{"key":"2","val":{"FecCorrected":"22","FecUncorrected":"4"}}]"#.to_vec(),
        );
        let ctx = context(client, temp.path());
        let (collector, _, cache) =
            FecCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let now = ctx.now();

        collector
            .run_cycle(&ctx, &meta(now))
            .await
            .expect("FEC cycle");

        let snapshot = cache
            .load_fresh(Duration::from_secs(30))
            .expect("FEC snapshot");
        assert_eq!(
            snapshot.1.0.get(&1).and_then(|value| value.corrected),
            Some(11)
        );
        assert_eq!(
            snapshot.1.0.get(&1).and_then(|value| value.uncorrected),
            Some(2)
        );
        assert_eq!(
            snapshot.1.0.get(&2).and_then(|value| value.corrected),
            Some(22)
        );
        assert_eq!(
            snapshot.1.0.get(&2).and_then(|value| value.uncorrected),
            Some(4)
        );
    }
    #[test]
    fn renderer_emits_distinct_per_port_values() {
        use prometheus_client::encoding::text::encode;

        let cache = Arc::new(CachedSnapshot::new());
        let mut data = BTreeMap::new();
        data.insert(
            1,
            FecValue {
                corrected: Some(11),
                uncorrected: Some(1),
            },
        );
        data.insert(
            2,
            FecValue {
                corrected: Some(22),
                uncorrected: Some(2),
            },
        );
        cache.store(FecData(data));

        let renderer = FecRenderer {
            cache,
            max_age: Duration::from_secs(60),
        };
        let mut registry = Registry::default();
        registry.register_collector(Box::new(renderer));
        let mut output = String::new();
        assert!(encode(&mut output, &registry).is_ok());

        assert!(
            output.contains(r#"qss_port_fec_corrected{port="1",kind="rj45"} 11"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_fec_corrected{port="2",kind="rj45"} 22"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_fec_uncorrected{port="1",kind="rj45"} 1"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_fec_uncorrected{port="2",kind="rj45"} 2"#),
            "{output}"
        );
    }
}
