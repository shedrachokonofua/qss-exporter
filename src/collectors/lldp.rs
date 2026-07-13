//! LLDP neighbour collector and topology observations.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy, enforce_cap,
    fetch_json,
};
use crate::api::endpoints::LLDP_NEIGHBORS;
use crate::domain::identity::derive_observation_id;
use crate::domain::observation::ObservationRecord;
use crate::domain::ports::parse_port_key;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::prometheus::CachedSnapshot;
use crate::outputs::state_store::PrevState;
use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeMetric};
use prometheus_client::metrics::gauge::Gauge;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub const LLDP_CAP: usize = 16;
const SOURCE_TYPE: &str = "qss_lldp";
#[derive(Debug, Clone, Default)]
pub struct Neighbor {
    pub local_port: u8,
    pub chassis_id: String,
    pub port_id: String,
    pub port_description: Option<String>,
    pub system_name: Option<String>,
    pub system_description: Option<String>,
    pub system_capabilities: Option<i64>,
    pub management_address: Option<String>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct LldpWireNeighbor {
    #[serde(rename = "ChassisId")]
    pub chassis_id: String,
    #[serde(rename = "PortId")]
    pub port_id: String,
    #[serde(rename = "PortDescription")]
    pub port_description: Option<String>,
    #[serde(rename = "SystemName")]
    pub system_name: Option<String>,
    #[serde(rename = "SystemDescription")]
    pub system_description: Option<String>,
    #[serde(rename = "SystemCapabilities")]
    pub system_capabilities: Option<i64>,
    #[serde(rename = "ManagementAddress")]
    pub management_address: Option<String>,
}

pub(crate) fn parse_lldp_neighbors(
    bytes: &[u8],
) -> Result<Vec<super::Keyed<LldpWireNeighbor>>, String> {
    super::parse_endpoint(bytes)
}
impl Neighbor {
    fn identity(&self) -> String {
        format!("{}|{}|{}", self.local_port, self.chassis_id, self.port_id)
    }
    fn content(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.port_description.as_deref().unwrap_or(""),
            self.system_name.as_deref().unwrap_or(""),
            self.system_description.as_deref().unwrap_or(""),
            self.system_capabilities
                .map_or_else(String::new, |v| v.to_string()),
            self.management_address.as_deref().unwrap_or("")
        )
    }
}
#[derive(Debug, Clone, Default)]
pub struct LldpData {
    pub count: u64,
}
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct LldpState(pub BTreeMap<String, String>);
fn clean(s: Option<&str>) -> Option<String> {
    s.map(|s| {
        s.chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect::<String>()
    })
    .filter(|s| !s.is_empty())
}
fn parse_rows(rows: &[Value]) -> (Vec<Neighbor>, bool) {
    let mut out = Vec::new();
    let mut partial = false;
    for value in rows {
        let Some(obj) = value.as_object() else {
            partial = true;
            continue;
        };
        let Some(key) = obj
            .get("key")
            .and_then(Value::as_str)
            .and_then(parse_port_key)
        else {
            partial = true;
            continue;
        };
        let Some(val) = obj.get("val").and_then(Value::as_object) else {
            partial = true;
            continue;
        };
        let Some(chassis) = val
            .get("ChassisId")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            partial = true;
            continue;
        };
        let Some(port) = val
            .get("PortId")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            partial = true;
            continue;
        };
        out.push(Neighbor {
            local_port: key,
            chassis_id: clean(Some(&chassis)).unwrap_or_default(),
            port_id: clean(Some(&port)).unwrap_or_default(),
            port_description: clean(val.get("PortDescription").and_then(Value::as_str)),
            system_name: clean(val.get("SystemName").and_then(Value::as_str)),
            system_description: clean(val.get("SystemDescription").and_then(Value::as_str)),
            system_capabilities: val.get("SystemCapabilities").and_then(Value::as_i64),
            management_address: clean(val.get("ManagementAddress").and_then(Value::as_str)),
        });
    }
    (out, partial)
}
#[derive(Debug)]
pub struct LldpRenderer {
    cache: Arc<CachedSnapshot<LldpData>>,
    max_age: Duration,
}
impl PromCollector for LldpRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let gauge = Gauge::<f64, std::sync::atomic::AtomicU64>::default();
        gauge.set(snap.1.count as f64);
        let d = encoder.encode_descriptor(
            "qss_lldp_neighbor_count",
            "Total number of LLDP neighbours",
            None,
            gauge.metric_type(),
        )?;
        gauge.encode(d)?;
        Ok(())
    }
}
pub struct LldpCollector {
    cache: Arc<CachedSnapshot<LldpData>>,
    interval: Duration,
    timeout: Duration,
}
impl LldpCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, LldpRenderer, Arc<CachedSnapshot<LldpData>>) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            LldpRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
fn topology(
    meta: &SnapshotMeta,
    now: chrono::DateTime<chrono::Utc>,
    n: &Neighbor,
) -> ObservationRecord {
    let key = n.identity();
    let content = n.content();
    let mut attrs = Map::new();
    for (k, v) in [
        ("chassis_id", n.chassis_id.clone()),
        ("port_id", n.port_id.clone()),
    ] {
        attrs.insert(k.into(), Value::String(v));
    }
    if let Some(v) = &n.port_description {
        attrs.insert("port_description".into(), Value::String(v.clone()));
    }
    if let Some(v) = &n.system_description {
        attrs.insert("system_description".into(), Value::String(v.clone()));
    }
    if let Some(v) = n.system_capabilities {
        attrs.insert("system_capabilities".into(), Value::Number(v.into()));
    }
    ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id: derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "topology",
            &meta.snapshot_id.to_string(),
            &key,
            &content,
        ),
        snapshot_id: meta.snapshot_id.to_string(),
        source_instance: meta.source_instance.clone(),
        source_type: SOURCE_TYPE,
        kind: "topology",
        event: None,
        ip_address: n.management_address.clone(),
        mac_address: None,
        hostname: n.system_name.clone(),
        interface: Some(format!("port{}", n.local_port)),
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "strong".into(),
        attributes: attrs,
    }
}
fn event(
    meta: &SnapshotMeta,
    now: chrono::DateTime<chrono::Utc>,
    name: &'static str,
    key: &str,
    n: Option<&Neighbor>,
    attrs: Map<String, Value>,
) -> ObservationRecord {
    ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id: derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            key,
            name,
        ),
        snapshot_id: meta.snapshot_id.to_string(),
        source_instance: meta.source_instance.clone(),
        source_type: SOURCE_TYPE,
        kind: "event",
        event: Some(name),
        ip_address: n.and_then(|n| n.management_address.clone()),
        mac_address: None,
        hostname: n.and_then(|n| n.system_name.clone()),
        interface: n.map(|n| format!("port{}", n.local_port)),
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "strong".into(),
        attributes: attrs,
    }
}
fn select_baseline(
    previous: Option<&PrevState<LldpState>>,
    status: SnapshotStatus,
    partial: bool,
) -> Option<&BTreeMap<String, String>> {
    previous
        .filter(|p| {
            !partial && status == SnapshotStatus::Complete && p.status == SnapshotStatus::Complete
        })
        .map(|p| &p.data.0)
}
#[async_trait]
impl Collector for LldpCollector {
    fn name(&self) -> &'static str {
        "lldp"
    }
    fn interval(&self) -> Duration {
        self.interval
    }
    fn timeout(&self) -> Duration {
        self.timeout
    }
    fn source_type(&self) -> Option<&'static str> {
        Some(SOURCE_TYPE)
    }
    fn observation_policy(&self) -> ObservationPolicy {
        ObservationPolicy::EveryCycle
    }
    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let rows: Vec<Value> = fetch_json(ctx, LLDP_NEIGHBORS).await?;
        let (neighbors, partial) = parse_rows(&rows);
        let now = ctx.now();
        self.cache.store(LldpData {
            count: neighbors.len() as u64,
        });
        let prev = ctx.state.load::<LldpState>(self.name());
        let baseline = select_baseline(prev.as_ref(), meta.status, partial);
        let mut current = BTreeMap::new();
        let mut records: Vec<(String, ObservationRecord)> = Vec::new();
        for n in &neighbors {
            let key = n.identity();
            let content = n.content();
            current.insert(key.clone(), content.clone());
            records.push((key.clone(), topology(meta, now, n)));
            if let Some(base) = baseline {
                match base.get(&key) {
                    None => records.push((
                        key.clone(),
                        event(
                            meta,
                            now,
                            "lldp_neighbor_appeared",
                            &key,
                            Some(n),
                            Map::new(),
                        ),
                    )),
                    Some(old) if old != &content => records.push((
                        key.clone(),
                        event(
                            meta,
                            now,
                            "lldp_neighbor_changed",
                            &key,
                            Some(n),
                            Map::new(),
                        ),
                    )),
                    _ => {}
                }
            }
        }
        if let Some(base) = baseline {
            for key in base.keys().filter(|k| !current.contains_key(*k)) {
                let port = key
                    .split('|')
                    .next()
                    .and_then(|s| s.parse::<u8>().ok())
                    .map(|p| Neighbor {
                        local_port: p,
                        ..Neighbor::default()
                    });
                records.push((
                    key.clone(),
                    event(
                        meta,
                        now,
                        "lldp_neighbor_disappeared",
                        key,
                        port.as_ref(),
                        Map::new(),
                    ),
                ));
            }
        }
        enforce_cap(
            &mut records,
            LLDP_CAP,
            self.name(),
            &ctx.self_metrics,
            meta,
            now,
        );
        let records = records
            .into_iter()
            .map(|(_, record)| record)
            .collect::<Vec<_>>();
        let output_meta = if partial {
            meta.partial()
        } else {
            meta.clone()
        };
        ctx.submit(output_meta, records.clone()).await?;
        if !partial && meta.status == SnapshotStatus::Complete {
            ctx.store_state(
                self.name(),
                &PrevState {
                    snapshot_id: meta.snapshot_id.to_string(),
                    completed_at: now,
                    status: SnapshotStatus::Complete,
                    data: LldpState(current),
                },
            );
        }
        Ok(CycleReport {
            records_emitted: records.len(),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_row_partial() {
        let (v, p) = parse_rows(&[serde_json::json!({"key":"1","val":{}})]);
        assert!(v.is_empty() && p);
    }
    #[test]
    fn identity() {
        let n = Neighbor {
            local_port: 9,
            chassis_id: "c".into(),
            port_id: "p".into(),
            ..Neighbor::default()
        };
        assert_eq!(n.identity(), "9|c|p");
    }
    #[test]
    fn partial_snapshot_skips_transition_baseline() {
        let previous = PrevState {
            snapshot_id: "snapshot".to_string(),
            completed_at: chrono::Utc::now(),
            status: SnapshotStatus::Complete,
            data: LldpState(BTreeMap::from([(
                "1|chassis|port".to_string(),
                "content".to_string(),
            )])),
        };
        assert!(select_baseline(Some(&previous), SnapshotStatus::Complete, true).is_none());
        assert!(select_baseline(Some(&previous), SnapshotStatus::Complete, false).is_some());
    }
}
