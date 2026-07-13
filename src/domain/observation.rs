//! Observation record primitives.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservationRecord {
    pub timestamp: DateTime<Utc>,
    pub schema_version: u8,
    pub observation_id: String,
    pub snapshot_id: String,
    pub source_instance: String,
    pub source_type: String,
    pub kind: String,
    pub event: Option<String>,
    #[serde(default)]
    pub attributes: BTreeMap<String, serde_json::Value>,
}
