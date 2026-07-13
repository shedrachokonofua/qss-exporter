//! Collector framework and shared runtime context.

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::api::endpoints::Endpoint;
use crate::api::{ApiClient, ApiError};
use crate::clock::Clock;
use crate::config::Config;
use crate::domain::identity::derive_observation_id;
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::SnapshotMeta;
use crate::error::ErrorClass;
use crate::outputs::observations::{DeliveryHandle, WriteError};
use crate::outputs::prometheus::{CollectorLabels, DataAgeRender, SelfMetrics};
use crate::outputs::state_store::{PrevState, StateStore};

pub mod cable;
pub mod ddm;
pub mod device_info;
pub mod fec;
pub mod lacp;
pub mod lldp;
pub mod mac_fdb;
pub mod port_stats;
pub mod port_status;
pub mod sensor;
pub mod syslog;

/// Builds all enabled collectors and registers their scrape-time renderers.
#[allow(clippy::too_many_arguments)]
pub fn build_collectors(
    config: &Config,
    _client: Arc<dyn ApiClient>,
    _clock: Arc<dyn Clock>,
    _observations: Option<DeliveryHandle>,
    _state: Arc<StateStore>,
    _self_metrics: SelfMetrics,
    registry: &mut prometheus_client::registry::Registry,
    data_age: &mut DataAgeRender,
) -> Vec<Arc<dyn Collector>> {
    let mut collectors: Vec<Arc<dyn Collector>> = Vec::new();
    macro_rules! register {
        ($cfg:expr, $module:ident, $type:ident) => {{
            if $cfg.enabled {
                let (collector, renderer, snapshot) =
                    $module::$type::new($cfg.interval, $cfg.timeout);
                registry.register_collector(Box::new(renderer));
                data_age.add(collector.name(), snapshot);
                collectors.push(Arc::new(collector));
            }
        }};
    }
    register!(
        config.collectors.device_info,
        device_info,
        DeviceInfoCollector
    );
    register!(config.collectors.sensor, sensor, SensorCollector);
    register!(config.collectors.port_stats, port_stats, PortStatsCollector);
    register!(
        config.collectors.port_status,
        port_status,
        PortStatusCollector
    );
    register!(config.collectors.ddm, ddm, DdmCollector);
    register!(config.collectors.cable, cable, CableCollector);
    register!(config.collectors.fec, fec, FecCollector);
    register!(config.collectors.lacp, lacp, LacpCollector);
    register!(config.collectors.lldp, lldp, LldpCollector);
    register!(config.collectors.mac_fdb, mac_fdb, MacFdbCollector);
    if config.collectors.syslog.enabled {
        let (collector, renderer) = syslog::SyslogCollector::new(
            &config.collectors.syslog,
            config.observations.staging_suffix.clone(),
            config.observations.sealed_suffix.clone(),
        );
        registry.register_collector(Box::new(renderer));
        collectors.push(Arc::new(collector));
    }
    collectors
}

/// A response envelope used by QSS v2 endpoints.
#[derive(Debug, Deserialize)]
pub struct Envelope<T> {
    pub error_code: i64,
    pub result: T,
}

/// Fetch and deserialize one endpoint, accepting both bare and enveloped data.
pub async fn fetch_json<T: DeserializeOwned>(
    ctx: &CollectorCtx,
    ep: &'static Endpoint,
) -> Result<T, CollectorError> {
    let payload = retry_once_if_transient(|| async {
        ctx.client.get(ep).await.map_err(CollectorError::Source)
    })
    .await?;
    parse_json(&payload.bytes, ep.name)
}

/// Decode one endpoint payload.  The error code is intentionally parsed
/// independently of the success payload so an error envelope such as
/// `{"error_code":500,"result":null}` reports the API error rather than a
/// misleading type/parse error.
fn parse_json<T: DeserializeOwned>(bytes: &[u8], endpoint: &str) -> Result<T, CollectorError> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| CollectorError::Parse(format!("{endpoint}: {error}")))?;
    if let Some(raw) = value.get("error_code") {
        let code = raw.as_i64().ok_or_else(|| {
            CollectorError::Parse(format!("{endpoint}: error_code is not an integer"))
        })?;
        if code != 200 {
            return Err(CollectorError::Api { code });
        }
        return serde_json::from_value::<Envelope<T>>(value)
            .map(|e| e.result)
            .map_err(|error| {
                CollectorError::Parse(format!("{endpoint}: envelope result: {error}"))
            });
    }
    serde_json::from_value(value)
        .map_err(|error| CollectorError::Parse(format!("{endpoint}: {error}")))
}
/// Parse a collector response without performing a request.  Both the bare
/// fixture form and the QSS envelope are accepted so the check command uses
/// the exact same typed response as normal collection.
pub(crate) fn parse_endpoint<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    // Parse as Value first to inspect the error_code key without fall-through.
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("json parse: {e}"))?;
    if let Some(raw) = value.get("error_code") {
        let code = raw.as_i64().ok_or("error_code is not an integer")?;
        if code != 200 {
            return Err(format!("API envelope error: {code}"));
        }
        return serde_json::from_value::<Envelope<T>>(value)
            .map(|e| e.result)
            .map_err(|e| format!("envelope result parse: {e}"));
    }
    // No error_code key: try bare payload.
    serde_json::from_value(value).map_err(|e| format!("bare response: {e}"))
}

/// Retry exactly once for transient transport failures.
pub async fn retry_once_if_transient<F, Fut, T>(mut operation: F) -> Result<T, CollectorError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, CollectorError>>,
{
    let first = operation().await;
    let retry = match &first {
        Err(error) => matches!(error.class(), ErrorClass::Timeout | ErrorClass::Connect),

        Ok(_) => false,
    };
    if !retry {
        return first;
    }
    let jitter = fastrand::u64(0..=100);
    tokio::time::sleep(Duration::from_millis(500 + jitter)).await;
    operation().await
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct LenientU64(pub u64);

impl<'de> serde::Deserialize<'de> for LenientU64 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = LenientU64;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an unsigned integer or numeric string")
            }
            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientU64(value))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                u64::try_from(value)
                    .map(LenientU64)
                    .map_err(|_| E::custom("negative integer"))
            }
            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                if value.is_finite() && value >= 0.0 {
                    Ok(LenientU64(value as u64))
                } else {
                    Err(E::custom("invalid numeric value"))
                }
            }
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                value
                    .trim()
                    .parse::<u64>()
                    .or_else(|_| value.trim().parse::<f64>().map(|v| v as u64))
                    .map(LenientU64)
                    .map_err(|_| E::custom("invalid numeric string"))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LenientString(pub String);

impl<'de> serde::Deserialize<'de> for LenientString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = LenientString;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string or scalar value")
            }
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientString(value.to_string()))
            }
            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientString(value))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientString(value.to_string()))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientString(value.to_string()))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct LenientBool(pub bool);

impl<'de> serde::Deserialize<'de> for LenientBool {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = LenientBool;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a boolean, integer, or link-state string")
            }
            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientBool(value))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientBool(value != 0))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LenientBool(value != 0))
            }
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value.trim().to_ascii_lowercase().as_str() {
                    "up" | "connected" | "enabled" | "on" | "true" | "yes" | "1" => {
                        Ok(LenientBool(true))
                    }
                    "down" | "disconnected" | "disabled" | "off" | "false" | "no" | "0" => {
                        Ok(LenientBool(false))
                    }
                    _ => Err(E::custom("invalid boolean string")),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// Common QSS array-element shape.
#[derive(Debug, Clone, Deserialize)]
pub struct Keyed<T> {
    pub key: String,
    pub val: T,
}

pub fn field<'a>(map: &'a Map<String, Value>, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| map.get(*name))
}

pub fn as_u64_lenient(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    match value {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|v| *v >= 0.0).map(|v| v as u64)),
        Value::String(text) => text.trim().parse::<u64>().ok().or_else(|| {
            text.trim()
                .parse::<f64>()
                .ok()
                .filter(|v| *v >= 0.0)
                .map(|v| v as u64)
        }),
        _ => None,
    }
}

pub fn as_bool_lenient(value: Option<&Value>) -> Option<bool> {
    let value = value?;
    match value {
        Value::Bool(value) => Some(*value),
        Value::Number(number) => number.as_i64().map(|value| value != 0),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "up" | "connected" | "enabled" | "on" | "true" | "yes" | "1" => Some(true),
            "down" | "disconnected" | "disabled" | "off" | "false" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

pub fn as_str(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// Persist baseline state and expose failures in the self-metric.
pub fn store_state<T: serde::Serialize>(
    ctx: &CollectorCtx,
    collector: &'static str,
    state: &PrevState<T>,
) {
    if let Err(error) = ctx.state.store(collector, state) {
        tracing::warn!("collector {collector}: failed to persist state: {error}");
        ctx.self_metrics
            .state_store_failures
            .get_or_create(&CollectorLabels { collector })
            .inc();
    }
}
/// event.  The caller carries each record's stable identity key alongside it;
/// sorting on observation IDs would make the retained subset change whenever
/// snapshot/content hashes change.
fn sort_by_identity(records: &mut [(String, ObservationRecord)]) {
    records.sort_by(|a, b| a.0.cmp(&b.0));
}
pub fn enforce_cap(
    records: &mut Vec<(String, ObservationRecord)>,
    cap: usize,
    collector: &'static str,
    metrics: &SelfMetrics,
    meta: &SnapshotMeta,
    now: chrono::DateTime<chrono::Utc>,
) {
    if records.len() <= cap {
        return;
    }
    let dropped = records.len() - cap;
    sort_by_identity(records);
    records.truncate(cap);
    metrics
        .observations_capped
        .get_or_create(&crate::outputs::prometheus::ObservationCapLabels { collector })
        .inc();
    let attributes = serde_json::json!({"collector": collector, "dropped": dropped})
        .as_object()
        .cloned()
        .unwrap_or_default();
    let identity_key = format!("cap|{collector}");
    let snapshot = meta.snapshot_id.to_string();
    records.push((
        identity_key.clone(),
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id: derive_observation_id(
                &meta.source_instance,
                "qss_exporter",
                "event",
                &snapshot,
                &identity_key,
                "observation_cap_exceeded",
            ),
            snapshot_id: snapshot,
            source_instance: meta.source_instance.clone(),
            source_type: "qss_exporter",
            kind: "event",
            event: Some("observation_cap_exceeded"),
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: None,
            network_segment: None,
            pool: None,
            state: None,
            valid_from: now,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes,
        },
    ));
}
#[derive(Clone)]
pub struct CollectorCtx {
    pub client: Arc<dyn ApiClient>,
    pub config: Config,
    pub clock: Arc<dyn Clock>,
    pub observations: Option<DeliveryHandle>,
    pub state: Arc<StateStore>,
    pub self_metrics: SelfMetrics,
    pub instance: Arc<str>,
}

impl CollectorCtx {
    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.clock.now()
    }

    pub async fn submit(
        &self,
        meta: SnapshotMeta,
        records: Vec<ObservationRecord>,
    ) -> Result<(), WriteError> {
        let Some(observations) = &self.observations else {
            return Ok(());
        };
        observations.write_snapshot(meta, records, self.now()).await
    }

    pub fn error_class(&self, error: &CollectorError) -> ErrorClass {
        error.class()
    }

    pub fn store_state<T: serde::Serialize>(&self, collector: &'static str, state: &PrevState<T>) {
        store_state(self, collector, state);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationPolicy {
    EveryCycle,
    OnEvents,
    MetricsOnly,
}

#[derive(Debug, Clone, Default)]
pub struct CycleReport {
    pub records_emitted: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum CollectorError {
    #[error("API request failed: {0}")]
    Source(#[from] ApiError),
    #[error("QSS API envelope error: {code}")]
    Api { code: i64 },
    #[error("parsing failed: {0}")]
    Parse(String),
    #[error("observation write failed: {0}")]
    Write(#[from] WriteError),
    #[error("unsupported source shape: {0}")]
    VersionUnsupported(String),
    #[error("internal collector error: {0}")]
    Internal(String),
}

impl CollectorError {
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Source(error) => error.class(),
            Self::Api { .. } => ErrorClass::ApiError,
            Self::Parse(_) => ErrorClass::Parse,
            Self::Write(_) => ErrorClass::Io,
            Self::VersionUnsupported(_) => ErrorClass::VersionUnsupported,
            Self::Internal(_) => ErrorClass::Internal,
        }
    }
}

#[async_trait]
pub trait Collector: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn interval(&self) -> Duration;
    fn timeout(&self) -> Duration;
    fn source_type(&self) -> Option<&'static str>;
    fn observation_policy(&self) -> ObservationPolicy;
    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError>;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn envelope_error_is_reported_before_result_deserialization() {
        let result =
            parse_json::<Map<String, Value>>(br#"{"error_code":500,"result":null}"#, "test");
        assert!(matches!(result, Err(CollectorError::Api { code: 500 })));
    }

    fn record(observation_id: &str) -> ObservationRecord {
        let now = chrono::Utc::now();
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id: observation_id.to_string(),
            snapshot_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
            source_instance: Arc::from("switch"),
            source_type: "qss_switch",
            kind: "device",
            event: None,
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: None,
            network_segment: None,
            pool: None,
            state: None,
            valid_from: now,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes: Map::new(),
        }
    }

    #[test]
    fn cap_sort_uses_identity_key() {
        let mut records = vec![
            ("identity-z".to_string(), record("observation-a")),
            ("identity-a".to_string(), record("observation-z")),
        ];
        sort_by_identity(&mut records);
        assert_eq!(records[0].0, "identity-a");
        assert_eq!(records[1].0, "identity-z");
    }

    // --- parse_endpoint envelope-first regressions ---

    #[derive(Debug, Deserialize, PartialEq)]
    struct Probe {
        value: Option<i64>,
    }

    #[test]
    fn parse_endpoint_valid_envelope() {
        let bytes = br#"{"error_code":200,"result":{"value":42}}"#;
        let result: Probe = parse_endpoint(bytes).unwrap();
        assert_eq!(result, Probe { value: Some(42) });
    }

    #[test]
    fn parse_endpoint_non_200_envelope_returns_error() {
        let bytes = br#"{"error_code":500,"result":null}"#;
        let result: Result<Probe, _> = parse_endpoint(bytes);
        assert!(result.unwrap_err().contains("API envelope error: 500"));
    }

    #[test]
    fn parse_endpoint_malformed_envelope_result_returns_error() {
        let bytes = br#"{"error_code":200,"result":"not_a_probe"}"#;
        let result: Result<Probe, _> = parse_endpoint(bytes);
        assert!(result.unwrap_err().contains("envelope result parse"));
    }

    #[test]
    fn parse_endpoint_bare_payload_when_no_error_code() {
        let bytes = br#"{"value":7}"#;
        let result: Probe = parse_endpoint(bytes).unwrap();
        assert_eq!(result, Probe { value: Some(7) });
    }

    #[test]
    fn parse_json_valid_envelope() {
        let bytes = br#"{"error_code":200,"result":{"value":99}}"#;
        let result: Probe = parse_json(bytes, "test").unwrap();
        assert_eq!(result, Probe { value: Some(99) });
    }

    #[test]
    fn parse_json_malformed_envelope_result_returns_parse_error() {
        let bytes = br#"{"error_code":200,"result":"bad"}"#;
        let result: Result<Probe, _> = parse_json(bytes, "test");
        assert!(matches!(result, Err(CollectorError::Parse { .. })));
    }

    #[test]
    fn parse_json_bare_payload_when_no_error_code() {
        let bytes = br#"{"value":3}"#;
        let result: Probe = parse_json(bytes, "test").unwrap();
        assert_eq!(result, Probe { value: Some(3) });
    }

    #[test]
    fn parse_endpoint_non_integer_error_code_is_rejected() {
        let bytes = br#"{"error_code":"bad","value":5}"#;
        let result: Result<Probe, _> = parse_endpoint(bytes);
        assert!(result.unwrap_err().contains("not an integer"));
    }

    #[test]
    fn parse_json_non_integer_error_code_is_rejected() {
        let bytes = br#"{"error_code":"bad","value":6}"#;
        let result: Result<Probe, _> = parse_json(bytes, "test");
        assert!(matches!(result, Err(CollectorError::Parse(_))));
    }
}
