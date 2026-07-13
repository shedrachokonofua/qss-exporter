//! `qss-exporter check` — device-contacting preflight checks.
//!
//! The command performs local checks, validates every enabled collector response
//! against its typed schema, and logs out again before returning. It never starts
//! the runtime, takes the process lock, or writes observation files.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use reqwest::Certificate;
use serde_json::json;
use tokio::net::TcpListener;

use crate::api::client::{ProductionClient, RequestMetrics};
use crate::api::endpoints::{
    ABOUT, LACP_GROUP, LACP_INFO, LLDP_NEIGHBORS, MAC_FDB, PORTS_CABLE, PORTS_DDM, PORTS_FEC,
    PORTS_STATISTICS, PORTS_STATUS, SYSTEM_BOARD, SYSTEM_INFO, SYSTEM_SENSOR, SYSTEM_SYSLOG,
};
use crate::api::session::SessionMetrics;
use crate::api::{ApiClient, ApiError};
use crate::collectors;
use crate::config::{self, Config, Credentials};
use crate::domain::observation::ObservationRecord;
use crate::domain::ports::parse_port_key;
use crate::outputs::ndjson::encode_line;
use crate::outputs::prometheus::SelfMetrics;
use prometheus_client::registry::Registry;

/// One check result line.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

/// Status of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Fail,
    Skip,
}

impl std::fmt::Display for CheckResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            CheckStatus::Ok => write!(formatter, "ok: {}", self.name),
            CheckStatus::Fail => write!(formatter, "FAIL: {}: {}", self.name, self.detail),
            CheckStatus::Skip => write!(formatter, "skip: {}: {}", self.name, self.detail),
        }
    }
}

const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_NDJSON_LINE: usize = 262_144;

/// Run all checks in their documented order.
///
/// Configuration errors are fatal to the check sequence and are returned as a
/// single `config` failure. Every later check is represented in the result list;
/// prerequisites that prevent device contact are reported as failures rather
/// than being silently omitted.
pub async fn check(config_path: &str) -> Vec<CheckResult> {
    let path = Path::new(config_path);
    let config = match config::load_config(path)
        .and_then(|loaded| config::validate_config(&loaded).map(|()| loaded))
    {
        Ok(config) => config,
        Err(error) => {
            return vec![CheckResult {
                name: "config",
                status: CheckStatus::Fail,
                detail: error.to_string(),
            }];
        }
    };

    let mut results = vec![ok("config")];

    let credentials = match Credentials::load(&config.switch) {
        Ok(credentials) => {
            results.push(ok("credentials"));
            Some(credentials)
        }
        Err(error) => {
            results.push(fail("credentials", error.to_string()));
            None
        }
    };

    check_state_directory(&config, &mut results);
    check_tls_config(&config, &mut results);

    let client = if let Some(credentials) = credentials {
        let mut registry = Registry::default();
        let self_metrics = Arc::new(SelfMetrics::new(&mut registry));
        match ProductionClient::new(
            &config.switch,
            &credentials,
            Arc::clone(&self_metrics) as Arc<dyn RequestMetrics>,
            Arc::clone(&self_metrics) as Arc<dyn SessionMetrics>,
        ) {
            Ok(client) => Some(Arc::new(client)),
            Err(error) => {
                let detail = api_detail(&error);
                append_remote_prerequisite_failures(&config, &mut results, &detail);
                None
            }
        }
    } else {
        append_remote_prerequisite_failures(&config, &mut results, "auth: credentials unavailable");
        None
    };

    if let Some(client) = client {
        check_about(&client, &mut results).await;
        check_login(&client, &mut results).await;
        check_enabled_collectors(&config, &client, &mut results).await;
        check_observation_directory(&config, &mut results);
        check_record_encoding(&mut results);
        check_rotation_config(&config, &mut results);
        check_listener_config(config.server.listen, &mut results).await;
        check_session_exit(&client, &mut results).await;
    } else {
        // Local checks remain useful even when credentials or TLS prevented
        // constructing a client.
        check_observation_directory(&config, &mut results);
        check_record_encoding(&mut results);
        check_rotation_config(&config, &mut results);
        check_listener_config(config.server.listen, &mut results).await;
        results.push(fail("session-exit", "auth: session client unavailable"));
    }

    results
}

fn ok(name: &'static str) -> CheckResult {
    CheckResult {
        name,
        status: CheckStatus::Ok,
        detail: String::new(),
    }
}

fn fail(name: &'static str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        name,
        status: CheckStatus::Fail,
        detail: detail.into(),
    }
}

fn skip(name: &'static str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        name,
        status: CheckStatus::Skip,
        detail: detail.into(),
    }
}

fn api_detail(error: &ApiError) -> String {
    format!("{}: {error}", error.class().as_str())
}

fn append_remote_prerequisite_failures(
    config: &Config,
    results: &mut Vec<CheckResult>,
    detail: &str,
) {
    results.push(fail("about", detail));
    results.push(fail("login", detail));
    for (name, enabled) in enabled_collectors(config) {
        if enabled {
            results.push(fail(name, detail));
        }
    }
}

fn enabled_collectors(config: &Config) -> [(&'static str, bool); 11] {
    [
        ("read-device_info", config.collectors.device_info.enabled),
        ("read-sensor", config.collectors.sensor.enabled),
        ("read-port_stats", config.collectors.port_stats.enabled),
        ("read-port_status", config.collectors.port_status.enabled),
        ("read-ddm", config.collectors.ddm.enabled),
        ("read-cable", config.collectors.cable.enabled),
        ("read-fec", config.collectors.fec.enabled),
        ("read-lacp", config.collectors.lacp.enabled),
        ("read-lldp", config.collectors.lldp.enabled),
        ("read-mac_fdb", config.collectors.mac_fdb.enabled),
        ("read-syslog", config.collectors.syslog.enabled),
    ]
}

fn check_state_directory(config: &Config, results: &mut Vec<CheckResult>) {
    let directory = &config.switch.state_directory;
    if directory.as_os_str().is_empty() {
        results.push(fail("state-directory", "state_directory is empty"));
        return;
    }

    if directory.is_dir() {
        if try_write_probe(directory) {
            results.push(ok("state-directory"));
        } else {
            results.push(fail(
                "state-directory",
                format!("{} is not writable", directory.display()),
            ));
        }
        return;
    }

    let parent = directory
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent.is_dir() && try_write_probe(parent) {
        results.push(CheckResult {
            name: "state-directory",
            status: CheckStatus::Ok,
            detail: format!("will create {}", directory.display()),
        });
    } else {
        results.push(fail(
            "state-directory",
            format!("parent {} is not writable", parent.display()),
        ));
    }
}

fn try_write_probe(directory: &Path) -> bool {
    let path = directory.join(format!(".qss-exporter-check-{}", unique_suffix()));
    let result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|file| file.sync_all());
    let removed = fs::remove_file(&path).is_ok();
    result.is_ok() && removed
}

fn check_tls_config(config: &Config, results: &mut Vec<CheckResult>) {
    if config.switch.tls_insecure {
        results.push(skip(
            "tls-config",
            "TLS verification disabled by config (accepted risk)",
        ));
        return;
    }

    let path = &config.switch.tls_ca_file;
    if path.as_os_str().is_empty() {
        // Validation has already rejected this for HTTPS; this branch is used
        // only for explicitly insecure HTTP development configurations.
        results.push(ok("tls-config"));
        return;
    }

    match fs::read(path) {
        Ok(pem) => match Certificate::from_pem(&pem) {
            Ok(_) => results.push(ok("tls-config")),
            Err(error) => results.push(fail(
                "tls-config",
                format!("parse: invalid CA certificate: {error}"),
            )),
        },
        Err(error) => results.push(fail(
            "tls-config",
            format!("io: cannot read {}: {error}", path.display()),
        )),
    }
}

async fn check_about(client: &Arc<ProductionClient>, results: &mut Vec<CheckResult>) {
    let result = tokio::time::timeout(CHECK_TIMEOUT, client.get(ABOUT)).await;
    match result {
        Err(_) => results.push(fail("about", "timeout: request timed out")),
        Ok(Err(error)) => results.push(fail("about", api_detail(&error))),
        Ok(Ok(payload)) => match collectors::device_info::parse_about(&payload.bytes) {
            Ok(about) if about.api_version.as_deref() == Some("v2") => {
                results.push(ok("about"));
            }
            Ok(about) => results.push(fail(
                "about",
                format!(
                    "version_unsupported: API version is {:?}, expected v2",
                    about.api_version
                ),
            )),
            Err(error) => results.push(fail("about", format!("parse: {error}"))),
        },
    }
}

async fn check_login(client: &Arc<ProductionClient>, results: &mut Vec<CheckResult>) {
    match tokio::time::timeout(CHECK_TIMEOUT, client.login()).await {
        Err(_) => results.push(fail("login", "timeout: login timed out")),
        Ok(Ok(())) => results.push(ok("login")),
        Ok(Err(error)) => results.push(fail("login", api_detail(&error))),
    }
}

async fn check_enabled_collectors(
    config: &Config,
    client: &Arc<ProductionClient>,
    results: &mut Vec<CheckResult>,
) {
    if config.collectors.device_info.enabled {
        let result = read_device_info(client).await;
        results.push(result);
    }
    if config.collectors.sensor.enabled {
        results.push(
            read_one("read-sensor", client, SYSTEM_SENSOR, |bytes| {
                collectors::sensor::parse_sensor_data(bytes).map(|_| ())
            })
            .await,
        );
    }
    if config.collectors.port_stats.enabled {
        results.push(
            read_one("read-port_stats", client, PORTS_STATISTICS, |bytes| {
                collectors::port_stats::parse_port_stats(bytes).map(|_| ())
            })
            .await,
        );
    }
    if config.collectors.port_status.enabled {
        results.push(
            read_one("read-port_status", client, PORTS_STATUS, |bytes| {
                let rows = collectors::port_status::parse_port_status(bytes)?;
                if rows
                    .iter()
                    .any(|row| parse_port_key(&row.key).is_some() && row.val.link.is_some())
                {
                    Ok(())
                } else {
                    Err("no link field resolved".to_string())
                }
            })
            .await,
        );
    }
    if config.collectors.ddm.enabled {
        results.push(
            read_one("read-ddm", client, PORTS_DDM, |bytes| {
                collectors::ddm::parse_ddm(bytes).map(|_| ())
            })
            .await,
        );
    }
    if config.collectors.cable.enabled {
        results.push(
            read_one("read-cable", client, PORTS_CABLE, |bytes| {
                let rows = collectors::cable::parse_cable(bytes)?;
                if rows
                    .iter()
                    .any(|row| parse_port_key(&row.key).is_some() && row.val.state.is_some())
                {
                    Ok(())
                } else {
                    Err("no cable status field resolved".to_string())
                }
            })
            .await,
        );
    }
    if config.collectors.fec.enabled {
        results.push(
            read_one("read-fec", client, PORTS_FEC, |bytes| {
                let rows = collectors::fec::parse_fec(bytes)?;
                if rows.iter().any(|row| {
                    parse_port_key(&row.key).is_some()
                        && (row.val.corrected.is_some() || row.val.uncorrected.is_some())
                }) {
                    Ok(())
                } else {
                    Err("no FEC field resolved".to_string())
                }
            })
            .await,
        );
    }
    if config.collectors.lacp.enabled {
        results.push(read_lacp(client).await);
    }
    if config.collectors.lldp.enabled {
        results.push(
            read_one("read-lldp", client, LLDP_NEIGHBORS, |bytes| {
                let rows = collectors::lldp::parse_lldp_neighbors(bytes)?;
                if rows.iter().all(|row| {
                    parse_port_key(&row.key).is_some()
                        && !row.val.chassis_id.is_empty()
                        && !row.val.port_id.is_empty()
                }) {
                    Ok(())
                } else {
                    Err("malformed LLDP neighbor row".to_string())
                }
            })
            .await,
        );
    }
    if config.collectors.mac_fdb.enabled {
        results.push(
            read_one("read-mac_fdb", client, MAC_FDB, |bytes| {
                let rows = collectors::mac_fdb::parse_fdb(bytes)?;
                if rows.iter().all(|row| {
                    row.val
                        .mac
                        .as_ref()
                        .is_some_and(|mac| normalize_mac(&mac.0).is_some())
                }) {
                    Ok(())
                } else {
                    Err("malformed MAC FDB row".to_string())
                }
            })
            .await,
        );
    }
    if config.collectors.syslog.enabled {
        results.push(
            read_one("read-syslog", client, SYSTEM_SYSLOG, |bytes| {
                collectors::syslog::parse_syslog(bytes).map(|_| ())
            })
            .await,
        );
    }
}

async fn read_device_info(client: &Arc<ProductionClient>) -> CheckResult {
    let about = read_payload(client, ABOUT).await;
    let board = read_payload(client, SYSTEM_BOARD).await;
    let info = read_payload(client, SYSTEM_INFO).await;
    let (about, board, info) = match (about, board, info) {
        (Ok(about), Ok(board), Ok(info)) => (about, board, info),
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
            return fail("read-device_info", api_detail(&error));
        }
    };
    if let Err(error) = collectors::device_info::parse_about(&about.bytes) {
        return fail("read-device_info", format!("parse: {error}"));
    }
    if let Err(error) = collectors::device_info::parse_board(&board.bytes) {
        return fail("read-device_info", format!("parse: {error}"));
    }
    match collectors::device_info::parse_info(&info.bytes) {
        Ok(_) => ok("read-device_info"),
        Err(error) => fail("read-device_info", format!("parse: {error}")),
    }
}

async fn read_lacp(client: &Arc<ProductionClient>) -> CheckResult {
    let info = read_payload(client, LACP_INFO).await;
    let groups = read_payload(client, LACP_GROUP).await;
    let (info, groups) = match (info, groups) {
        (Ok(info), Ok(groups)) => (info, groups),
        (Err(error), _) | (_, Err(error)) => return fail("read-lacp", api_detail(&error)),
    };
    if let Err(error) = collectors::lacp::parse_lacp_info(&info.bytes) {
        return fail("read-lacp", format!("parse: {error}"));
    }
    match collectors::lacp::parse_lacp_groups(&groups.bytes) {
        Ok(_) => ok("read-lacp"),
        Err(error) => fail("read-lacp", format!("parse: {error}")),
    }
}

async fn read_one<F>(
    name: &'static str,
    client: &Arc<ProductionClient>,
    endpoint: &'static crate::api::endpoints::Endpoint,
    parser: F,
) -> CheckResult
where
    F: FnOnce(&[u8]) -> Result<(), String>,
{
    match read_payload(client, endpoint).await {
        Err(error) => fail(name, api_detail(&error)),
        Ok(payload) => match parser(&payload.bytes) {
            Ok(()) => ok(name),
            Err(error) => fail(name, format!("parse: {error}")),
        },
    }
}

async fn read_payload(
    client: &Arc<ProductionClient>,
    endpoint: &'static crate::api::endpoints::Endpoint,
) -> Result<crate::api::Payload, ApiError> {
    match tokio::time::timeout(CHECK_TIMEOUT, client.get(endpoint)).await {
        Ok(result) => result,
        Err(_) => Err(ApiError::Timeout),
    }
}

fn normalize_mac(value: &str) -> Option<String> {
    let hex: String = value
        .chars()
        .filter(|character| character.is_ascii_hexdigit())
        .collect();
    if hex.len() != 12 {
        return None;
    }
    Some(
        hex.to_ascii_lowercase()
            .as_bytes()
            .chunks(2)
            .map(std::str::from_utf8)
            .collect::<Result<Vec<_>, _>>()
            .ok()?
            .join(":"),
    )
}

fn check_observation_directory(config: &Config, results: &mut Vec<CheckResult>) {
    if !config.observations.enabled {
        results.push(skip(
            "observation-directory",
            "observations disabled by config",
        ));
        return;
    }
    let directory = &config.observations.directory;
    if directory.is_dir() {
        // Directory exists: probe writability with a staging-suffixed file.
        let path = directory.join(format!(
            ".qss-exporter-check-{}{}",
            unique_suffix(),
            config.observations.staging_suffix
        ));
        let guard = ProbeGuard { path: path.clone() };
        let result = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| {
                file.write_all(b"qss-exporter check\n")?;
                file.sync_all()
            });
        drop(guard);
        match result {
            Ok(()) => results.push(ok("observation-directory")),
            Err(error) => results.push(fail(
                "observation-directory",
                format!("io: probe failed: {error}"),
            )),
        }
    } else {
        // Directory does not exist: walk upward to the nearest existing
        // ancestor and probe writability there, mirroring runtime's
        // create_dir_all behavior.
        let mut ancestor = directory.as_path();
        loop {
            // Use symlink_metadata so dangling symlinks are treated as
            // existing (unusable) components rather than skipped.
            match std::fs::symlink_metadata(ancestor) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    results.push(fail(
                        "observation-directory",
                        format!("{}: metadata error: {e}", ancestor.display()),
                    ));
                    return;
                }
            }
            match ancestor.parent() {
                Some(parent) => ancestor = parent,
                None => {
                    results.push(fail(
                        "observation-directory",
                        format!("{}: no writable ancestor found", directory.display()),
                    ));
                    return;
                }
            }
        }
        if !ancestor.is_dir() {
            results.push(fail(
                "observation-directory",
                format!(
                    "{}: ancestor {} is not a directory",
                    directory.display(),
                    ancestor.display()
                ),
            ));
            return;
        }
        let probe = ancestor.join(format!(
            ".qss-exporter-check-{}{}",
            unique_suffix(),
            config.observations.staging_suffix
        ));
        let guard = ProbeGuard {
            path: probe.clone(),
        };
        let result = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .and_then(|mut file| {
                file.write_all(b"qss-exporter check\n")?;
                file.sync_all()
            });
        drop(guard);
        match result {
            Ok(()) => results.push(ok("observation-directory")),
            Err(error) => results.push(fail(
                "observation-directory",
                format!("io: ancestor probe failed: {error}"),
            )),
        }
    }
}

struct ProbeGuard {
    path: PathBuf,
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn check_record_encoding(results: &mut Vec<CheckResult>) {
    let now = Utc::now();
    let record = ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id: "check-record".to_string(),
        snapshot_id: "check-snapshot".to_string(),
        source_instance: Arc::from("check"),
        source_type: "qss_switch",
        kind: "device",
        event: None,
        ip_address: None,
        mac_address: None,
        hostname: Some("check".to_string()),
        interface: None,
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "authoritative".to_string(),
        attributes: serde_json::Map::new(),
    };
    let control = json!({
        "timestamp": now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "schema_version": 1,
        "observation_id": "check-control",
        "kind": "snapshot_complete",
        "snapshot_id": "check-snapshot",
        "source_instance": "check",
        "source_type": "qss_switch",
        "collector": "check",
        "status": "complete",
        "record_count": 1,
    });
    let mut buffer = Vec::new();
    let record_ok = encode_line(&record, &mut buffer)
        .and_then(|()| {
            serde_json::from_slice::<serde_json::Value>(&buffer).map_err(|error| {
                crate::outputs::observations::WriteError::Failed(error.to_string())
            })
        })
        .is_ok();
    let control_ok = encode_line(&control, &mut buffer)
        .and_then(|()| {
            serde_json::from_slice::<serde_json::Value>(&buffer).map_err(|error| {
                crate::outputs::observations::WriteError::Failed(error.to_string())
            })
        })
        .is_ok();
    let oversized = "x".repeat(MAX_NDJSON_LINE - 1);
    let cap_ok = encode_line(&oversized, &mut buffer).is_err();
    if record_ok && control_ok && cap_ok {
        results.push(ok("record-encoding"));
    } else {
        results.push(fail(
            "record-encoding",
            "parse: NDJSON record/control round-trip or 256 KiB cap failed",
        ));
    }
}

fn check_rotation_config(config: &Config, results: &mut Vec<CheckResult>) {
    let observations = &config.observations;
    if observations.staging_suffix == observations.sealed_suffix {
        results.push(fail(
            "rotation-config",
            "io: staging_suffix and sealed_suffix must differ",
        ));
        return;
    }
    let quarantine = observations.directory.join("quarantine");
    if quarantine.exists() && !quarantine.is_dir() {
        results.push(fail(
            "rotation-config",
            format!(
                "io: quarantine path {} is not a directory",
                quarantine.display()
            ),
        ));
    } else {
        results.push(ok("rotation-config"));
    }
}

async fn check_listener_config(listen: SocketAddr, results: &mut Vec<CheckResult>) {
    match TcpListener::bind(listen).await {
        Ok(listener) => {
            drop(listener);
            results.push(ok("listener-config"));
        }
        Err(error) => results.push(fail(
            "listener-config",
            format!("io: cannot bind {listen}: {error}"),
        )),
    }
}

async fn check_session_exit(client: &Arc<ProductionClient>, results: &mut Vec<CheckResult>) {
    match tokio::time::timeout(CHECK_TIMEOUT, client.exit_for_check()).await {
        Err(_) => results.push(fail("session-exit", "timeout: exit timed out")),
        Ok(Ok(())) => results.push(ok("session-exit")),
        Ok(Err(error)) => results.push(fail("session-exit", api_detail(&error))),
    }
}

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos())
}

/// Returns true when no check failed.
pub fn all_ok(results: &[CheckResult]) -> bool {
    results
        .iter()
        .all(|result| result.status != CheckStatus::Fail)
}

/// Process exit status for a completed check run (usage errors are handled by
/// the CLI parser and use status 2 before this function is called).
pub fn exit_code(results: &[CheckResult]) -> u8 {
    if all_ok(results) { 0 } else { 1 }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn result_display_matches_contract() {
        assert_eq!(ok("config").to_string(), "ok: config");
        assert_eq!(
            fail("about", "parse: bad").to_string(),
            "FAIL: about: parse: bad"
        );
        assert_eq!(
            skip("tls-config", "accepted risk").to_string(),
            "skip: tls-config: accepted risk"
        );
    }

    #[test]
    fn all_ok_ignores_skips() {
        assert!(all_ok(&[ok("config"), skip("tls-config", "risk")]));
        assert!(!all_ok(&[ok("config"), fail("about", "timeout: x")]));
    }

    #[test]
    fn mac_normalization_is_strict() {
        assert_eq!(
            normalize_mac("AA:BB:CC:DD:EE:FF"),
            Some("aa:bb:cc:dd:ee:ff".to_string())
        );
        assert!(normalize_mac("not-a-mac").is_none());
    }

    fn test_config_with_obs(obs_dir: &std::path::Path) -> Config {
        let text = format!(
            r#"
[server]
listen = "127.0.0.1:0"
shutdown_timeout = "3s"
[switch]
instance = "test"
url = "https://127.0.0.1"
username_file = "/dev/null"
password_file = "/dev/null"
tls_insecure = true
state_directory = "/tmp/qss-check-test"
request_timeout = "5s"
[observations]
enabled = true
directory = "{obs}"
staging_suffix = ".tmp"
sealed_suffix = ".ndjson"
max_records_per_file = 5000
max_open_duration = "2s"
emergency_max_age = "7d"
"#,
            obs = obs_dir.display()
        );
        let mut config: Config = toml::from_str(&text).unwrap();
        config.post_process();
        config
    }

    #[test]
    fn observation_directory_existing_writable() {
        let tmp = tempfile::tempdir().unwrap();
        let config = test_config_with_obs(tmp.path());
        let mut results = Vec::new();
        check_observation_directory(&config, &mut results);
        assert_eq!(results[0].status, CheckStatus::Ok);
    }

    #[test]
    fn observation_directory_missing_leaf() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        let config = test_config_with_obs(&missing);
        let mut results = Vec::new();
        check_observation_directory(&config, &mut results);
        assert_eq!(results[0].status, CheckStatus::Ok, "should probe parent");
    }

    #[test]
    fn observation_directory_nested_missing_path() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("a").join("b").join("c");
        let config = test_config_with_obs(&nested);
        let mut results = Vec::new();
        check_observation_directory(&config, &mut results);
        assert_eq!(
            results[0].status,
            CheckStatus::Ok,
            "should walk to ancestor"
        );
    }

    #[test]
    fn observation_directory_unusable_ancestor() {
        let tmp = tempfile::tempdir().unwrap();
        let blocker = tmp.path().join("blocker");
        std::fs::write(&blocker, b"not a dir").unwrap();
        let nested = blocker.join("child");
        let config = test_config_with_obs(&nested);
        let mut results = Vec::new();
        check_observation_directory(&config, &mut results);
        assert_eq!(
            results[0].status,
            CheckStatus::Fail,
            "ancestor is a file, not a directory"
        );
    }

    #[cfg(unix)]
    #[test]
    fn observation_directory_dangling_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("dangling");
        std::os::unix::fs::symlink("/nonexistent/path", &link).unwrap();
        let nested = link.join("child");
        let config = test_config_with_obs(&nested);
        let mut results = Vec::new();
        check_observation_directory(&config, &mut results);
        assert_eq!(
            results[0].status,
            CheckStatus::Fail,
            "dangling symlink should be detected"
        );
    }

    #[test]
    fn observation_directory_overlong_component_fails() {
        let tmp = tempfile::tempdir().unwrap();
        // A component longer than NAME_MAX (typically 255 bytes).
        let long_name = "x".repeat(300);
        let overlong = tmp.path().join(long_name).join("child");
        let config = test_config_with_obs(&overlong);
        let mut results = Vec::new();
        check_observation_directory(&config, &mut results);
        assert_eq!(
            results[0].status,
            CheckStatus::Fail,
            "overlong component should fail metadata check"
        );
    }
}
