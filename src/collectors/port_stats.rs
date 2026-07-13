//! Port statistics collector.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, ObservationPolicy, fetch_json,
};
use crate::api::endpoints::PORTS_STATISTICS;
use crate::domain::ports::{parse_port_key, port_kind};
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::CachedSnapshot;
use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PortStats {
    #[serde(rename = "RxOctets")]
    pub rx_octets: Option<u64>,
    #[serde(rename = "RxErrors")]
    pub rx_errors: Option<u64>,
    #[serde(rename = "TxOctets")]
    pub tx_octets: Option<u64>,
    #[serde(rename = "FCSErrors")]
    pub fcs_errors: Option<u64>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

pub(crate) fn parse_port_stats(bytes: &[u8]) -> Result<Vec<Keyed<PortStats>>, String> {
    super::parse_endpoint(bytes)
}
#[derive(Debug, Clone, Default)]
pub struct PortStatsData(pub BTreeMap<u8, PortStats>);
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PortLabel {
    port: String,
    kind: String,
}
#[derive(Debug)]
pub struct PortStatsRenderer {
    cache: Arc<CachedSnapshot<PortStatsData>>,
    max_age: Duration,
}
impl PromCollector for PortStatsRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let rx = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let tx = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let re = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let fe = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (port, s) in &snap.1.0 {
            let Some(kind) = port_kind(*port) else {
                continue;
            };
            let label = PortLabel {
                port: port.to_string(),
                kind: kind.as_str().into(),
            };
            if let Some(v) = s.rx_octets {
                rx.get_or_create(&label).set(v as f64);
            }
            if let Some(v) = s.tx_octets {
                tx.get_or_create(&label).set(v as f64);
            }
            if let Some(v) = s.rx_errors {
                re.get_or_create(&label).set(v as f64);
            }
            if let Some(v) = s.fcs_errors {
                fe.get_or_create(&label).set(v as f64);
            }
        }
        for (name, help, fam) in [
            (
                "qss_port_receive_bytes",
                "raw device counter exported as gauge; monotonicity unconfirmed — rate() after flip to counter",
                rx,
            ),
            (
                "qss_port_transmit_bytes",
                "raw device counter exported as gauge; monotonicity unconfirmed — rate() after flip to counter",
                tx,
            ),
            (
                "qss_port_receive_errors",
                "raw device counter exported as gauge; monotonicity unconfirmed — rate() after flip to counter",
                re,
            ),
            (
                "qss_port_fcs_errors",
                "raw device counter exported as gauge; monotonicity unconfirmed — rate() after flip to counter",
                fe,
            ),
        ] {
            let desc = encoder.encode_descriptor(name, help, None, fam.metric_type())?;
            fam.encode(desc)?;
        }
        Ok(())
    }
}
pub struct PortStatsCollector {
    cache: Arc<CachedSnapshot<PortStatsData>>,
    interval: Duration,
    timeout: Duration,
}
impl PortStatsCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, PortStatsRenderer, Arc<CachedSnapshot<PortStatsData>>) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            PortStatsRenderer {
                cache: cache.clone(),
                max_age: interval.saturating_mul(3),
            },
            cache,
        )
    }
}
fn parse_rows(rows: &[Value]) -> BTreeMap<u8, PortStats> {
    let mut data = BTreeMap::new();
    for value in rows {
        let row: Keyed<Value> = match serde_json::from_value(value.clone()) {
            Ok(row) => row,
            Err(error) => {
                tracing::debug!(
                    collector = "port_stats",
                    error = %error,
                    "skipping malformed port statistics row"
                );
                continue;
            }
        };
        let stats: PortStats = match serde_json::from_value(row.val) {
            Ok(stats) => stats,
            Err(error) => {
                tracing::debug!(
                    collector = "port_stats",
                    error = %error,
                    "skipping malformed port statistics value"
                );
                continue;
            }
        };
        if let Some(port) = parse_port_key(&row.key)
            && port_kind(port).is_some()
        {
            data.insert(port, stats);
        }
    }
    data
}
#[async_trait]
impl Collector for PortStatsCollector {
    fn name(&self) -> &'static str {
        "port_stats"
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
        let rows: Vec<Value> = fetch_json(ctx, PORTS_STATISTICS).await?;
        let data = parse_rows(&rows);
        self.cache.store(PortStatsData(data));
        Ok(CycleReport::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stats_parse() {
        let rows: Vec<Value> =
            serde_json::from_str(r#"[{"key":"Port 1","val":{"RxOctets":12}}]"#).unwrap_or_default();
        let data = parse_rows(&rows);
        assert_eq!(data.get(&1).and_then(|s| s.rx_octets), Some(12));
    }

    #[test]
    fn malformed_row_is_skipped() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"key":"Port 1","val":{"RxOctets":12}},{"key":"Port 2","val":{"RxOctets":"bad"}},{"key":"Port 3","val":{"TxOctets":8}}]"#,
        )
        .unwrap_or_default();
        let data = parse_rows(&rows);
        assert_eq!(data.len(), 2);
        assert_eq!(data.get(&1).and_then(|s| s.rx_octets), Some(12));
        assert_eq!(data.get(&3).and_then(|s| s.tx_octets), Some(8));
        assert!(!data.contains_key(&2));
    }
    #[test]
    fn renderer_emits_distinct_per_port_values() {
        use prometheus_client::encoding::text::encode;
        use prometheus_client::registry::Registry;

        let cache = Arc::new(CachedSnapshot::new());
        let mut data = BTreeMap::new();
        data.insert(
            1,
            PortStats {
                rx_octets: Some(111),
                tx_octets: Some(211),
                rx_errors: Some(11),
                fcs_errors: Some(1),
                ..PortStats::default()
            },
        );
        data.insert(
            2,
            PortStats {
                rx_octets: Some(222),
                tx_octets: Some(322),
                rx_errors: Some(22),
                fcs_errors: Some(2),
                ..PortStats::default()
            },
        );
        cache.store(PortStatsData(data));

        let renderer = PortStatsRenderer {
            cache,
            max_age: Duration::from_secs(60),
        };
        let mut registry = Registry::default();
        registry.register_collector(Box::new(renderer));
        let mut output = String::new();
        assert!(encode(&mut output, &registry).is_ok());

        assert!(
            output.contains(r#"qss_port_receive_bytes{port="1",kind="rj45"} 111"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_receive_bytes{port="2",kind="rj45"} 222"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_transmit_bytes{port="1",kind="rj45"} 211"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_transmit_bytes{port="2",kind="rj45"} 322"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_receive_errors{port="1",kind="rj45"} 11"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_receive_errors{port="2",kind="rj45"} 22"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_fcs_errors{port="1",kind="rj45"} 1"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_port_fcs_errors{port="2",kind="rj45"} 2"#),
            "{output}"
        );
    }
}
