//! MAC forwarding database collector and observations.

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, LenientString, LenientU64,
    ObservationPolicy, as_str, as_u64_lenient, enforce_cap, fetch_json, field,
};
use crate::api::endpoints::MAC_FDB;
use crate::domain::identity::derive_observation_id;
use crate::domain::observation::ObservationRecord;
use crate::domain::ports::parse_port_key;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::prometheus::CachedSnapshot;
use crate::outputs::state_store::PrevState;
use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub const FDB_CAP: usize = 4096;
const SOURCE_TYPE: &str = "qss_fdb";
#[derive(Debug, Clone, Default)]
pub struct FdbEntry {
    pub mac: String,
    pub port: Option<u8>,
    pub vlan: Option<u64>,
    pub entry_type: Option<String>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct FdbWireValue {
    #[serde(
        default,
        rename = "MacAddr",
        alias = "Mac",
        alias = "MacAddress",
        alias = "mac"
    )]
    pub mac: Option<LenientString>,
    #[serde(
        default,
        rename = "Port",
        alias = "PortId",
        alias = "Interface",
        alias = "port"
    )]
    pub port: Option<LenientString>,
    #[serde(
        default,
        rename = "Vlan",
        alias = "VlanId",
        alias = "VLAN",
        alias = "vlan"
    )]
    pub vlan: Option<LenientU64>,
    #[serde(default, rename = "Type", alias = "EntryType")]
    pub entry_type: Option<LenientString>,
}

pub(crate) fn parse_fdb(bytes: &[u8]) -> Result<Vec<Keyed<FdbWireValue>>, String> {
    super::parse_endpoint(bytes)
}
impl FdbEntry {
    fn identity(&self) -> String {
        format!(
            "{}|{}",
            self.mac,
            self.vlan.map_or_else(String::new, |v| v.to_string())
        )
    }
    fn content(&self) -> String {
        format!(
            "{}|{}",
            self.port.map_or_else(String::new, |v| v.to_string()),
            self.entry_type.as_deref().unwrap_or("")
        )
    }
}
#[derive(Debug, Clone, Default)]
pub struct FdbData(pub BTreeMap<String, u64>);
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct FdbEntryState {
    port: Option<u8>,
    entry_type: Option<String>,
}
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct FdbState(pub BTreeMap<String, FdbEntryState>);
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PortLabel {
    port: String,
}
#[derive(Debug)]
pub struct FdbRenderer {
    cache: Arc<CachedSnapshot<FdbData>>,
    max_age: Duration,
}
impl PromCollector for FdbRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let family = Family::<PortLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
        for (port, count) in &snap.1.0 {
            family
                .get_or_create(&PortLabel { port: port.clone() })
                .set(*count as f64);
        }
        let desc = encoder.encode_descriptor(
            "qss_mac_table_entries",
            "MAC forwarding entries learned on each switch port",
            None,
            family.metric_type(),
        )?;
        family.encode(desc)?;
        Ok(())
    }
}
pub struct MacFdbCollector {
    cache: Arc<CachedSnapshot<FdbData>>,
    interval: Duration,
    timeout: Duration,
}
impl MacFdbCollector {
    pub fn new(
        interval: Duration,
        timeout: Duration,
    ) -> (Self, FdbRenderer, Arc<CachedSnapshot<FdbData>>) {
        let c = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: c.clone(),
                interval,
                timeout,
            },
            FdbRenderer {
                cache: c.clone(),
                max_age: interval.saturating_mul(3),
            },
            c,
        )
    }
}
fn normalize_mac(value: &str) -> Option<String> {
    let mut hex = String::new();
    for c in value.chars() {
        if c.is_ascii_hexdigit() {
            hex.push(c.to_ascii_lowercase())
        } else if !matches!(c, ':' | '-' | '.' | ' ' | '\t') {
            return None;
        }
    }
    if hex.len() != 12 {
        return None;
    }
    Some(
        hex.as_bytes()
            .chunks(2)
            .filter_map(|pair| std::str::from_utf8(pair).ok())
            .collect::<Vec<_>>()
            .join(":"),
    )
}
fn parse_port_value(value: Option<&Value>) -> Option<u8> {
    as_str(value)
        .and_then(parse_port_key)
        .or_else(|| as_u64_lenient(value).and_then(|port| u8::try_from(port).ok()))
}
fn parse_rows(rows: &[Value]) -> (Vec<FdbEntry>, bool) {
    let mut entries = Vec::new();
    let mut partial = false;
    for row in rows {
        let Some(obj) = row.as_object() else {
            partial = true;
            continue;
        };
        let Some(val) = obj.get("val").and_then(Value::as_object) else {
            partial = true;
            continue;
        };
        let Some(mac) =
            as_str(field(val, &["MacAddr", "Mac", "MacAddress", "mac"])).and_then(normalize_mac)
        else {
            partial = true;
            continue;
        };
        let port = parse_port_value(field(val, &["Port", "PortId", "Interface", "port"]));
        let vlan = as_u64_lenient(field(val, &["Vlan", "VlanId", "VLAN", "vlan"]));
        let entry_type = as_str(field(val, &["Type", "EntryType"]))
            .map(|s| s.chars().filter(|c| !c.is_control()).take(64).collect());
        entries.push(FdbEntry {
            mac,
            port,
            vlan,
            entry_type,
        });
    }
    (entries, partial)
}
fn observation(
    meta: &SnapshotMeta,
    now: chrono::DateTime<chrono::Utc>,
    entry: &FdbEntry,
) -> ObservationRecord {
    let key = entry.identity();
    let mut attrs = Map::new();
    if let Some(v) = entry.vlan {
        attrs.insert("vlan".into(), Value::Number(v.into()));
    }
    if let Some(v) = &entry.entry_type {
        attrs.insert("entry_type".into(), Value::String(v.clone()));
    }
    ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id: derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "fdb_entry",
            &meta.snapshot_id.to_string(),
            &key,
            &entry.content(),
        ),
        snapshot_id: meta.snapshot_id.to_string(),
        source_instance: meta.source_instance.clone(),
        source_type: SOURCE_TYPE,
        kind: "fdb_entry",
        event: None,
        ip_address: None,
        mac_address: Some(entry.mac.clone()),
        hostname: None,
        interface: entry.port.map(|p| format!("port{p}")),
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "supporting".into(),
        attributes: attrs,
    }
}
fn event(
    meta: &SnapshotMeta,
    now: chrono::DateTime<chrono::Utc>,
    name: &'static str,
    key: &str,
    entry: Option<&FdbEntry>,
) -> ObservationRecord {
    let mut attrs = Map::new();
    if let Some(e) = entry {
        attrs.insert("mac".into(), Value::String(e.mac.clone()));
        if let Some(p) = e.port {
            attrs.insert("port".into(), Value::String(p.to_string()));
        }
    }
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
        ip_address: None,
        mac_address: entry.map(|e| e.mac.clone()),
        hostname: None,
        interface: entry.and_then(|e| e.port.map(|p| format!("port{p}"))),
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "supporting".into(),
        attributes: attrs,
    }
}
fn moved_event(
    meta: &SnapshotMeta,
    now: chrono::DateTime<chrono::Utc>,
    key: &str,
    previous: &FdbEntryState,
    current: &FdbEntry,
) -> ObservationRecord {
    let mut record = event(meta, now, "fdb_entry_moved", key, Some(current));
    record.attributes.insert(
        "prior_port".into(),
        previous
            .port
            .map_or(Value::Null, |port| Value::String(port.to_string())),
    );
    record.attributes.insert(
        "new_port".into(),
        current
            .port
            .map_or(Value::Null, |port| Value::String(port.to_string())),
    );
    record
}
fn select_baseline(
    previous: Option<&PrevState<FdbState>>,
    status: SnapshotStatus,
    partial: bool,
) -> Option<&BTreeMap<String, FdbEntryState>> {
    previous
        .filter(|p| {
            !partial && status == SnapshotStatus::Complete && p.status == SnapshotStatus::Complete
        })
        .map(|p| &p.data.0)
}

fn port_changed(previous: &FdbEntryState, current: &FdbEntry) -> bool {
    previous.port != current.port
}
#[async_trait]
impl Collector for MacFdbCollector {
    fn name(&self) -> &'static str {
        "mac_fdb"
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
        let rows: Vec<Value> = fetch_json(ctx, MAC_FDB).await?;
        let (entries, partial) = parse_rows(&rows);
        let now = ctx.now();
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut current = BTreeMap::new();
        for e in &entries {
            let label = e
                .port
                .map_or_else(|| "other".to_string(), |p| p.to_string());
            *counts.entry(label).or_default() += 1;
            current.insert(
                e.identity(),
                FdbEntryState {
                    port: e.port,
                    entry_type: e.entry_type.clone(),
                },
            );
        }
        self.cache.store(FdbData(counts));
        let prev = ctx.state.load::<FdbState>(self.name());
        let baseline = select_baseline(prev.as_ref(), meta.status, partial);
        let mut records = entries
            .iter()
            .map(|e| (e.identity(), observation(meta, now, e)))
            .collect::<Vec<_>>();
        if let Some(base) = baseline {
            for e in &entries {
                let key = e.identity();
                match base.get(&key) {
                    None => records.push((
                        key.clone(),
                        event(meta, now, "fdb_entry_appeared", &key, Some(e)),
                    )),
                    Some(old) if port_changed(old, e) => {
                        records.push((key.clone(), moved_event(meta, now, &key, old, e)))
                    }
                    _ => {}
                }
            }
            for key in base.keys().filter(|k| !current.contains_key(*k)) {
                records.push((
                    key.clone(),
                    event(meta, now, "fdb_entry_disappeared", key, None),
                ));
            }
        }
        enforce_cap(
            &mut records,
            FDB_CAP,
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
                    data: FdbState(current),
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
    use crate::api::fixtures::FixtureClient;
    use crate::clock::FakeClock;
    use crate::config::Config;
    use crate::outputs::delivery_files::WriteRequest;
    use crate::outputs::observations::DeliveryHandle;
    use crate::outputs::prometheus::SelfMetrics;
    use crate::outputs::state_store::StateStore;
    use prometheus_client::registry::Registry;
    use std::path::Path;
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    fn context(
        client: Arc<FixtureClient>,
        state_dir: &Path,
        observations: Option<DeliveryHandle>,
    ) -> CollectorCtx {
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
            observations,
            state: Arc::new(StateStore::new(state_dir.to_path_buf())),
            self_metrics: SelfMetrics::new(&mut registry),
            instance: Arc::from("switch"),
        }
    }

    fn meta(now: chrono::DateTime<chrono::Utc>) -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: ulid::Ulid::new(),
            collector: "mac_fdb",
            source_type: SOURCE_TYPE,
            source_instance: Arc::from("switch"),
            started_at: now,
            submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[test]
    fn normalize() {
        assert_eq!(
            normalize_mac("AA-BB-CC-DD-EE-FF").as_deref(),
            Some("aa:bb:cc:dd:ee:ff")
        );
        assert!(normalize_mac("bad").is_none());
    }
    #[test]
    fn malformed_is_partial() {
        let (e, p) = parse_rows(&[serde_json::json!({"val":{"Mac":"bad"}})]);
        assert!(e.is_empty() && p);
    }
    #[test]
    fn numeric_port_is_parsed() {
        let rows = [serde_json::json!({
            "key": "1",
            "val": {"Mac": "AA:BB:CC:DD:EE:FF", "Port": 1}
        })];
        let (entries, partial) = parse_rows(&rows);
        assert!(!partial);
        assert_eq!(entries[0].port, Some(1));
    }

    #[test]
    fn partial_snapshot_skips_transition_baseline() {
        let previous = PrevState {
            snapshot_id: "snapshot".to_string(),
            completed_at: chrono::Utc::now(),
            status: SnapshotStatus::Complete,
            data: FdbState(BTreeMap::from([(
                "aa:bb:cc:dd:ee:ff|1".to_string(),
                FdbEntryState {
                    port: Some(1),
                    entry_type: Some("dynamic".to_string()),
                },
            )])),
        };
        assert!(select_baseline(Some(&previous), SnapshotStatus::Complete, true).is_none());
        assert!(select_baseline(Some(&previous), SnapshotStatus::Complete, false).is_some());
    }

    #[test]
    fn entry_type_change_does_not_emit_move() {
        let previous = FdbEntryState {
            port: Some(1),
            entry_type: Some("dynamic".to_string()),
        };
        let current = FdbEntry {
            mac: "aa:bb:cc:dd:ee:ff".to_string(),
            port: Some(1),
            vlan: Some(1),
            entry_type: Some("static".to_string()),
        };
        assert!(!port_changed(&previous, &current));
        let moved = FdbEntry {
            port: Some(2),
            ..current
        };
        assert!(port_changed(&previous, &moved));
    }

    #[tokio::test]
    async fn fdb_move_event_has_port_attributes() {
        let temp = TempDir::new().expect("temp directory");
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        let payload_port_1 =
            br#"[{"key":"1","val":{"Mac":"AA:BB:CC:DD:EE:FF","Port":"1","Vlan":10}}]"#;
        client.with_payload("mac_fdb", payload_port_1.to_vec());
        let (tx, mut rx) = mpsc::channel::<WriteRequest>(2);
        let responder = tokio::spawn(async move {
            let mut batches = Vec::new();
            while let Some(request) = rx.recv().await {
                batches.push(request.records);
                let _ = request.reply.send(Ok(()));
                if batches.len() == 2 {
                    break;
                }
            }
            batches
        });
        let ctx = context(
            client.clone(),
            temp.path(),
            Some(DeliveryHandle::new(tx, Duration::from_secs(1))),
        );
        let (collector, _, _) =
            MacFdbCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        let first_meta = meta(ctx.now());
        collector
            .run_cycle(&ctx, &first_meta)
            .await
            .expect("first FDB cycle");

        let payload_port_2 =
            br#"[{"key":"2","val":{"Mac":"AA:BB:CC:DD:EE:FF","Port":"2","Vlan":10}}]"#;
        client.with_payload("mac_fdb", payload_port_2.to_vec());
        let second_meta = meta(ctx.now());
        collector
            .run_cycle(&ctx, &second_meta)
            .await
            .expect("second FDB cycle");

        let batches = responder.await.expect("delivery responder");
        let moved = batches[1]
            .iter()
            .find(|record| record.event == Some("fdb_entry_moved"))
            .expect("move event");
        assert_eq!(moved.attributes["prior_port"], serde_json::json!("1"));
        assert_eq!(moved.attributes["new_port"], serde_json::json!("2"));
    }
}
