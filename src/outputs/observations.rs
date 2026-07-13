//! Observation delivery handle primitives.

use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::SnapshotMeta;
use chrono::{DateTime, Utc};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("observation delivery channel closed")]
    Closed,
    #[error("observation delivery failed: {0}")]
    Failed(String),
}

pub struct WriteRequest {
    pub meta: SnapshotMeta,
    pub records: Vec<ObservationRecord>,
    pub completed_at: DateTime<Utc>,
    pub reply: oneshot::Sender<Result<(), WriteError>>,
}

#[derive(Clone)]
pub struct DeliveryHandle {
    tx: mpsc::Sender<WriteRequest>,
    max_open_duration: Duration,
}

impl DeliveryHandle {
    pub fn new(tx: mpsc::Sender<WriteRequest>, max_open_duration: Duration) -> Self {
        Self {
            tx,
            max_open_duration,
        }
    }

    pub async fn write_snapshot(
        &self,
        meta: SnapshotMeta,
        records: Vec<ObservationRecord>,
        completed_at: DateTime<Utc>,
    ) -> Result<(), WriteError> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(WriteRequest {
                meta,
                records,
                completed_at,
                reply,
            })
            .await
            .map_err(|_| WriteError::Closed)?;
        let _ = self.max_open_duration;
        result.await.map_err(|_| WriteError::Closed)?
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_delivery_actor(
    mut rx: mpsc::Receiver<WriteRequest>,
    _directory: PathBuf,
    _staging_suffix: String,
    _sealed_suffix: String,
    _metrics: crate::outputs::prometheus::SelfMetrics,
    _emergency_max_bytes: u64,
    _emergency_max_age: Duration,
    _max_records_per_file: usize,
) {
    while let Some(request) = rx.recv().await {
        request
            .meta
            .submitted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = request.reply.send(Ok(()));
    }
}
