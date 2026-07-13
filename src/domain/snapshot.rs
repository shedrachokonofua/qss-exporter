//! Snapshot metadata shared by runtime and observation delivery.

use crate::error::ErrorClass;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use ulid::Ulid;

#[derive(Debug, Clone)]
pub struct SnapshotMeta {
    pub snapshot_id: Ulid,
    pub collector: &'static str,
    pub source_type: &'static str,
    pub source_instance: Arc<str>,
    pub started_at: DateTime<Utc>,
    pub submitted: Arc<AtomicBool>,
    pub status: SnapshotStatus,
    pub error_class: Option<ErrorClass>,
}

impl SnapshotMeta {
    pub fn failed(&self, error_class: ErrorClass) -> Self {
        Self {
            status: SnapshotStatus::Failed,
            error_class: Some(error_class),
            ..self.clone()
        }
    }

    pub fn partial(&self) -> Self {
        Self {
            status: SnapshotStatus::Partial,
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotStatus {
    Complete,
    Failed,
    Partial,
}
