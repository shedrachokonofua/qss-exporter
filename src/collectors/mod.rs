//! Collector framework and shared runtime context.

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use crate::api::{ApiClient, ApiError};
use crate::clock::Clock;
use crate::config::Config;
use crate::domain::snapshot::SnapshotMeta;
use crate::error::ErrorClass;
use crate::outputs::observations::{DeliveryHandle, WriteError};
use crate::outputs::prometheus::SelfMetrics;
use crate::outputs::state_store::StateStore;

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

/// Builds all enabled collectors. Endpoint-specific constructors are added in
/// the collector phase; an empty set is valid while the skeleton is booted.
pub fn build_collectors(
    _config: &Config,
    _registry: &mut prometheus_client::registry::Registry,
) -> Vec<Arc<dyn Collector>> {
    Vec::new()
}

/// Shared state passed to every collector cycle.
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
        records: Vec<crate::domain::observation::ObservationRecord>,
    ) -> Result<(), WriteError> {
        let Some(observations) = &self.observations else {
            return Ok(());
        };
        observations.write_snapshot(meta, records, self.now()).await
    }

    pub fn error_class(&self, error: &CollectorError) -> ErrorClass {
        error.class()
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
