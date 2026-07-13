//! Port link-status collector.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, LenientBool, LenientString,
    ObservationPolicy, as_bool_lenient, as_u64_lenient, fetch_json, field,
};
use crate::api::endpoints::PORTS_STATUS;
use crate::domain::ports::{parse_port_key, port_kind};
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::CachedSnapshot;
use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// Per-port link state, negotiated speed, and duplex.
#[derive(Debug, Clone, Default)]
pub struct PortStatusEntry {
    pub link: bool,
    pub full_duplex: Option<bool>,
    pub speed_mbps: Option<u64>,
}
#[derive(Debug, Clone, Default)]
pub struct PortStatusData(pub BTreeMap<u8, PortStatusEntry>);
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PortLabel {
    port: String,
    kind: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PortStatusValue {
    #[serde(
        default,
        rename = "Link",
        alias = "LinkStatus",
        alias = "Status",
        alias = "link"
    )]
    pub link: Option<LenientBool>,
    #[serde(default, rename = "FullDuplexStatus", alias = "FullDuplex")]
    pub full_duplex: Option<LenientBool>,
    #[serde(default, rename = "Speed", alias = "LinkSpeed")]
    pub speed: Option<LenientString>,
}

pub(crate) fn parse_port_status(bytes: &[u8]) -> Result<Vec<Keyed<PortStatusValue>>, String> {
    super::parse_endpoint(bytes)
}
#[derive(Debug)]
pub struct PortStatusRenderer {
    cache: Arc<CachedSnapshot<PortStatusData>>,
    max_age: Duration,
}
impl PromCollector for PortStatusRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let up = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let speed = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let duplex = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (p, entry) in &snap.1.0 {
            let Some(kind) = port_kind(*p) else {
                continue;
            };
            let label = PortLabel {
                port: p.to_string(),
                kind: kind.as_str().into(),
            };
            up.get_or_create(&label).set(f64::from(entry.link));
            if let Some(mbps) = entry.speed_mbps {
                speed.get_or_create(&label).set(mbps as f64);
            }
            if let Some(fd) = entry.full_duplex {
                duplex.get_or_create(&label).set(f64::from(fd));
            }
        }
        let d = encoder.encode_descriptor(
            "qss_port_link_up",
            "Whether a QSS port link is up",
            None,
            up.metric_type(),
        )?;
        up.encode(d)?;
        let d = encoder.encode_descriptor(
            "qss_port_speed_mbps",
            "Negotiated QSS port speed in Mbps",
            None,
            speed.metric_type(),
        )?;
        speed.encode(d)?;
        let d = encoder.encode_descriptor(
            "qss_port_full_duplex",
            "Whether a QSS port is in full-duplex mode",
            None,
            duplex.metric_type(),
        )?;
        duplex.encode(d)?;
        Ok(())
    }
}
pub struct PortStatusCollector {
    cache: Arc<CachedSnapshot<PortStatusData>>,
    interval: Duration,
    timeout: Duration,
}
impl PortStatusCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (
        Self,
        PortStatusRenderer,
        Arc<CachedSnapshot<PortStatusData>>,
    ) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            PortStatusRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
#[async_trait]
impl Collector for PortStatusCollector {
    fn name(&self) -> &'static str {
        "port_status"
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
        let rows: Vec<Value> = fetch_json(ctx, PORTS_STATUS).await?;
        let had_rows = !rows.is_empty();
        let mut out = BTreeMap::new();
        for value in rows {
            let row: Keyed<Value> = match serde_json::from_value(value) {
                Ok(row) => row,
                Err(error) => {
                    tracing::debug!(
                        collector = "port_status",
                        error = %error,
                        "skipping malformed port status row"
                    );
                    continue;
                }
            };
            let val: Map<String, Value> = match serde_json::from_value(row.val) {
                Ok(val) => val,
                Err(error) => {
                    tracing::debug!(
                        collector = "port_status",
                        error = %error,
                        "skipping malformed port status value"
                    );
                    continue;
                }
            };
            let Some(port) = parse_port_key(&row.key) else {
                continue;
            };
            if let Some(link) =
                as_bool_lenient(field(&val, &["Link", "LinkStatus", "Status", "link"]))
            {
                let full_duplex = as_bool_lenient(field(&val, &["FullDuplexStatus", "FullDuplex"]));
                let speed_mbps = as_u64_lenient(field(&val, &["Speed", "LinkSpeed"]));
                out.insert(
                    port,
                    PortStatusEntry {
                        link,
                        full_duplex,
                        speed_mbps,
                    },
                );
            }
        }
        if had_rows && out.is_empty() {
            return Err(CollectorError::VersionUnsupported(
                "ports_status: no link field resolved".into(),
            ));
        }
        self.cache.store(PortStatusData(out));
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
            collector: "port_status",
            source_type: "qss_switch",
            source_instance: Arc::from("switch"),
            started_at: now,
            submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[test]
    fn status_coercion() {
        let v = serde_json::json!({"Status":"up"});
        assert_eq!(
            as_bool_lenient(field(v.as_object().unwrap_or(&Map::new()), &["Status"])),
            Some(true)
        );
    }

    #[tokio::test]
    async fn malformed_port_status_row_skipped() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        client.with_payload(
            "ports_status",
            br#"[{"key":"1","val":{"Link":"up"}},{"key":"malformed","val":"not an object"},{"key":"2","val":{"LinkStatus":"down"}}]"#.to_vec(),
        );
        let ctx = context(client, temp.path());
        let (collector, _, cache) =
            PortStatusCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let now = ctx.now();

        collector
            .run_cycle(&ctx, &meta(now))
            .await
            .expect("port status cycle");

        let snapshot = cache
            .load_fresh(Duration::from_secs(30))
            .expect("port status snapshot");
        assert_eq!(snapshot.1.0.get(&1).map(|e| e.link), Some(true));
        assert_eq!(snapshot.1.0.get(&2).map(|e| e.link), Some(false));
    }

    #[tokio::test]
    async fn parses_speed_and_duplex_from_fixture() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
        ));
        let ctx = context(client, temp.path());
        let (collector, _, cache) =
            PortStatusCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let now = ctx.now();
        collector
            .run_cycle(&ctx, &meta(now))
            .await
            .expect("port status cycle");
        let snapshot = cache
            .load_fresh(Duration::from_secs(30))
            .expect("port status snapshot");
        let one = snapshot.1.0.get(&1).expect("port 1 present");
        assert!(one.link);
        assert_eq!(one.speed_mbps, Some(10000));
        assert_eq!(one.full_duplex, Some(true));
    }
}
