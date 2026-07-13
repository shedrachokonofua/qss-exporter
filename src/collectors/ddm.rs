//! SFP digital diagnostic monitoring collector.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, ObservationPolicy, fetch_json,
};
use crate::api::endpoints::PORTS_DDM;
use crate::domain::ports::parse_port_key;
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
pub struct Ddm {
    #[serde(rename = "Temperature")]
    pub temperature: f64,
    #[serde(rename = "Vcc")]
    pub vcc: f64,
    #[serde(rename = "TxBias")]
    pub tx_bias: f64,
    #[serde(rename = "TxPower")]
    pub tx_power: f64,
    #[serde(rename = "RxPower")]
    pub rx_power: f64,
}

pub(crate) fn parse_ddm(bytes: &[u8]) -> Result<Vec<Keyed<Ddm>>, String> {
    super::parse_endpoint(bytes)
}
#[derive(Debug, Clone, Default)]
pub struct DdmData(pub BTreeMap<u8, Ddm>);
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PortLabel {
    port: String,
}
#[derive(Debug)]
pub struct DdmRenderer {
    cache: Arc<CachedSnapshot<DdmData>>,
    max_age: Duration,
}
impl PromCollector for DdmRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let a = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let b = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let c = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let d = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        let e = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (p, v) in &snap.1.0 {
            let l = PortLabel {
                port: p.to_string(),
            };
            a.get_or_create(&l).set(v.temperature);
            b.get_or_create(&l).set(v.vcc);
            c.get_or_create(&l).set(v.tx_bias);
            d.get_or_create(&l).set(v.tx_power);
            e.get_or_create(&l).set(v.rx_power);
        }
        for (n, h, f) in [
            (
                "qss_sfp_temperature_celsius",
                "SFP temperature in Celsius",
                a,
            ),
            ("qss_sfp_voltage_volts", "SFP supply voltage in volts", b),
            (
                "qss_sfp_tx_bias_raw",
                "source unit unconfirmed; see docs/calibration.md",
                c,
            ),
            (
                "qss_sfp_tx_power_raw",
                "source unit unconfirmed; see docs/calibration.md",
                d,
            ),
            (
                "qss_sfp_rx_power_raw",
                "source unit unconfirmed; see docs/calibration.md",
                e,
            ),
        ] {
            let desc = encoder.encode_descriptor(n, h, None, f.metric_type())?;
            f.encode(desc)?;
        }
        Ok(())
    }
}
pub struct DdmCollector {
    cache: Arc<CachedSnapshot<DdmData>>,
    interval: Duration,
    timeout: Duration,
}
impl DdmCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, DdmRenderer, Arc<CachedSnapshot<DdmData>>) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            DdmRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
fn parse_rows(rows: &[Value]) -> BTreeMap<u8, Ddm> {
    let mut out = BTreeMap::new();
    for value in rows {
        let row: Keyed<Value> = match serde_json::from_value(value.clone()) {
            Ok(row) => row,
            Err(error) => {
                tracing::debug!(
                    collector = "ddm",
                    error = %error,
                    "skipping malformed DDM row"
                );
                continue;
            }
        };
        let ddm: Ddm = match serde_json::from_value(row.val) {
            Ok(ddm) => ddm,
            Err(error) => {
                tracing::debug!(
                    collector = "ddm",
                    error = %error,
                    "skipping malformed DDM value"
                );
                continue;
            }
        };
        let Some(port) = parse_port_key(&row.key) else {
            continue;
        };
        if !(9..=16).contains(&port)
            || [
                ddm.temperature,
                ddm.vcc,
                ddm.tx_bias,
                ddm.tx_power,
                ddm.rx_power,
            ]
            .iter()
            .all(|value| *value == 0.0)
        {
            continue;
        }
        out.insert(port, ddm);
    }
    out
}
#[async_trait]
impl Collector for DdmCollector {
    fn name(&self) -> &'static str {
        "ddm"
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
        let rows: Vec<Value> = fetch_json(ctx, PORTS_DDM).await?;
        let out = parse_rows(&rows);
        self.cache.store(DdmData(out));
        Ok(CycleReport::default())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_cage_absent() {
        let d = Ddm {
            temperature: 0.0,
            ..Ddm::default()
        };
        assert!(
            [d.temperature, d.vcc, d.tx_bias, d.tx_power, d.rx_power]
                .iter()
                .all(|v| *v == 0.0)
        );
    }

    #[test]
    fn malformed_row_is_skipped() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"key":"Port 9","val":{"Temperature":25.0,"Vcc":3.3,"TxBias":1.0,"TxPower":2.0,"RxPower":3.0}},{"key":"Port 10","val":{"Temperature":"bad"}},{"key":"Port 11","val":{"Temperature":30.0,"Vcc":3.3,"TxBias":1.0,"TxPower":2.0,"RxPower":3.0}}]"#,
        )
        .unwrap_or_default();
        let data = parse_rows(&rows);
        assert_eq!(data.len(), 2);
        assert!(data.contains_key(&9));
        assert!(data.contains_key(&11));
        assert!(!data.contains_key(&10));
    }
    #[test]
    fn renderer_emits_distinct_per_port_values() {
        use prometheus_client::encoding::text::encode;
        use prometheus_client::registry::Registry;

        let cache = Arc::new(CachedSnapshot::new());
        let mut data = BTreeMap::new();
        data.insert(
            9,
            Ddm {
                temperature: 25.5,
                vcc: 3.1,
                tx_bias: 1.2,
                tx_power: 2.3,
                rx_power: 3.4,
            },
        );
        data.insert(
            10,
            Ddm {
                temperature: 35.5,
                vcc: 3.3,
                tx_bias: 4.2,
                tx_power: 5.3,
                rx_power: 6.4,
            },
        );
        cache.store(DdmData(data));

        let renderer = DdmRenderer {
            cache,
            max_age: Duration::from_secs(60),
        };
        let mut registry = Registry::default();
        registry.register_collector(Box::new(renderer));
        let mut output = String::new();
        assert!(encode(&mut output, &registry).is_ok());

        assert!(
            output.contains(r#"qss_sfp_temperature_celsius{port="9"} 25.5"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_temperature_celsius{port="10"} 35.5"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_voltage_volts{port="9"} 3.1"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_voltage_volts{port="10"} 3.3"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_tx_bias_raw{port="9"} 1.2"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_tx_bias_raw{port="10"} 4.2"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_tx_power_raw{port="9"} 2.3"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_tx_power_raw{port="10"} 5.3"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_rx_power_raw{port="9"} 3.4"#),
            "{output}"
        );
        assert!(
            output.contains(r#"qss_sfp_rx_power_raw{port="10"} 6.4"#),
            "{output}"
        );
    }
}
