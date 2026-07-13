//! QSS system sensor collector.

use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy, fetch_json};
use crate::api::endpoints::SYSTEM_SENSOR;
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::CachedSnapshot;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SensorData {
    #[serde(rename = "CPU")]
    pub cpu: Option<f64>,
    #[serde(rename = "SwitchTemp")]
    pub switch_temp: Option<f64>,
    #[serde(rename = "MaxSwitchTemp")]
    pub max_switch_temp: Option<f64>,
    #[serde(rename = "Fan1Speed")]
    pub fan1_speed: Option<f64>,
    #[serde(rename = "Fan2Speed")]
    pub fan2_speed: Option<f64>,
    #[serde(rename = "Fan3Speed")]
    pub fan3_speed: Option<f64>,
    #[serde(rename = "Fan4Speed")]
    pub fan4_speed: Option<f64>,
    #[serde(rename = "FanCount")]
    pub fan_count: Option<f64>,
    #[serde(rename = "MinFanRpm")]
    pub min_fan_rpm: Option<f64>,
    #[serde(rename = "MaxFanRpm")]
    pub max_fan_rpm: Option<f64>,
    #[serde(rename = "PHY1")]
    pub phy1: Option<f64>,
    #[serde(rename = "PHY2")]
    pub phy2: Option<f64>,
    #[serde(rename = "PHY3")]
    pub phy3: Option<f64>,
    #[serde(rename = "PHY4")]
    pub phy4: Option<f64>,
    #[serde(rename = "PHY5")]
    pub phy5: Option<f64>,
    #[serde(rename = "PHY6")]
    pub phy6: Option<f64>,
    #[serde(rename = "PHY7")]
    pub phy7: Option<f64>,
    #[serde(rename = "PHY8")]
    pub phy8: Option<f64>,
    #[serde(rename = "SYS1")]
    pub sys1: Option<f64>,
    #[serde(rename = "SYS2")]
    pub sys2: Option<f64>,
    #[serde(rename = "SYS3")]
    pub sys3: Option<f64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

pub(crate) fn parse_sensor_data(bytes: &[u8]) -> Result<SensorData, String> {
    super::parse_endpoint(bytes)
}

impl SensorData {
    fn temperatures(&self) -> BTreeMap<String, f64> {
        let mut out = BTreeMap::new();
        if let Some(v) = self.cpu {
            out.insert("cpu".into(), v);
        }
        if let Some(v) = self.switch_temp {
            out.insert("switch".into(), v);
        }
        let phy = [
            self.phy1, self.phy2, self.phy3, self.phy4, self.phy5, self.phy6, self.phy7, self.phy8,
        ];
        for (index, value) in phy.into_iter().enumerate() {
            if let Some(value) = value {
                out.insert(format!("phy{}", index + 1), value);
            }
        }
        let sys = [self.sys1, self.sys2, self.sys3];
        for (index, value) in sys.into_iter().enumerate() {
            if let Some(value) = value {
                out.insert(format!("sys{}", index + 1), value);
            }
        }
        out
    }

    fn fans(&self) -> BTreeMap<String, f64> {
        let values = [
            self.fan1_speed,
            self.fan2_speed,
            self.fan3_speed,
            self.fan4_speed,
        ];
        let count = self.fan_count.unwrap_or(4.0).max(0.0) as usize;
        values
            .into_iter()
            .enumerate()
            .take(count)
            .filter_map(|(i, v)| v.map(|v| ((i + 1).to_string(), v)))
            .collect()
    }
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct SensorLabel {
    sensor: String,
}
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct FanLabel {
    fan: String,
}

#[derive(Debug)]
pub struct SensorRenderer {
    cache: Arc<CachedSnapshot<SensorData>>,
    max_age: Duration,
}
impl PromCollector for SensorRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;
        let temperatures = data.temperatures();
        if !temperatures.is_empty() {
            let family = Family::<SensorLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
            for (sensor, value) in temperatures {
                family.get_or_create(&SensorLabel { sensor }).set(value);
            }
            let desc = encoder.encode_descriptor(
                "qss_temperature_celsius",
                "QSS temperature reading in degrees Celsius",
                None,
                family.metric_type(),
            )?;
            family.encode(desc)?;
        }
        if let Some(value) = data.max_switch_temp {
            let family = Family::<SensorLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
            family
                .get_or_create(&SensorLabel {
                    sensor: "switch".into(),
                })
                .set(value);
            let desc = encoder.encode_descriptor(
                "qss_temperature_max_celsius",
                "Maximum QSS switch temperature in degrees Celsius",
                None,
                family.metric_type(),
            )?;
            family.encode(desc)?;
        }
        let fans = data.fans();
        if !fans.is_empty() {
            let family = Family::<FanLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
            for (fan, value) in fans {
                family.get_or_create(&FanLabel { fan }).set(value);
            }
            let desc = encoder.encode_descriptor(
                "qss_fan_rpm",
                "QSS fan speed in revolutions per minute",
                None,
                family.metric_type(),
            )?;
            family.encode(desc)?;
        }
        for (name, value, help) in [
            ("qss_fan_rpm_min", data.min_fan_rpm, "Minimum QSS fan speed"),
            ("qss_fan_rpm_max", data.max_fan_rpm, "Maximum QSS fan speed"),
            ("qss_fan_count", data.fan_count, "Number of QSS fans"),
        ] {
            if let Some(value) = value {
                let gauge = Gauge::<f64, std::sync::atomic::AtomicU64>::default();
                gauge.set(value);
                let desc = encoder.encode_descriptor(name, help, None, gauge.metric_type())?;
                gauge.encode(desc)?;
            }
        }
        Ok(())
    }
}

pub struct SensorCollector {
    cache: Arc<CachedSnapshot<SensorData>>,
    interval: Duration,
    timeout: Duration,
}
impl SensorCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, SensorRenderer, Arc<CachedSnapshot<SensorData>>) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            SensorRenderer {
                cache: cache.clone(),
                max_age: interval.saturating_mul(3),
            },
            cache,
        )
    }
}
#[async_trait]
impl Collector for SensorCollector {
    fn name(&self) -> &'static str {
        "sensor"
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
        _meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let data: SensorData = fetch_json(ctx, SYSTEM_SENSOR).await?;
        self.cache.store(data);
        Ok(CycleReport::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn temperatures_maps_cpu_switch_phy_sys() {
        let data: SensorData =
            serde_json::from_str(r#"{"CPU":40,"SwitchTemp":48,"PHY1":33,"PHY3":35,"SYS2":29}"#)
                .unwrap_or_default();
        let temps = data.temperatures();
        assert_eq!(temps.get("cpu"), Some(&40.0));
        assert_eq!(temps.get("switch"), Some(&48.0));
        assert_eq!(temps.get("phy1"), Some(&33.0));
        assert_eq!(temps.get("phy3"), Some(&35.0));
        assert_eq!(temps.get("sys2"), Some(&29.0));
        assert_eq!(temps.get("phy2"), None);
        assert_eq!(temps.len(), 5);
    }

    #[test]
    fn fans_respects_fan_count() {
        let data: SensorData = serde_json::from_str(
            r#"{"FanCount":2,"Fan1Speed":1200,"Fan2Speed":1400,"Fan3Speed":1600}"#,
        )
        .unwrap_or_default();
        let fans = data.fans();
        assert_eq!(fans.len(), 2);
        assert_eq!(fans.get("1"), Some(&1200.0));
        assert_eq!(fans.get("2"), Some(&1400.0));
        assert_eq!(fans.get("3"), None);
    }

    #[test]
    fn fans_defaults_to_four_when_no_count() {
        let data: SensorData =
            serde_json::from_str(r#"{"Fan1Speed":1000,"Fan2Speed":1100}"#).unwrap_or_default();
        let fans = data.fans();
        assert_eq!(fans.len(), 2);
    }

    #[test]
    fn empty_cage_produces_empty_maps() {
        let data: SensorData = serde_json::from_str(r#"{}"#).unwrap_or_default();
        assert!(data.temperatures().is_empty());
        assert!(data.fans().is_empty());
    }
}
