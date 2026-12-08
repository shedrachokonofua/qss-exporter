//! Domain representation of QSS observation records (schema v1).

use jiff::Timestamp;
use std::sync::Arc;

/// Structured representation of an individual observation event.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ObservationRecord {
    #[serde(serialize_with = "ser_millis")]
    pub timestamp: Timestamp,
    pub schema_version: u32,
    pub observation_id: String,
    pub snapshot_id: String,
    pub source_instance: Arc<str>,
    pub source_type: &'static str,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(serialize_with = "ser_millis")]
    pub valid_from: Timestamp,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_millis_opt"
    )]
    pub valid_until: Option<Timestamp>,
    pub confidence: String,
    pub attributes: serde_json::Map<String, serde_json::Value>,
}

fn ser_millis<S>(timestamp: &Timestamp, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&crate::clock::format_millis(timestamp))
}

fn ser_millis_opt<S>(timestamp: &Option<Timestamp>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match timestamp {
        Some(timestamp) => ser_millis(timestamp, serializer),
        None => serializer.serialize_none(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn record_with(timestamp: Timestamp) -> ObservationRecord {
        ObservationRecord {
            timestamp,
            schema_version: 1,
            observation_id: "a".repeat(32),
            snapshot_id: "01ARZ".to_string(),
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
            valid_from: timestamp,
            valid_until: Some(timestamp),
            confidence: "authoritative".to_string(),
            attributes: serde_json::Map::new(),
        }
    }

    fn golden_record() -> ObservationRecord {
        let timestamp = Timestamp::new(1_752_278_483, 456_000_000).unwrap();
        let mut attributes = serde_json::Map::new();
        attributes.insert("lease_seconds".to_string(), serde_json::json!(43200));
        attributes.insert("origin".to_string(), serde_json::json!("dynamic"));
        ObservationRecord {
            timestamp,
            schema_version: 1,
            observation_id: "0123456789abcdef0123456789abcdef".to_string(),
            snapshot_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
            source_instance: Arc::from("switch-1"),
            source_type: "qss_switch",
            kind: "device",
            event: Some("device_identity_changed"),
            ip_address: Some("192.168.1.100".to_string()),
            mac_address: Some("aa:bb:cc:dd:ee:01".to_string()),
            hostname: Some("switch-1".to_string()),
            interface: Some("port1".to_string()),
            network_segment: Some("LAN".to_string()),
            pool: Some("LAN".to_string()),
            state: Some("active".to_string()),
            valid_from: timestamp,
            valid_until: Some(Timestamp::new(1_752_321_683, 456_000_000).unwrap()),
            confidence: "authoritative".to_string(),
            attributes,
        }
    }

    #[test]
    fn record_v1_matches_golden_schema() {
        let golden = include_str!("../../tests/fixtures/schema/record_v1.json");
        let actual = serde_json::to_string_pretty(&golden_record()).unwrap();
        assert_eq!(actual, golden.trim_end());
    }

    #[test]
    fn timestamps_use_fixed_millisecond_precision() {
        let nanos = Timestamp::new(1_752_278_483, 456_789_123).unwrap();
        let json = serde_json::to_string(&record_with(nanos)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["timestamp"], "2025-07-12T00:01:23.456Z");
        assert_eq!(value["valid_from"], "2025-07-12T00:01:23.456Z");
        assert_eq!(value["valid_until"], "2025-07-12T00:01:23.456Z");

        let whole = Timestamp::new(1_752_278_483, 0).unwrap();
        let json = serde_json::to_string(&record_with(whole)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["timestamp"], "2025-07-12T00:01:23.000Z");
    }

    #[test]
    fn optional_fields_are_omitted() {
        let timestamp = Timestamp::new(0, 0).unwrap();
        let json = serde_json::to_value(record_with(timestamp)).unwrap();
        assert!(json.get("event").is_none());
        assert!(json.get("ip_address").is_none());
        assert!(json.get("valid_until").is_some());
    }
}
