//! Device identity collector.

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy, fetch_json};
use crate::api::endpoints::{ABOUT, SYSTEM_BOARD, SYSTEM_INFO};
use crate::domain::identity::derive_observation_id;
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::prometheus::CachedSnapshot;
use crate::outputs::state_store::PrevState;
use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct About {
    #[serde(rename = "Hostname")]
    pub hostname: Option<String>,
    #[serde(rename = "Model")]
    pub model: Option<String>,
    #[serde(rename = "Product")]
    pub product: Option<String>,
    #[serde(rename = "ApiVersion")]
    pub api_version: Option<String>,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Board {
    #[serde(rename = "MacAddr")]
    pub mac: Option<String>,
    #[serde(rename = "SerialNumber")]
    pub serial: Option<String>,
    #[serde(rename = "ChipId")]
    pub chip: Option<String>,
    #[serde(rename = "Model")]
    pub model: Option<String>,
    #[serde(rename = "Product")]
    pub product: Option<String>,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Info {
    pub hostname: Option<String>,
    pub mac: Option<String>,
}

pub(crate) fn parse_about(bytes: &[u8]) -> Result<About, String> {
    super::parse_endpoint(bytes)
}

pub(crate) fn parse_board(bytes: &[u8]) -> Result<Board, String> {
    super::parse_endpoint(bytes)
}

pub(crate) fn parse_info(bytes: &[u8]) -> Result<Info, String> {
    super::parse_endpoint(bytes)
}
#[derive(Debug, Clone, Default)]
pub struct DeviceData {
    pub hostname: String,
    pub model: String,
    pub product: String,
    pub chip: String,
    pub api_version: String,
    pub serial: String,
    pub mac: String,
}
fn clean(s: Option<String>) -> String {
    s.unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect()
}
fn mac(s: &str) -> String {
    let h = s
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase();
    if h.len() != 12 {
        return s.to_ascii_lowercase();
    }
    h.as_bytes()
        .chunks(2)
        .map(|x| std::str::from_utf8(x).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(":")
}
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct DeviceLabels {
    hostname: String,
    model: String,
    product: String,
    chip: String,
    api_version: String,
}
#[derive(Debug)]
pub struct DeviceRenderer {
    cache: Arc<CachedSnapshot<DeviceData>>,
    max_age: Duration,
}
impl PromCollector for DeviceRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let d = &snap.1;
        let family = Family::<DeviceLabels, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        family
            .get_or_create(&DeviceLabels {
                hostname: d.hostname.clone(),
                model: d.model.clone(),
                product: d.product.clone(),
                chip: d.chip.clone(),
                api_version: d.api_version.clone(),
            })
            .set(1.0);
        let desc = encoder.encode_descriptor(
            "qss_device_info",
            "QSS switch identity information",
            None,
            family.metric_type(),
        )?;
        family.encode(desc)?;
        Ok(())
    }
}
pub struct DeviceInfoCollector {
    cache: Arc<CachedSnapshot<DeviceData>>,
    interval: Duration,
    timeout: Duration,
}
impl DeviceInfoCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, DeviceRenderer, Arc<CachedSnapshot<DeviceData>>) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            DeviceRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
fn record(
    meta: &SnapshotMeta,
    now: chrono::DateTime<chrono::Utc>,
    d: &DeviceData,
    event: Option<&'static str>,
    content: &str,
) -> ObservationRecord {
    let id = derive_observation_id(
        &meta.source_instance,
        "qss_switch",
        "device",
        &meta.snapshot_id.to_string(),
        &d.serial,
        content,
    );
    let mut attrs = serde_json::Map::new();
    attrs.insert("serial".into(), serde_json::json!(d.serial));
    attrs.insert("model".into(), serde_json::json!(d.model));
    attrs.insert("product".into(), serde_json::json!(d.product));
    attrs.insert("chip".into(), serde_json::json!(d.chip));
    attrs.insert("api_version".into(), serde_json::json!(d.api_version));
    ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id: id,
        snapshot_id: meta.snapshot_id.to_string(),
        source_instance: meta.source_instance.clone(),
        source_type: "qss_switch",
        kind: "device",
        event,
        ip_address: None,
        mac_address: (!d.mac.is_empty()).then(|| d.mac.clone()),
        hostname: (!d.hostname.is_empty()).then(|| d.hostname.clone()),
        interface: None,
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "authoritative".into(),
        attributes: attrs,
    }
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct DeviceState {
    content: String,
    mac: String,
    hostname: String,
}
#[async_trait]
impl Collector for DeviceInfoCollector {
    fn name(&self) -> &'static str {
        "device_info"
    }
    fn interval(&self) -> Duration {
        self.interval
    }
    fn timeout(&self) -> Duration {
        self.timeout
    }
    fn source_type(&self) -> Option<&'static str> {
        Some("qss_switch")
    }
    fn observation_policy(&self) -> ObservationPolicy {
        ObservationPolicy::EveryCycle
    }
    #[allow(clippy::collapsible_if)]
    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let about: About = fetch_json(ctx, ABOUT).await?;
        let board: Board = fetch_json(ctx, SYSTEM_BOARD).await?;
        let info: Info = fetch_json(ctx, SYSTEM_INFO).await?;
        let d = DeviceData {
            hostname: clean(about.hostname.or(info.hostname)),
            model: clean(board.model.or(about.model)),
            product: clean(board.product.or(about.product)),
            chip: clean(board.chip),
            api_version: clean(about.api_version),
            serial: clean(board.serial),
            mac: mac(&clean(board.mac.or(info.mac))),
        };
        if d.serial.is_empty() {
            return Err(CollectorError::Parse("device_info: missing serial".into()));
        }
        let content = format!(
            "{}|{}|{}|{}|{}|{}",
            d.mac, d.hostname, d.model, d.product, d.chip, d.api_version
        );
        self.cache.store(d.clone());
        let now = ctx.now();
        let previous = ctx.state.load::<DeviceState>(self.name());
        let mut records = vec![record(meta, now, &d, None, &content)];
        if meta.status == SnapshotStatus::Complete {
            if let Some(prev) = previous
                .as_ref()
                .filter(|p| p.status == SnapshotStatus::Complete)
            {
                if prev.data.content != content {
                    let mut event = record(
                        meta,
                        now,
                        &d,
                        Some("device_identity_changed"),
                        &format!("event|{content}"),
                    );
                    event
                        .attributes
                        .insert("previous_mac".into(), serde_json::json!(prev.data.mac));
                    event.attributes.insert(
                        "previous_hostname".into(),
                        serde_json::json!(prev.data.hostname),
                    );
                    records.push(event);
                }
            }
        }
        ctx.submit(meta.clone(), records.clone()).await?;
        if meta.status == SnapshotStatus::Complete {
            ctx.store_state(
                self.name(),
                &PrevState {
                    snapshot_id: meta.snapshot_id.to_string(),
                    completed_at: now,
                    status: SnapshotStatus::Complete,
                    data: DeviceState {
                        content,
                        mac: d.mac.clone(),
                        hostname: d.hostname.clone(),
                    },
                },
            );
        }
        Ok(CycleReport {
            records_emitted: records.len(),
        })
    }
}
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    #[test]
    fn normalize_mac() {
        assert_eq!(mac("AA-BB-CC-DD-EE-FF"), "aa:bb:cc:dd:ee:ff");
    }
    #[test]
    fn sanitize() {
        assert_eq!(clean(Some("a\n\u{7f}b".into())), "ab");
    }
    #[tokio::test]
    async fn state_is_not_stored_when_submit_fails() {
        use crate::api::fixtures::FixtureClient;
        use crate::clock::FakeClock;
        use crate::config::Config;
        use crate::outputs::observations::DeliveryHandle;
        use prometheus_client::registry::Registry;
        use std::sync::atomic::AtomicBool;
        use tempfile::TempDir;

        let temp = TempDir::new().expect("temp directory");
        for (name, payload) in [
            (
                "about.json",
                r#"{"Hostname":"switch","Model":"model","Product":"product","ApiVersion":"v2"}"#,
            ),
            (
                "system_board.json",
                r#"{"MacAddr":"AA:BB:CC:DD:EE:FF","SerialNumber":"serial","ChipId":"chip"}"#,
            ),
            (
                "system_info.json",
                r#"{"hostname":"switch","mac":"AA:BB:CC:DD:EE:FF"}"#,
            ),
        ] {
            std::fs::write(temp.path().join(name), payload).expect("fixture write");
        }
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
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
        let now = chrono::Utc::now();
        let clock = Arc::new(FakeClock::new(now));
        let mut registry = Registry::default();
        let self_metrics = crate::outputs::prometheus::SelfMetrics::new(&mut registry);
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(rx);
        let ctx = CollectorCtx {
            client,
            config,
            clock,
            observations: Some(DeliveryHandle::new(tx, Duration::from_secs(1))),
            state: Arc::new(crate::outputs::state_store::StateStore::new(
                temp.path().join("state"),
            )),
            self_metrics,
            instance: Arc::from("switch"),
        };
        let (collector, _, _) =
            DeviceInfoCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        let meta = SnapshotMeta {
            snapshot_id: ulid::Ulid::new(),
            collector: "device_info",
            source_type: "qss_switch",
            source_instance: Arc::from("switch"),
            started_at: now,
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        };
        assert!(matches!(
            collector.run_cycle(&ctx, &meta).await,
            Err(CollectorError::Write(_))
        ));
        assert!(!temp.path().join("state/device_info.json").exists());
    }
}
