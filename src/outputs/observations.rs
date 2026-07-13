//! Observation snapshot submission and delivery interface.

use super::delivery_files::WriteRequest;
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::SnapshotMeta;
use chrono::{DateTime, Utc};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Errors that can occur while submitting an observation snapshot.
#[derive(Debug, Clone, thiserror::Error)]
pub enum WriteError {
    #[error("pipeline write failed: {0}")]
    Failed(String),
    #[error("observation write timed out after {0:?}")]
    Timeout(Duration),
}

/// Handle to submit snapshots to the single-writer delivery actor.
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
        let send_fut = async {
            let permit = self.tx.reserve().await.map_err(|error| {
                WriteError::Failed(format!(
                    "failed to reserve delivery actor capacity: {error}"
                ))
            })?;
            meta.submitted
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let (reply_tx, reply_rx) = oneshot::channel();
            permit.send(WriteRequest {
                meta,
                records,
                completed_at,
                reply: reply_tx,
            });
            reply_rx.await.map_err(|error| {
                WriteError::Failed(format!("delivery actor channel dropped: {error}"))
            })?
        };

        match tokio::time::timeout(self.max_open_duration, send_fut).await {
            Ok(result) => result,
            Err(_) => Err(WriteError::Timeout(self.max_open_duration)),
        }
    }
}
