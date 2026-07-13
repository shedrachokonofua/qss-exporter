//! LACP group collector.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, ObservationPolicy, fetch_json,
    field,
};
use crate::api::endpoints::{LACP_GROUP, LACP_INFO};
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
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LacpInfo {
    #[serde(rename = "StartIndex")]
    pub start_index: Option<u64>,
    #[serde(rename = "MaxPortChannels")]
    pub max_port_channels: Option<u64>,
    #[serde(rename = "MaxPortsPerPortChannel")]
    pub max_ports_per_port_channel: Option<u64>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct LacpGroupValue {
    #[serde(default, rename = "ActiveMembers")]
    pub active_members: Option<Vec<serde_json::Value>>,
    #[serde(default, rename = "StandbyMembers")]
    pub standby_members: Option<Vec<serde_json::Value>>,
    #[serde(default, rename = "AggrMode")]
    pub aggr_mode: Option<i64>,
    #[serde(default, rename = "InterfaceIndex")]
    pub interface_index: Option<i64>,
}

pub(crate) fn parse_lacp_info(bytes: &[u8]) -> Result<LacpInfo, String> {
    super::parse_endpoint(bytes)
}

pub(crate) fn parse_lacp_groups(bytes: &[u8]) -> Result<Vec<Keyed<LacpGroupValue>>, String> {
    super::parse_endpoint(bytes)
}
#[derive(Debug, Clone, Default)]
pub struct Group {
    pub active_members: u64,
    pub standby_members: u64,
    pub aggr_mode: Option<i64>,
    pub interface_index: Option<i64>,
}
#[derive(Debug, Clone, Default)]
pub struct LacpData(pub BTreeMap<u8, Group>);
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct LagLabel {
    lag: String,
}
#[derive(Debug)]
pub struct LacpRenderer {
    cache: Arc<CachedSnapshot<LacpData>>,
    max_age: Duration,
}
impl PromCollector for LacpRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let active = Family::<LagLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let standby = Family::<LagLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let mode = Family::<LagLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (g, v) in &snap.1.0 {
            let l = LagLabel { lag: g.to_string() };
            active.get_or_create(&l).set(v.active_members as f64);
            standby.get_or_create(&l).set(v.standby_members as f64);
            if let Some(m) = v.aggr_mode {
                mode.get_or_create(&l).set(m as f64);
            }
        }
        let d = encoder.encode_descriptor(
            "qss_lacp_active_members",
            "Number of active members in each LACP group",
            None,
            active.metric_type(),
        )?;
        active.encode(d)?;
        let d = encoder.encode_descriptor(
            "qss_lacp_standby_members",
            "Number of standby members in each LACP group",
            None,
            standby.metric_type(),
        )?;
        standby.encode(d)?;
        let d = encoder.encode_descriptor(
            "qss_lacp_aggr_mode",
            "LACP aggregation mode per group",
            None,
            mode.metric_type(),
        )?;
        mode.encode(d)?;
        Ok(())
    }
}
pub struct LacpCollector {
    cache: Arc<CachedSnapshot<LacpData>>,
    interval: Duration,
    timeout: Duration,
}
impl LacpCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, LacpRenderer, Arc<CachedSnapshot<LacpData>>) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            LacpRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
#[async_trait]
impl Collector for LacpCollector {
    fn name(&self) -> &'static str {
        "lacp"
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
        let info: LacpInfo = fetch_json(ctx, LACP_INFO).await?;
        let rows: Vec<Value> = fetch_json(ctx, LACP_GROUP).await?;
        let mut group_count = 0u64;
        let mut out = BTreeMap::new();
        for value in rows {
            let row: Keyed<Value> = match serde_json::from_value(value) {
                Ok(row) => row,
                Err(error) => {
                    tracing::debug!(
                        collector = "lacp",
                        error = %error,
                        "skipping malformed LACP group row"
                    );
                    continue;
                }
            };
            let val: Map<String, Value> = match serde_json::from_value(row.val) {
                Ok(val) => val,
                Err(error) => {
                    tracing::debug!(
                        collector = "lacp",
                        error = %error,
                        "skipping malformed LACP group value"
                    );
                    continue;
                }
            };
            let Some(group) = row
                .key
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|n| *n >= 1 && *n <= 8)
            else {
                continue;
            };
            group_count += 1;
            let count = |names: &[&str]| -> u64 {
                field(&val, names)
                    .and_then(Value::as_array)
                    .map_or(0, |a| a.len() as u64)
            };
            out.insert(
                group,
                Group {
                    active_members: count(&["ActiveMembers"]),
                    standby_members: count(&["StandbyMembers"]),
                    aggr_mode: field(&val, &["AggrMode"]).and_then(Value::as_i64),
                    interface_index: field(&val, &["InterfaceIndex"]).and_then(Value::as_i64),
                },
            );
        }
        if let Some(max) = info.max_port_channels
            && group_count > max
        {
            tracing::warn!(
                groups = group_count,
                max_groups = max,
                "LACP group count exceeds device maximum"
            );
        }
        self.cache.store(LacpData(out));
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
            collector: "lacp",
            source_type: "qss_switch",
            source_instance: Arc::from("switch"),
            started_at: now,
            submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[test]
    fn info_shape() {
        let i: LacpInfo = serde_json::from_str(r#"{"MaxPortChannels":8}"#).unwrap_or_default();
        assert_eq!(i.max_port_channels, Some(8));
    }

    #[tokio::test]
    async fn malformed_lacp_group_row_skipped() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        client.with_payload("lacp_info", br#"{}"#.to_vec());
        client.with_payload(
            "lacp_group",
            br#"[{"key":"1","val":{"ActiveMembers":null,"StandbyMembers":null,"AggrMode":3,"InterfaceIndex":17}},{"key":"malformed","val":"not an object"},{"key":"2","val":{"ActiveMembers":[{},{}],"StandbyMembers":[{}],"AggrMode":5}}]"#.to_vec(),
        );
        let ctx = context(client, temp.path());
        let (collector, _, cache) =
            LacpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let now = ctx.now();

        collector
            .run_cycle(&ctx, &meta(now))
            .await
            .expect("LACP cycle");

        let snapshot = cache
            .load_fresh(Duration::from_secs(30))
            .expect("LACP snapshot");
        assert_eq!(snapshot.1.0.get(&1).map(|g| g.active_members), Some(0));
        assert_eq!(snapshot.1.0.get(&1).and_then(|g| g.aggr_mode), Some(3));
        assert_eq!(snapshot.1.0.get(&2).map(|g| g.active_members), Some(2));
        assert_eq!(snapshot.1.0.get(&2).map(|g| g.standby_members), Some(1));
    }

    #[tokio::test]
    async fn lacp_info_error_is_propagated() {
        use crate::api::ApiError;
        use crate::api::fixtures::FixtureClient;
        use crate::clock::SystemClock;
        use crate::config::Config;
        use prometheus_client::registry::Registry;
        use std::sync::Arc;
        use tempfile::TempDir;

        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        client.with_error("lacp_info", ApiError::HttpStatus(503));
        client.with_payload("lacp_group", b"[]".to_vec());
        let config: Config = toml::from_str(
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
        let mut registry = Registry::default();
        let ctx = CollectorCtx {
            client,
            config,
            clock: Arc::new(SystemClock),
            observations: None,
            state: Arc::new(crate::outputs::state_store::StateStore::new(
                temp.path().join("state"),
            )),
            self_metrics: crate::outputs::prometheus::SelfMetrics::new(&mut registry),
            instance: Arc::from("switch"),
        };
        let (collector, _, _) = LacpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let meta = SnapshotMeta {
            snapshot_id: ulid::Ulid::new(),
            collector: "lacp",
            source_type: "qss_switch",
            source_instance: Arc::from("switch"),
            started_at: ctx.now(),
            submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        };
        assert!(matches!(
            collector.run_cycle(&ctx, &meta).await,
            Err(CollectorError::Source(ApiError::HttpStatus(503)))
        ));
    }
    #[test]
    fn renderer_emits_distinct_per_group_values() {
        use prometheus_client::encoding::text::encode;

        let cache = Arc::new(CachedSnapshot::new());
        let mut data = BTreeMap::new();
        data.insert(
            1,
            Group {
                active_members: 2,
                standby_members: 1,
                aggr_mode: Some(3),
                interface_index: Some(17),
            },
        );
        data.insert(
            2,
            Group {
                active_members: 4,
                standby_members: 0,
                aggr_mode: Some(5),
                interface_index: Some(18),
            },
        );
        cache.store(LacpData(data));

        let renderer = LacpRenderer {
            cache,
            max_age: Duration::from_secs(60),
        };
        let mut registry = Registry::default();
        registry.register_collector(Box::new(renderer));
        let mut output = String::new();
        assert!(encode(&mut output, &registry).is_ok());

        assert!(
            output.contains(r#"qss_lacp_active_members{lag="1"} 2"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_lacp_standby_members{lag="1"} 1"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_lacp_aggr_mode{lag="2"} 5"#),
            "{output}"
        );
    }
}
