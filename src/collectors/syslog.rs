//! QSS system syslog collector.
//!
//! Unlike the observation collectors, syslog is a distinct product with its
//! own NDJSON schema and its own output directory.  It is MetricsOnly for the
//! scrape endpoint (three counters) and writes one sealed NDJSON file per
//! cycle directly, reusing the stage/fsync/atomic-rename seal pattern of the
//! observation delivery actor.  Any syslog failure is isolated to this
//! collector's run status and never affects the other collectors' health.

use async_trait::async_trait;
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{
    Collector, CollectorCtx, CollectorError, CycleReport, Keyed, LenientString, ObservationPolicy,
    fetch_json, parse_endpoint,
};
use crate::api::endpoints::SYSTEM_SYSLOG;
use crate::config::SyslogCollectorConfig;
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::ndjson::encode_line;
use crate::outputs::state_store::PrevState;

/// One raw syslog entry as returned by the switch.  Field names are unverified
/// so every candidate key is accepted leniently.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SyslogEntry {
    #[serde(
        default,
        rename = "Time",
        alias = "Timestamp",
        alias = "Date",
        alias = "time"
    )]
    pub time: Option<LenientString>,
    #[serde(default, rename = "Level", alias = "Severity", alias = "Type")]
    pub severity: Option<LenientString>,
    #[serde(
        default,
        rename = "Message",
        alias = "Event",
        alias = "Desc",
        alias = "Description",
        alias = "Content"
    )]
    pub message: Option<LenientString>,
    #[serde(default, rename = "Facility", alias = "facility")]
    pub facility: Option<LenientString>,
    #[serde(default, rename = "Tag", alias = "tag")]
    pub tag: Option<LenientString>,
}

/// Parse the syslog endpoint, accepting a keyed array first, then a bare array.
pub(crate) fn parse_syslog(bytes: &[u8]) -> Result<Vec<SyslogEntry>, String> {
    match parse_endpoint::<Vec<Keyed<SyslogEntry>>>(bytes) {
        Ok(entries) => Ok(entries.into_iter().map(|entry| entry.val).collect()),
        Err(keyed) => parse_endpoint::<Vec<SyslogEntry>>(bytes)
            .map_err(|bare| format!("{keyed}; bare response: {bare}")),
    }
}

/// Persisted cursor so each cycle emits only the new tail of the log.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SyslogCursor {
    pub last_count: usize,
    pub last_line_hash: String,
}

/// One emitted NDJSON line.  This is deliberately a different, simpler schema
/// than `ObservationRecord`: syslog routes to a log store, not ClickHouse.
#[derive(Debug, Clone, Serialize)]
struct SyslogRecord {
    timestamp: String,
    device_time: String,
    source_instance: String,
    source_type: &'static str,
    severity: &'static str,
    facility: String,
    tag: String,
    message: String,
}

/// The three syslog self-metrics, shared between the collector and renderer.
#[derive(Debug, Default)]
struct SyslogMetrics {
    entries_read: Counter,
    entries_emitted: Counter,
    rotations_detected: Counter,
}

fn field_str(value: &Option<LenientString>) -> String {
    value.as_ref().map(|s| s.0.clone()).unwrap_or_default()
}

/// Map an arbitrary severity token to the bounded syslog severity set.
pub(crate) fn map_severity(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "emerg" | "emergency" | "0" => "emerg",
        "alert" | "1" => "alert",
        "crit" | "critical" | "2" => "crit",
        "err" | "error" | "3" => "err",
        "warning" | "warn" | "4" => "warning",
        "notice" | "5" => "notice",
        "info" | "informational" | "6" => "info",
        "debug" | "7" => "debug",
        _ => "other",
    }
}

/// Strip control characters and cap the message at `max_bytes` (byte-safe).
pub(crate) fn sanitize_message(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let mut end = max_bytes;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].to_string()
}

fn entry_hash(entry: &SyslogEntry) -> String {
    let mut hasher = Sha256::new();
    hasher.update(field_str(&entry.time).as_bytes());
    hasher.update(b"\0");
    hasher.update(field_str(&entry.severity).as_bytes());
    hasher.update(b"\0");
    hasher.update(field_str(&entry.message).as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Select the entries to emit this cycle given the persisted cursor.
///
/// When the entry at `last_count - 1` still hashes to `last_line_hash`, the log
/// has only grown: emit `index >= last_count`.  Otherwise the log rotated
/// (truncated or replaced): emit the tail up to `max_per_cycle` and flag the
/// rotation.  The returned cursor always reflects the full current length.
pub(crate) fn select_entries(
    entries: &[SyslogEntry],
    cursor: &SyslogCursor,
    max_per_cycle: usize,
) -> (std::ops::Range<usize>, SyslogCursor, bool) {
    let count = entries.len();
    let max_per_cycle = max_per_cycle.max(1);
    if count == 0 {
        // Empty log.  A previously non-empty cursor means the log was cleared
        // or truncated to zero — that is a rotation.
        let rotated = cursor.last_count > 0 || !cursor.last_line_hash.is_empty();
        return (0..0, SyslogCursor::default(), rotated);
    }

    let continues = cursor.last_count > 0
        && cursor.last_count <= count
        && entries
            .get(cursor.last_count - 1)
            .map(|entry| entry_hash(entry) == cursor.last_line_hash)
            .unwrap_or(false);

    let (start, rotated) = if continues {
        (cursor.last_count, false)
    } else {
        // Rotation (or first run with a non-empty prior cursor): start at the
        // tail so at most `max_per_cycle` entries are emitted this cycle.
        let rotated = cursor.last_count > 0 || !cursor.last_line_hash.is_empty();
        (count.saturating_sub(max_per_cycle), rotated)
    };

    // Cap the emitted window; the cursor advances only to the last emitted
    // entry so any remainder drains oldest-first on subsequent cycles.
    let end = (start + max_per_cycle).min(count);
    let new_cursor = SyslogCursor {
        last_count: end,
        last_line_hash: entry_hash(&entries[end - 1]),
    };
    (start..end, new_cursor, rotated)
}

/// Direct sealed-file writer for syslog NDJSON.  One file per cycle: staged to
/// an owner-only file, fsynced, then atomically renamed to its sealed suffix.
struct SyslogSink {
    directory: PathBuf,
    staging_suffix: String,
    sealed_suffix: String,
}

impl SyslogSink {
    fn write_cycle(
        &self,
        instance: &str,
        now: chrono::DateTime<chrono::Utc>,
        records: &[SyslogRecord],
    ) -> Result<(), CollectorError> {
        if records.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.directory)
            .map_err(|e| CollectorError::Internal(format!("syslog dir: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&self.directory, std::fs::Permissions::from_mode(0o700));
        }

        let stem = format!("{instance}-{}-syslog-0000", now.timestamp_millis());
        let staging = self
            .directory
            .join(format!("{stem}{}", self.staging_suffix));
        let sealed = self.directory.join(format!("{stem}{}", self.sealed_suffix));

        let mut buf = Vec::with_capacity(4096);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
            .map_err(|e| CollectorError::Internal(format!("syslog staging open: {e}")))?;
        for record in records {
            encode_line(record, &mut buf)?;
            file.write_all(&buf)
                .map_err(|e| CollectorError::Internal(format!("syslog write: {e}")))?;
        }
        file.sync_all()
            .map_err(|e| CollectorError::Internal(format!("syslog fsync: {e}")))?;
        drop(file);
        std::fs::rename(&staging, &sealed)
            .map_err(|e| CollectorError::Internal(format!("syslog seal: {e}")))?;
        // Fsync the directory so the sealed entry is durable before the cursor
        // is persisted; otherwise a crash could advance the cursor past a file
        // whose rename never reached disk.
        #[cfg(unix)]
        {
            let dir = std::fs::File::open(&self.directory)
                .map_err(|e| CollectorError::Internal(format!("syslog dir open: {e}")))?;
            dir.sync_all()
                .map_err(|e| CollectorError::Internal(format!("syslog dir fsync: {e}")))?;
        }
        Ok(())
    }
}

/// Scrape-time renderer exposing the three syslog counters.
#[derive(Debug)]
pub struct SyslogRenderer {
    metrics: Arc<SyslogMetrics>,
}

impl PromCollector for SyslogRenderer {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        for (name, help, counter) in [
            (
                "qss_syslog_entries_read",
                "Total syslog entries read from the switch",
                &self.metrics.entries_read,
            ),
            (
                "qss_syslog_entries_emitted",
                "Total syslog entries written to the NDJSON output",
                &self.metrics.entries_emitted,
            ),
            (
                "qss_syslog_rotations_detected",
                "Total detected syslog rotations",
                &self.metrics.rotations_detected,
            ),
        ] {
            let desc = encoder.encode_descriptor(name, help, None, counter.metric_type())?;
            counter.encode(desc)?;
        }
        Ok(())
    }
}

/// The syslog collector.
pub struct SyslogCollector {
    interval: Duration,
    timeout: Duration,
    max_line_bytes: usize,
    max_entries_per_cycle: usize,
    sink: SyslogSink,
    metrics: Arc<SyslogMetrics>,
}

impl SyslogCollector {
    pub fn new(
        config: &SyslogCollectorConfig,
        staging_suffix: String,
        sealed_suffix: String,
    ) -> (Self, SyslogRenderer) {
        let metrics = Arc::new(SyslogMetrics::default());
        let collector = Self {
            interval: config.interval,
            timeout: config.timeout,
            max_line_bytes: config.max_line_bytes,
            max_entries_per_cycle: config.max_entries_per_cycle,
            sink: SyslogSink {
                directory: config.directory.clone(),
                staging_suffix,
                sealed_suffix,
            },
            metrics: metrics.clone(),
        };
        (collector, SyslogRenderer { metrics })
    }

    fn to_record(
        &self,
        entry: &SyslogEntry,
        instance: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> SyslogRecord {
        SyslogRecord {
            timestamp: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            device_time: field_str(&entry.time),
            source_instance: instance.to_string(),
            source_type: "qss_syslog",
            severity: map_severity(&field_str(&entry.severity)),
            facility: sanitize_message(&field_str(&entry.facility), 64),
            tag: sanitize_message(&field_str(&entry.tag), 64),
            message: sanitize_message(&field_str(&entry.message), self.max_line_bytes),
        }
    }
}

#[async_trait]
impl Collector for SyslogCollector {
    fn name(&self) -> &'static str {
        "syslog"
    }
    fn interval(&self) -> Duration {
        self.interval
    }
    fn timeout(&self) -> Duration {
        self.timeout
    }
    fn source_type(&self) -> Option<&'static str> {
        Some("qss_syslog")
    }
    fn observation_policy(&self) -> ObservationPolicy {
        ObservationPolicy::MetricsOnly
    }

    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        _meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let payload = fetch_json::<serde_json::Value>(ctx, SYSTEM_SYSLOG).await?;
        let bytes = serde_json::to_vec(&payload)
            .map_err(|e| CollectorError::Parse(format!("syslog re-encode: {e}")))?;
        let entries = parse_syslog(&bytes).map_err(CollectorError::VersionUnsupported)?;
        self.metrics.entries_read.inc_by(entries.len() as u64);

        let prev = ctx
            .state
            .load::<SyslogCursor>("syslog")
            .map(|s| s.data)
            .unwrap_or_default();
        let (range, cursor, rotated) =
            select_entries(&entries, &prev, self.max_entries_per_cycle.max(1));
        if rotated {
            self.metrics.rotations_detected.inc();
        }

        let now = ctx.now();
        let instance = ctx.instance.as_ref();
        let records: Vec<SyslogRecord> = entries[range]
            .iter()
            .map(|entry| self.to_record(entry, instance, now))
            .collect();

        self.sink.write_cycle(instance, now, &records)?;
        let emitted = records.len();
        self.metrics.entries_emitted.inc_by(emitted as u64);

        // Persist the cursor only after the file is durably sealed.
        ctx.store_state(
            "syslog",
            &PrevState {
                snapshot_id: _meta.snapshot_id.to_string(),
                completed_at: now,
                status: crate::domain::snapshot::SnapshotStatus::Complete,
                data: cursor,
            },
        );

        Ok(CycleReport {
            records_emitted: emitted,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn entry(time: &str, level: &str, message: &str) -> SyslogEntry {
        SyslogEntry {
            time: Some(LenientString(time.to_string())),
            severity: Some(LenientString(level.to_string())),
            message: Some(LenientString(message.to_string())),
            facility: None,
            tag: None,
        }
    }

    #[test]
    fn severity_maps_to_bounded_set() {
        assert_eq!(map_severity("ERROR"), "err");
        assert_eq!(map_severity("4"), "warning");
        assert_eq!(map_severity("Informational"), "info");
        assert_eq!(map_severity("weird"), "other");
    }

    #[test]
    fn message_strips_controls_and_caps() {
        assert_eq!(sanitize_message("a\tb\nc", 100), "abc");
        assert_eq!(sanitize_message("abcdef", 3), "abc");
    }

    #[test]
    fn parse_accepts_keyed_and_bare() {
        let keyed = br#"[{"key":"1","val":{"Time":"t1","Level":"info","Message":"a"}}]"#;
        assert_eq!(parse_syslog(keyed).unwrap().len(), 1);
        let bare = br#"[{"Time":"t1","Level":"info","Message":"a"}]"#;
        assert_eq!(parse_syslog(bare).unwrap().len(), 1);
    }

    #[test]
    fn select_fresh_emits_all() {
        let entries = vec![entry("t1", "info", "a"), entry("t2", "info", "b")];
        let (range, cursor, rotated) = select_entries(&entries, &SyslogCursor::default(), 500);
        assert_eq!(range, 0..2);
        assert_eq!(cursor.last_count, 2);
        assert!(!rotated);
    }

    #[test]
    fn select_append_emits_only_new_tail() {
        let first = vec![entry("t1", "info", "a")];
        let (_r, cursor, _rot) = select_entries(&first, &SyslogCursor::default(), 500);
        let grown = vec![
            entry("t1", "info", "a"),
            entry("t2", "info", "b"),
            entry("t3", "info", "c"),
        ];
        let (range, cursor2, rotated) = select_entries(&grown, &cursor, 500);
        assert_eq!(range, 1..3);
        assert_eq!(cursor2.last_count, 3);
        assert!(!rotated);
    }

    #[test]
    fn select_detects_rotation_and_emits_capped_tail() {
        let first = vec![entry("t1", "info", "a"), entry("t2", "info", "b")];
        let (_r, cursor, _rot) = select_entries(&first, &SyslogCursor::default(), 500);
        // Log replaced: the entry at last_count-1 no longer matches.
        let rotated_log = vec![
            entry("n1", "info", "x"),
            entry("n2", "info", "y"),
            entry("n3", "info", "z"),
        ];
        let (range, cursor2, rotated) = select_entries(&rotated_log, &cursor, 2);
        assert_eq!(range, 1..3, "capped to the last 2 entries");
        assert_eq!(cursor2.last_count, 3);
        assert!(rotated);
    }

    #[test]
    fn sink_writes_one_sealed_file_per_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let sink = SyslogSink {
            directory: dir.path().to_path_buf(),
            staging_suffix: ".tmp".to_string(),
            sealed_suffix: ".ndjson".to_string(),
        };
        let now = chrono::Utc::now();
        let records = vec![SyslogRecord {
            timestamp: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            device_time: "t1".to_string(),
            source_instance: "sw".to_string(),
            source_type: "qss_syslog",
            severity: "info",
            facility: "user".to_string(),
            tag: "QNAP_".to_string(),
            message: "hello".to_string(),
        }];
        sink.write_cycle("sw", now, &records).unwrap();
        let sealed: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("ndjson"))
            .collect();
        assert_eq!(sealed.len(), 1);
        let contents = std::fs::read_to_string(sealed[0].path()).unwrap();
        assert!(contents.contains("\"source_type\":\"qss_syslog\""));
        assert!(contents.ends_with('\n'));
    }

    #[test]
    fn select_cap_one_emits_single_tail_entry() {
        let first = vec![entry("t1", "info", "a")];
        let (_r, cursor, _rot) = select_entries(&first, &SyslogCursor::default(), 500);
        let rotated_log = vec![
            entry("n1", "info", "x"),
            entry("n2", "info", "y"),
            entry("n3", "info", "z"),
        ];
        // run_cycle clamps max_entries_per_cycle to at least 1.
        let (range, cursor2, rotated) = select_entries(&rotated_log, &cursor, 1);
        assert_eq!(range, 2..3);
        assert_eq!(cursor2.last_count, 3);
        assert!(rotated);
    }

    #[test]
    fn select_append_respects_cap_and_drains() {
        let first = vec![entry("t1", "info", "a")];
        let (_r, cursor, _rot) = select_entries(&first, &SyslogCursor::default(), 500);
        let grown = vec![
            entry("t1", "info", "a"),
            entry("t2", "info", "b"),
            entry("t3", "info", "c"),
            entry("t4", "info", "d"),
            entry("t5", "info", "e"),
        ];
        // Cap 2: emit only the first two new entries this cycle.
        let (range, cursor2, rotated) = select_entries(&grown, &cursor, 2);
        assert_eq!(range, 1..3);
        assert_eq!(cursor2.last_count, 3);
        assert!(!rotated);
        // Next cycle drains the remainder oldest-first.
        let (range2, cursor3, _rot2) = select_entries(&grown, &cursor2, 2);
        assert_eq!(range2, 3..5);
        assert_eq!(cursor3.last_count, 5);
    }

    #[test]
    fn select_empty_after_nonempty_is_rotation() {
        let first = vec![entry("t1", "info", "a"), entry("t2", "info", "b")];
        let (_r, cursor, _rot) = select_entries(&first, &SyslogCursor::default(), 500);
        let (range, cursor2, rotated) = select_entries(&[], &cursor, 500);
        assert_eq!(range, 0..0);
        assert_eq!(cursor2, SyslogCursor::default());
        assert!(rotated, "truncation to empty is a rotation");
    }

    #[tokio::test]
    async fn run_cycle_writes_file_and_persists_cursor() {
        use crate::api::fixtures::FixtureClient;
        use crate::clock::FakeClock;
        use crate::config::Config;
        use crate::domain::snapshot::SnapshotStatus;
        use crate::outputs::state_store::StateStore;
        use std::sync::atomic::AtomicBool;

        let temp = tempfile::tempdir().unwrap();
        let out_dir = temp.path().join("syslog-out");
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let client = Arc::new(FixtureClient::new(temp.path().to_path_buf()));
        client.with_payload(
            "system_syslog",
            br#"[{"key":"1","val":{"Time":"t1","Level":"info","Message":"boot"}},{"key":"2","val":{"Time":"t2","Level":"err","Message":"fail"}}]"#.to_vec(),
        );
        let mut config: Config = toml::from_str(
            r#"
            [switch]
            instance = "sw"
            url = "http://127.0.0.1"
            username_file = "/tmp/username"
            password_file = "/tmp/password"
            state_directory = "/tmp/state"
            "#,
        )
        .unwrap();
        config.post_process();
        config.collectors.syslog.enabled = true;
        config.collectors.syslog.directory = out_dir.clone();
        let now = chrono::Utc::now();
        let mut registry = prometheus_client::registry::Registry::default();
        let ctx = CollectorCtx {
            client,
            config: config.clone(),
            clock: Arc::new(FakeClock::new(now)),
            observations: None,
            state: Arc::new(StateStore::new(state_dir.clone())),
            self_metrics: crate::outputs::prometheus::SelfMetrics::new(&mut registry),
            instance: Arc::from("sw"),
        };
        let (collector, _renderer) = SyslogCollector::new(
            &config.collectors.syslog,
            ".tmp".to_string(),
            ".ndjson".to_string(),
        );
        let meta = SnapshotMeta {
            snapshot_id: ulid::Ulid::new(),
            collector: "syslog",
            source_type: "qss_syslog",
            source_instance: Arc::from("sw"),
            started_at: now,
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        };
        let report = collector.run_cycle(&ctx, &meta).await.expect("run_cycle");
        assert_eq!(report.records_emitted, 2);
        let sealed: Vec<_> = std::fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("ndjson"))
            .collect();
        assert_eq!(sealed.len(), 1, "one sealed file per cycle");
        let cursor = ctx
            .state
            .load::<SyslogCursor>("syslog")
            .expect("cursor persisted");
        assert_eq!(cursor.data.last_count, 2);
    }
}
