//! Single-writer observation delivery actor.
//!
//! A snapshot is staged into one or more owner-only files, flushed and fsynced,
//! then atomically renamed to its sealed suffix. The actor serializes all file
//! operations, emergency deletion, and delivery-gap state.

use crate::domain::identity::derive_observation_id;
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::ndjson::encode_line;
use crate::outputs::observations::WriteError;
use crate::outputs::prometheus::{
    ObservationLabels, ObservationWriteLabels, RotationLabels, SelfMetrics,
};
use jiff::Timestamp;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::{mpsc, oneshot};
use tracing::{error, warn};

/// Request sent to the delivery actor to write one collector snapshot.
pub struct WriteRequest {
    pub meta: SnapshotMeta,
    pub records: Vec<ObservationRecord>,
    pub completed_at: Timestamp,
    pub reply: oneshot::Sender<Result<(), WriteError>>,
}

#[derive(Debug, Clone, Copy, Default)]
struct BoundsDeletions {
    deleted_files: u64,
    lost_records: u64,
    oldest_time: Option<Timestamp>,
    newest_time: Option<Timestamp>,
}

#[derive(Debug, Clone)]
struct FileMeta {
    path: PathBuf,
    bytes: u64,
    records: Option<u64>,
    modified: std::time::SystemTime,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_delivery_actor(
    mut rx: mpsc::Receiver<WriteRequest>,
    directory: PathBuf,
    staging_suffix: String,
    sealed_suffix: String,
    self_metrics: SelfMetrics,
    emergency_max_bytes: u64,
    emergency_max_age: Duration,
    max_records_per_file: usize,
) {
    if let Err(error) = initialize_directory(&directory, &staging_suffix, &self_metrics).await {
        error!(directory = %directory.display(), "observation delivery initialization failed: {error}");
    }
    let mut gap = BoundsDeletions::default();
    reconcile_inventory(&directory, &staging_suffix, &sealed_suffix, &self_metrics).await;
    let mut ticker = tokio::time::interval(Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            request = rx.recv() => {
                let Some(WriteRequest { meta, records, completed_at, reply }) = request else { break };
                let mut records = records;
                if gap.deleted_files > 0 {
                    records.insert(0, gap_record(&meta, gap));
                }
                let result = write_snapshot_files(
                    &meta,
                    completed_at,
                    &records,
                    &directory,
                    &staging_suffix,
                    &sealed_suffix,
                    &self_metrics,
                    max_records_per_file,
                ).await;
                if result.is_ok() {
                    gap = BoundsDeletions::default();
                    if let Some(deletions) = enforce_emergency_bounds(
                        &directory, emergency_max_bytes, emergency_max_age, &sealed_suffix, &self_metrics,
                    ).await {
                        gap = merge_deletions(gap, deletions);
                    }
                } else {
                    self_metrics.observation_write_failures.inc();
                    self_metrics
                        .observation_rotations
                        .get_or_create(&RotationLabels { result: "error" })
                        .inc();
                    cleanup_snapshot_staging(&directory, &meta, &staging_suffix).await;
                }
                reconcile_inventory(&directory, &staging_suffix, &sealed_suffix, &self_metrics).await;
                let _ = reply.send(result);
            }
            _ = ticker.tick() => {
                if let Some(deletions) = enforce_emergency_bounds(
                    &directory, emergency_max_bytes, emergency_max_age, &sealed_suffix, &self_metrics,
                ).await {
                    gap = merge_deletions(gap, deletions);
                }
                reconcile_inventory(&directory, &staging_suffix, &sealed_suffix, &self_metrics).await;
            }
        }
    }
}

async fn initialize_directory(
    directory: &Path,
    staging_suffix: &str,
    metrics: &SelfMetrics,
) -> Result<(), WriteError> {
    tokio::fs::create_dir_all(directory)
        .await
        .map_err(|error| {
            WriteError::Failed(format!("failed to create observation directory: {error}"))
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = tokio::fs::metadata(directory)
            .await
            .map_err(|error| WriteError::Failed(error.to_string()))?
            .permissions();
        permissions.set_mode(0o700);
        tokio::fs::set_permissions(directory, permissions)
            .await
            .map_err(|error| WriteError::Failed(error.to_string()))?;
    }
    let quarantine = directory.join("quarantine");
    tokio::fs::create_dir_all(&quarantine)
        .await
        .map_err(|error| WriteError::Failed(format!("failed to create quarantine: {error}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = tokio::fs::metadata(&quarantine)
            .await
            .map_err(|error| WriteError::Failed(error.to_string()))?
            .permissions();
        permissions.set_mode(0o700);
        tokio::fs::set_permissions(&quarantine, permissions)
            .await
            .map_err(|error| WriteError::Failed(error.to_string()))?;
    }

    let mut entries = tokio::fs::read_dir(directory)
        .await
        .map_err(|error| WriteError::Failed(error.to_string()))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| WriteError::Failed(error.to_string()))?
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_staging = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(staging_suffix));
        if !is_staging {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = quarantine.join(name);
        match tokio::fs::rename(&path, &target).await {
            Ok(()) => {
                metrics.observation_staging_quarantined.inc();
                warn!(path = %path.display(), "quarantined leftover observation staging file");
            }
            Err(error) => {
                warn!(path = %path.display(), "failed to quarantine staging file: {error}")
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn write_snapshot_files(
    meta: &SnapshotMeta,
    completed_at: Timestamp,
    records: &[ObservationRecord],
    directory: &Path,
    staging_suffix: &str,
    sealed_suffix: &str,
    metrics: &SelfMetrics,
    max_records_per_file: usize,
) -> Result<(), WriteError> {
    let chunks: Vec<&[ObservationRecord]> = if records.is_empty() {
        vec![&[]]
    } else {
        records.chunks(max_records_per_file.max(1)).collect()
    };
    let unix_millis = crate::clock::unix_millis(meta.started_at);
    let mut staging_paths = Vec::with_capacity(chunks.len());
    let mut sealed_paths = Vec::with_capacity(chunks.len());
    let mut buffer = Vec::with_capacity(8192);
    let mut last_file_bytes = 0_u64;

    for (index, chunk) in chunks.iter().enumerate() {
        let sequence = index + 1;
        let staging = directory.join(format!(
            "{}-{}-{}-{sequence:04}{staging_suffix}",
            meta.source_instance, unix_millis, meta.snapshot_id
        ));
        let sealed = directory.join(format!(
            "{}-{}-{}-{sequence:04}{sealed_suffix}",
            meta.source_instance, unix_millis, meta.snapshot_id
        ));
        if tokio::fs::metadata(&sealed).await.is_ok() {
            cleanup_paths(&staging_paths).await;
            return Err(WriteError::Failed(format!(
                "sealed destination already exists: {}",
                sealed.display()
            )));
        }
        let file = match open_staging(&staging).await {
            Ok(file) => file,
            Err(error) => {
                cleanup_paths(&staging_paths).await;
                return Err(error);
            }
        };
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        for record in *chunk {
            if let Err(error) = encode_line(record, &mut buffer) {
                cleanup_paths(&staging_paths).await;
                let _ = tokio::fs::remove_file(&staging).await;
                return Err(error);
            }
            writer.write_all(&buffer).await.map_err(io_write_error)?;
        }
        if sequence == chunks.len() {
            encode_control_line(&mut buffer, meta, completed_at, records.len())?;
            writer.write_all(&buffer).await.map_err(io_write_error)?;
        }
        writer.flush().await.map_err(io_write_error)?;
        let file = writer.into_inner();
        file.sync_all().await.map_err(io_write_error)?;
        last_file_bytes = file.metadata().await.map_err(io_write_error)?.len();
        drop(file);
        staging_paths.push(staging);
        sealed_paths.push(sealed);
    }

    // Publish non-final chunks first and the control-bearing final chunk last.
    let mut publish_order: Vec<usize> = (0..staging_paths.len().saturating_sub(1)).collect();
    if !staging_paths.is_empty() {
        publish_order.push(staging_paths.len() - 1);
    }
    let mut published = Vec::new();
    for index in publish_order {
        if let Err(error) = tokio::fs::rename(&staging_paths[index], &sealed_paths[index]).await {
            for published_index in published {
                let _ = tokio::fs::rename(
                    &sealed_paths[published_index],
                    &staging_paths[published_index],
                )
                .await;
            }
            cleanup_paths(&staging_paths).await;
            return Err(WriteError::Failed(format!(
                "failed to seal observation file: {error}"
            )));
        }
        published.push(index);
    }
    sync_directory(directory)?;

    let chunks_count = sealed_paths.len() as u64;
    metrics
        .observation_rotations
        .get_or_create(&RotationLabels { result: "ok" })
        .inc_by(chunks_count);
    metrics
        .observation_last_write
        .set(crate::clock::unix_seconds(completed_at));
    metrics
        .observation_last_seal
        .set(crate::clock::unix_seconds(completed_at));
    metrics.observation_file_bytes.set(last_file_bytes as i64);
    for record in records {
        metrics
            .observation_records_written
            .get_or_create(&ObservationWriteLabels {
                kind: record.kind,
                result: "ok",
            })
            .inc();
        metrics
            .observations
            .get_or_create(&ObservationLabels {
                collector: meta.collector,
                kind: record.kind,
                result: "ok",
            })
            .inc();
    }
    metrics
        .observation_records_written
        .get_or_create(&ObservationWriteLabels {
            kind: "snapshot_complete",
            result: "ok",
        })
        .inc();
    metrics
        .observations
        .get_or_create(&ObservationLabels {
            collector: meta.collector,
            kind: "snapshot_complete",
            result: "ok",
        })
        .inc();
    Ok(())
}

async fn open_staging(path: &Path) -> Result<tokio::fs::File, WriteError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    options
        .open(path)
        .await
        .map_err(|error| WriteError::Failed(format!("failed to create staging file: {error}")))
}

fn encode_control_line(
    buffer: &mut Vec<u8>,
    meta: &SnapshotMeta,
    completed_at: Timestamp,
    record_count: usize,
) -> Result<(), WriteError> {
    let status = match meta.status {
        SnapshotStatus::Complete => "complete",
        SnapshotStatus::Failed => "failed",
        SnapshotStatus::Partial => "partial",
    };
    let content_key = format!("{status}|{record_count}");
    let observation_id = derive_observation_id(
        &meta.source_instance,
        meta.source_type,
        "snapshot_control",
        &meta.snapshot_id.to_string(),
        &meta.snapshot_id.to_string(),
        &content_key,
    );
    let payload = serde_json::json!({
        "timestamp": crate::clock::format_millis(completed_at),
        "schema_version": 1,
        "observation_id": observation_id,
        "kind": "snapshot_complete",
        "snapshot_id": meta.snapshot_id.to_string(),
        "source_instance": meta.source_instance.as_ref(),
        "source_type": meta.source_type,
        "collector": meta.collector,
        "started_at": crate::clock::format_millis(meta.started_at),
        "completed_at": crate::clock::format_millis(completed_at),
        "status": status,
        "record_count": record_count,
        "error_class": meta.error_class.map(|class| class.as_str()),
        "source_revision": null,
    });
    encode_line(&payload, buffer)
}

fn gap_record(meta: &SnapshotMeta, gap: BoundsDeletions) -> ObservationRecord {
    let content = format!("{}|{}", gap.deleted_files, gap.lost_records);
    let observation_id = derive_observation_id(
        &meta.source_instance,
        "qss_exporter",
        "event",
        &meta.snapshot_id.to_string(),
        "gap",
        &content,
    );
    let mut attributes = serde_json::Map::new();
    attributes.insert(
        "deleted_files".to_string(),
        serde_json::json!(gap.deleted_files),
    );
    attributes.insert(
        "lost_records".to_string(),
        serde_json::json!(gap.lost_records),
    );
    if let Some(time) = gap.oldest_time {
        attributes.insert(
            "from".to_string(),
            serde_json::json!(crate::clock::format_millis(time)),
        );
    }
    if let Some(time) = gap.newest_time {
        attributes.insert(
            "to".to_string(),
            serde_json::json!(crate::clock::format_millis(time)),
        );
    }
    ObservationRecord {
        timestamp: meta.started_at,
        schema_version: 1,
        observation_id,
        snapshot_id: meta.snapshot_id.to_string(),
        source_instance: meta.source_instance.clone(),
        source_type: "qss_exporter",
        kind: "event",
        event: Some("observation_delivery_gap"),
        ip_address: None,
        mac_address: None,
        hostname: None,
        interface: None,
        network_segment: None,
        pool: None,
        state: None,
        valid_from: meta.started_at,
        valid_until: None,
        confidence: "strong".to_string(),
        attributes,
    }
}

async fn enforce_emergency_bounds(
    directory: &Path,
    max_bytes: u64,
    max_age: Duration,
    sealed_suffix: &str,
    metrics: &SelfMetrics,
) -> Option<BoundsDeletions> {
    let mut files = Vec::<FileMeta>::new();
    let mut entries = tokio::fs::read_dir(directory).await.ok()?;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !path.is_file() || !name.ends_with(sealed_suffix) {
            continue;
        }
        let Ok(metadata) = entry.metadata().await else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        files.push(FileMeta {
            path,
            bytes: metadata.len(),
            records: None,
            modified,
        });
    }
    files.sort_by_key(|file| file.modified);
    let mut total = files.iter().map(|file| file.bytes).sum::<u64>();
    let mut deleted = BoundsDeletions::default();
    for file in files {
        let age = std::time::SystemTime::now()
            .duration_since(file.modified)
            .unwrap_or_default();
        if total <= max_bytes && age <= max_age {
            continue;
        }
        let lost = match file.records {
            Some(records) => records,
            None => count_data_records(&file.path).await,
        };
        if tokio::fs::remove_file(&file.path).await.is_err() {
            continue;
        }
        total = total.saturating_sub(file.bytes);
        let modified = crate::clock::from_system_time(file.modified);
        deleted.deleted_files += 1;
        deleted.lost_records += lost;
        deleted.oldest_time = Some(
            deleted
                .oldest_time
                .map_or(modified, |old| old.min(modified)),
        );
        deleted.newest_time = Some(
            deleted
                .newest_time
                .map_or(modified, |new| new.max(modified)),
        );
        metrics.observation_emergency_deletions.inc();
        metrics.observation_data_loss_records.inc_by(lost);
        error!(path = %file.path.display(), lost_records = lost, "emergency deleted sealed observation file");
    }
    (deleted.deleted_files > 0).then_some(deleted)
}

async fn count_data_records(path: &Path) -> u64 {
    let Ok(file) = tokio::fs::File::open(path).await else {
        return 0;
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut count = 0;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).await.unwrap_or(0);
        if read == 0 {
            break;
        }
        let control = serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .is_some_and(|value| {
                value.get("kind").and_then(serde_json::Value::as_str) == Some("snapshot_complete")
            });
        if !control {
            count += 1;
        }
    }
    count
}

async fn reconcile_inventory(
    directory: &Path,
    staging_suffix: &str,
    sealed_suffix: &str,
    metrics: &SelfMetrics,
) {
    let mut sealed_files = 0_i64;
    let mut sealed_bytes = 0_u64;
    let mut staging_files = 0_i64;
    let mut oldest: Option<std::time::SystemTime> = None;
    let Ok(mut entries) = tokio::fs::read_dir(directory).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if name.ends_with(sealed_suffix) {
            sealed_files += 1;
            if let Ok(metadata) = entry.metadata().await {
                sealed_bytes = sealed_bytes.saturating_add(metadata.len());
                if let Ok(modified) = metadata.modified() {
                    oldest = Some(oldest.map_or(modified, |old| old.min(modified)));
                }
            }
        } else if name.ends_with(staging_suffix) {
            staging_files += 1;
        }
    }
    metrics.observation_sealed_files.set(sealed_files);
    metrics.observation_sealed_bytes.set(sealed_bytes as i64);
    metrics.observation_staging_files.set(staging_files);
    let age = oldest
        .and_then(|time| std::time::SystemTime::now().duration_since(time).ok())
        .map_or(0, |duration| duration.as_secs() as i64);
    metrics.observation_oldest_sealed_age.set(age);
}

async fn cleanup_snapshot_staging(directory: &Path, meta: &SnapshotMeta, suffix: &str) {
    let prefix = format!(
        "{}-{}-{}-",
        meta.source_instance,
        crate::clock::unix_millis(meta.started_at),
        meta.snapshot_id
    );
    let Ok(mut entries) = tokio::fs::read_dir(directory).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if path.is_file() && name.starts_with(&prefix) && name.ends_with(suffix) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

async fn cleanup_paths(paths: &[PathBuf]) {
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
}

fn merge_deletions(mut left: BoundsDeletions, right: BoundsDeletions) -> BoundsDeletions {
    left.deleted_files += right.deleted_files;
    left.lost_records += right.lost_records;
    if let Some(time) = right.oldest_time {
        left.oldest_time = Some(left.oldest_time.map_or(time, |old| old.min(time)));
    }
    if let Some(time) = right.newest_time {
        left.newest_time = Some(left.newest_time.map_or(time, |new| new.max(time)));
    }
    left
}

fn io_write_error(error: std::io::Error) -> WriteError {
    WriteError::Failed(error.to_string())
}

fn sync_directory(directory: &Path) -> Result<(), WriteError> {
    #[cfg(unix)]
    {
        let file = std::fs::File::open(directory).map_err(|error| {
            WriteError::Failed(format!("failed to open observation directory: {error}"))
        })?;
        rustix::fs::fsync(&file).map_err(|error| {
            WriteError::Failed(format!("failed to fsync observation directory: {error}"))
        })?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::run_delivery_actor;
    use crate::domain::observation::ObservationRecord;
    use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
    use crate::outputs::observations::DeliveryHandle;
    use crate::outputs::prometheus::SelfMetrics;
    use jiff::Timestamp;
    use prometheus_client::registry::Registry;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use tokio::sync::mpsc;

    fn meta() -> SnapshotMeta {
        let now = Timestamp::now();
        SnapshotMeta {
            snapshot_id: ulid::Ulid::from_datetime(crate::clock::system_time(now)),
            collector: "test",
            source_type: "qss_switch",
            source_instance: Arc::from("test-switch"),
            started_at: now,
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        }
    }

    fn record(meta: &SnapshotMeta) -> ObservationRecord {
        ObservationRecord {
            timestamp: meta.started_at,
            schema_version: 1,
            observation_id: "a".repeat(32),
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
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
            valid_from: meta.started_at,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes: serde_json::Map::new(),
        }
    }

    #[tokio::test]
    async fn actor_seals_record_and_control_line() {
        let directory = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel(2);
        let mut registry = Registry::default();
        let metrics = SelfMetrics::new(&mut registry);
        let actor = tokio::spawn(run_delivery_actor(
            rx,
            directory.path().to_path_buf(),
            ".tmp".to_string(),
            ".ndjson".to_string(),
            metrics.clone(),
            u64::MAX,
            Duration::from_secs(3600),
            5000,
        ));
        let handle = DeliveryHandle::new(tx, Duration::from_secs(2));
        let snapshot = meta();
        handle
            .write_snapshot(
                snapshot.clone(),
                vec![record(&snapshot)],
                snapshot.started_at,
            )
            .await
            .unwrap();
        drop(handle);
        actor.await.unwrap();

        let sealed = std::fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| {
                entry.path().extension().and_then(|value| value.to_str()) == Some("ndjson")
            })
            .expect("sealed file");
        let lines = std::fs::read_to_string(sealed.path()).unwrap();
        assert_eq!(lines.lines().count(), 2);
        let control: serde_json::Value =
            serde_json::from_str(lines.lines().last().unwrap()).unwrap();
        assert_eq!(control["kind"], "snapshot_complete");
        assert_eq!(control["record_count"], 1);
    }

    #[tokio::test]
    async fn actor_quarantines_leftover_staging() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("orphan.tmp"), b"partial").unwrap();
        let (tx, rx) = mpsc::channel(1);
        let mut registry = Registry::default();
        let metrics = SelfMetrics::new(&mut registry);
        let actor = tokio::spawn(run_delivery_actor(
            rx,
            directory.path().to_path_buf(),
            ".tmp".to_string(),
            ".ndjson".to_string(),
            metrics,
            u64::MAX,
            Duration::from_secs(3600),
            5000,
        ));
        drop(tx);
        actor.await.unwrap();
        assert!(directory.path().join("quarantine/orphan.tmp").exists());
        assert!(!directory.path().join("orphan.tmp").exists());
    }
}
