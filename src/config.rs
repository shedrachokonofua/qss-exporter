//! Configuration parsing and validation

use std::fmt;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Top-level configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    pub switch: SwitchConfig,
    #[serde(default)]
    pub observations: ObservationsConfig,
    #[serde(default)]
    pub collectors: CollectorsConfig,
}

impl Config {
    /// Apply derived defaults after deserialization.
    /// Collector timeouts default to `min(interval, 30s)` when not explicitly set.
    pub fn post_process(&mut self) {
        let max_timeout = Duration::from_secs(30);
        let apply = |cfg: &mut CollectorConfig| {
            if cfg.timeout == Duration::ZERO {
                cfg.timeout = cfg.interval.min(max_timeout);
            }
        };
        apply(&mut self.collectors.device_info);
        apply(&mut self.collectors.sensor);
        apply(&mut self.collectors.port_stats);
        apply(&mut self.collectors.port_status);
        apply(&mut self.collectors.ddm);
        apply(&mut self.collectors.cable);
        apply(&mut self.collectors.fec);
        apply(&mut self.collectors.lacp);
        apply(&mut self.collectors.lldp);
        apply(&mut self.collectors.mac_fdb);
        if self.collectors.syslog.timeout == Duration::ZERO {
            self.collectors.syslog.timeout = self.collectors.syslog.interval.min(max_timeout);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default = "default_shutdown_timeout", with = "awhile::serde")]
    pub shutdown_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            shutdown_timeout: default_shutdown_timeout(),
        }
    }
}

fn default_listen() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 9343)
}

fn default_shutdown_timeout() -> Duration {
    Duration::from_secs(15)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchConfig {
    pub instance: String,
    pub url: String,
    pub username_file: PathBuf,
    pub password_file: PathBuf,
    #[serde(default)]
    pub tls_ca_file: PathBuf,
    #[serde(default)]
    pub tls_insecure: bool,
    #[serde(default)]
    pub insecure_http: bool,
    #[serde(default = "default_request_timeout", with = "awhile::serde")]
    pub request_timeout: Duration,
    #[serde(default = "default_max_in_flight")]
    pub max_in_flight: usize,
    #[serde(default = "default_min_request_spacing", with = "awhile::serde")]
    pub min_request_spacing: Duration,
    pub state_directory: PathBuf,
}

fn default_request_timeout() -> Duration {
    Duration::from_secs(10)
}

fn default_max_in_flight() -> usize {
    1
}

fn default_min_request_spacing() -> Duration {
    Duration::from_millis(200)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub directory: PathBuf,
    #[serde(default = "default_staging_suffix")]
    pub staging_suffix: String,
    #[serde(default = "default_sealed_suffix")]
    pub sealed_suffix: String,
    #[serde(default = "default_max_records_per_file")]
    pub max_records_per_file: usize,
    #[serde(default = "default_max_open_duration", with = "awhile::serde")]
    pub max_open_duration: Duration,
    #[serde(default = "default_emergency_max_age", with = "awhile::serde")]
    pub emergency_max_age: Duration,
    #[serde(default = "default_emergency_max_bytes")]
    pub emergency_max_bytes: u64,
}

impl Default for ObservationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            directory: PathBuf::new(),
            staging_suffix: default_staging_suffix(),
            sealed_suffix: default_sealed_suffix(),
            max_records_per_file: default_max_records_per_file(),
            max_open_duration: default_max_open_duration(),
            emergency_max_age: default_emergency_max_age(),
            emergency_max_bytes: default_emergency_max_bytes(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectorsConfig {
    #[serde(default)]
    pub device_info: CollectorConfig,
    #[serde(default)]
    pub sensor: CollectorConfig,
    #[serde(default)]
    pub port_stats: CollectorConfig,
    #[serde(default)]
    pub port_status: CollectorConfig,
    #[serde(default)]
    pub ddm: CollectorConfig,
    #[serde(default)]
    pub cable: CollectorConfig,
    #[serde(default)]
    pub fec: CollectorConfig,
    #[serde(default)]
    pub lacp: CollectorConfig,
    #[serde(default)]
    pub lldp: CollectorConfig,
    #[serde(default)]
    pub mac_fdb: CollectorConfig,
    #[serde(default)]
    pub syslog: SyslogCollectorConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: Duration::ZERO,
            timeout: Duration::ZERO,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyslogCollectorConfig {
    #[serde(default = "default_false")]
    pub enabled: bool,
    #[serde(default = "default_syslog_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
    #[serde(default)]
    pub directory: PathBuf,
    #[serde(default = "default_syslog_max_line_bytes")]
    pub max_line_bytes: usize,
    #[serde(default = "default_syslog_max_entries_per_cycle")]
    pub max_entries_per_cycle: usize,
}

impl Default for SyslogCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval: default_syslog_interval(),
            timeout: Duration::ZERO,
            directory: PathBuf::new(),
            max_line_bytes: default_syslog_max_line_bytes(),
            max_entries_per_cycle: default_syslog_max_entries_per_cycle(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

fn default_staging_suffix() -> String {
    ".tmp".to_string()
}

fn default_sealed_suffix() -> String {
    ".ndjson".to_string()
}

fn default_max_records_per_file() -> usize {
    5000
}

fn default_max_open_duration() -> Duration {
    Duration::from_secs(30)
}

fn default_emergency_max_age() -> Duration {
    Duration::from_secs(7 * 24 * 60 * 60)
}

fn default_emergency_max_bytes() -> u64 {
    256 * 1024 * 1024
}

fn default_syslog_interval() -> Duration {
    Duration::from_secs(60)
}

fn default_syslog_max_line_bytes() -> usize {
    2048
}

fn default_syslog_max_entries_per_cycle() -> usize {
    500
}

/// Collector defaults by name: (interval_seconds, default_enabled).
fn collector_defaults(name: &str) -> (Duration, bool) {
    match name {
        "device_info" => (Duration::from_secs(5 * 60), true),
        "sensor" => (Duration::from_secs(30), true),
        "port_stats" => (Duration::from_secs(30), true),
        "port_status" => (Duration::from_secs(30), true),
        "ddm" => (Duration::from_secs(30), true),
        "cable" => (Duration::from_secs(5 * 60), true),
        "fec" => (Duration::from_secs(2 * 60), true),
        "lacp" => (Duration::from_secs(5 * 60), true),
        "lldp" => (Duration::from_secs(2 * 60), true),
        "mac_fdb" => (Duration::from_secs(2 * 60), true),
        _ => (Duration::from_secs(30), true),
    }
}

/// Apply collector default intervals when not set explicitly.
pub fn apply_collector_defaults(config: &mut Config) {
    let apply = |cfg: &mut CollectorConfig, name: &str| {
        let (interval, enabled) = collector_defaults(name);
        if cfg.interval == Duration::ZERO {
            cfg.interval = interval;
        }
        // enabled is set by serde default, so no override needed.
        let _ = enabled;
    };
    apply(&mut config.collectors.device_info, "device_info");
    apply(&mut config.collectors.sensor, "sensor");
    apply(&mut config.collectors.port_stats, "port_stats");
    apply(&mut config.collectors.port_status, "port_status");
    apply(&mut config.collectors.ddm, "ddm");
    apply(&mut config.collectors.cable, "cable");
    apply(&mut config.collectors.fec, "fec");
    apply(&mut config.collectors.lacp, "lacp");
    apply(&mut config.collectors.lldp, "lldp");
    apply(&mut config.collectors.mac_fdb, "mac_fdb");
    if config.collectors.syslog.interval == Duration::ZERO {
        config.collectors.syslog.interval = default_syslog_interval();
    }
}

/// Loaded switch credentials.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl Credentials {
    /// Read username and password files, trim one trailing newline, and reject empty content.
    pub fn load(switch: &SwitchConfig) -> Result<Credentials, ConfigError> {
        let username = read_credential(&switch.username_file)?;
        let password = read_credential(&switch.password_file)?;
        Ok(Credentials { username, password })
    }
}

fn read_credential(path: &Path) -> Result<String, ConfigError> {
    let bytes = fs::read(path).map_err(|e| {
        ConfigError::new(format!(
            "cannot read credential file {}: {e}",
            path.display()
        ))
    })?;
    let mut s = String::from_utf8(bytes).map_err(|e| {
        ConfigError::new(format!(
            "credential file {} is not valid UTF-8: {e}",
            path.display()
        ))
    })?;
    if s.ends_with("\r\n") {
        s.truncate(s.len() - 2);
    } else if s.ends_with('\n') {
        s.truncate(s.len() - 1);
    }
    if s.is_empty() {
        return Err(ConfigError::new(format!(
            "credential file {} is empty after trimming trailing newline",
            path.display()
        )));
    }
    Ok(s)
}

/// Aggregated configuration error.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigError {
    problems: Vec<String>,
}

impl ConfigError {
    pub fn new(problem: String) -> Self {
        Self {
            problems: vec![problem],
        }
    }

    pub fn problems(&self) -> &[String] {
        &self.problems
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "configuration invalid:")?;
        for p in &self.problems {
            write!(f, "\n  - {p}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

/// Load and parse a TOML config file.
pub fn load_config(path: &Path) -> Result<Config, ConfigError> {
    let text = fs::read_to_string(path).map_err(|e| {
        ConfigError::new(format!("cannot read config file {}: {e}", path.display()))
    })?;
    let mut config: Config = toml::from_str(&text).map_err(|e| {
        ConfigError::new(format!("cannot parse config file {}: {e}", path.display()))
    })?;
    apply_collector_defaults(&mut config);
    config.post_process();
    Ok(config)
}

/// Validate a loaded config.
/// Returns `Ok(())` when valid, otherwise an aggregated `ConfigError` listing all problems.
pub fn validate_config(config: &Config) -> Result<(), ConfigError> {
    let mut problems = Vec::new();

    // instance
    if config.switch.instance.is_empty() {
        problems.push("[switch].instance is required and must be non-empty".to_string());
    } else if !config
        .switch
        .instance
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
    {
        problems.push(format!(
            "[switch].instance {:?} contains characters outside [A-Za-z0-9_.-]",
            config.switch.instance
        ));
    }

    // required non-empty file paths
    if config.switch.username_file.as_os_str().is_empty() {
        problems.push("[switch].username_file is required".to_string());
    }
    if config.switch.password_file.as_os_str().is_empty() {
        problems.push("[switch].password_file is required".to_string());
    }
    if config.switch.state_directory.as_os_str().is_empty() {
        problems.push("[switch].state_directory is required".to_string());
    }

    // url scheme
    if config.switch.url.is_empty() {
        problems.push("[switch].url is required".to_string());
    } else if !(config.switch.url.starts_with("https://")
        || config.switch.url.starts_with("http://"))
    {
        problems.push(format!(
            "[switch].url {:?} must use https:// (or http:// when insecure_http is true)",
            config.switch.url
        ));
    } else if config.switch.url.starts_with("http://") && !config.switch.insecure_http {
        problems.push("[switch].url uses http:// but insecure_http is false".to_string());
    }

    // url path component
    if let Some(rest) = config
        .switch
        .url
        .strip_prefix("https://")
        .or(config.switch.url.strip_prefix("http://"))
    {
        let path_start = rest.find('/');
        if let Some(idx) = path_start {
            let path = &rest[idx..];
            if path != "/" {
                problems.push(format!(
                    "[switch].url {:?} has a path component ({path}); endpoint paths are appended to the base URL",
                    config.switch.url
                ));
            }
        }
    }

    // tls_ca_file requirement
    if config.switch.url.starts_with("https://")
        && !config.switch.tls_insecure
        && config.switch.tls_ca_file.as_os_str().is_empty()
    {
        problems.push(
            "[switch].tls_ca_file is required for https:// unless tls_insecure is true".to_string(),
        );
    }

    // listen address
    if is_unspecified(&config.server.listen.ip()) {
        problems.push(format!(
            "[server].listen {} is an unspecified address; listen must be loopback or a specific internal address",
            config.server.listen
        ));
    }

    // max_in_flight
    if config.switch.max_in_flight == 0 || config.switch.max_in_flight > 4 {
        problems.push(format!(
            "[switch].max_in_flight must be between 1 and 4, got {}",
            config.switch.max_in_flight
        ));
    }

    // max_records_per_file
    if config.observations.max_records_per_file == 0
        || config.observations.max_records_per_file > 1_000_000
    {
        problems.push(format!(
            "[observations].max_records_per_file {} must be between 1 and 1,000,000",
            config.observations.max_records_per_file
        ));
    }

    // min_request_spacing
    if config.switch.min_request_spacing > Duration::from_secs(5) {
        problems.push(format!(
            "[switch].min_request_spacing {:?} exceeds the maximum of 5s",
            config.switch.min_request_spacing
        ));
    }

    // observation suffix rules
    let staging = &config.observations.staging_suffix;
    let sealed = &config.observations.sealed_suffix;
    if !staging.starts_with('.') {
        problems.push(format!(
            "[observations].staging_suffix {staging:?} must start with '.'"
        ));
    }
    if !sealed.starts_with('.') {
        problems.push(format!(
            "[observations].sealed_suffix {sealed:?} must start with '.'"
        ));
    }
    if staging == sealed {
        problems.push(format!(
            "[observations].staging_suffix and sealed_suffix must be distinct, both are {staging:?}"
        ));
    }
    if staging.ends_with(sealed) || sealed.ends_with(staging) {
        problems.push(format!(
            "[observations].staging_suffix {staging:?} and sealed_suffix {sealed:?} must not be suffixes of one another"
        ));
    }

    // emergency bounds
    if config.observations.emergency_max_bytes < 1024 * 1024 {
        problems.push(format!(
            "[observations].emergency_max_bytes {} is less than 1 MiB",
            config.observations.emergency_max_bytes
        ));
    }

    // observation directory
    if config.observations.enabled && config.observations.directory.as_os_str().is_empty() {
        problems.push(
            "[observations].directory is required when observations.enabled is true".to_string(),
        );
    }

    // syslog directory
    if config.collectors.syslog.enabled && config.collectors.syslog.directory.as_os_str().is_empty()
    {
        problems.push(
            "[collectors.syslog].directory is required when syslog collector is enabled"
                .to_string(),
        );
    }

    // collector intervals/timeouts
    check_collector(
        &mut problems,
        "device_info",
        config.collectors.device_info.interval,
        config.collectors.device_info.timeout,
    );
    check_collector(
        &mut problems,
        "sensor",
        config.collectors.sensor.interval,
        config.collectors.sensor.timeout,
    );
    check_collector(
        &mut problems,
        "port_stats",
        config.collectors.port_stats.interval,
        config.collectors.port_stats.timeout,
    );
    check_collector(
        &mut problems,
        "port_status",
        config.collectors.port_status.interval,
        config.collectors.port_status.timeout,
    );
    check_collector(
        &mut problems,
        "ddm",
        config.collectors.ddm.interval,
        config.collectors.ddm.timeout,
    );
    check_collector(
        &mut problems,
        "cable",
        config.collectors.cable.interval,
        config.collectors.cable.timeout,
    );
    check_collector(
        &mut problems,
        "fec",
        config.collectors.fec.interval,
        config.collectors.fec.timeout,
    );
    check_collector(
        &mut problems,
        "lacp",
        config.collectors.lacp.interval,
        config.collectors.lacp.timeout,
    );
    check_collector(
        &mut problems,
        "lldp",
        config.collectors.lldp.interval,
        config.collectors.lldp.timeout,
    );
    check_collector(
        &mut problems,
        "mac_fdb",
        config.collectors.mac_fdb.interval,
        config.collectors.mac_fdb.timeout,
    );
    check_collector(
        &mut problems,
        "syslog",
        config.collectors.syslog.interval,
        config.collectors.syslog.timeout,
    );

    if problems.is_empty() {
        Ok(())
    } else {
        Err(ConfigError { problems })
    }
}

fn check_collector(problems: &mut Vec<String>, name: &str, interval: Duration, timeout: Duration) {
    let min_interval = Duration::from_secs(1);
    let max_interval = Duration::from_secs(24 * 60 * 60);
    if interval < min_interval || interval > max_interval {
        problems.push(format!(
            "[collectors.{name}].interval {interval:?} must be between 1s and 24h"
        ));
    }
    if timeout > interval {
        problems.push(format!(
            "[collectors.{name}].timeout {timeout:?} must not exceed interval {interval:?}"
        ));
    }
}

/// Returns true if `ip` is an unspecified address (0.0.0.0 or ::).
fn is_unspecified(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_unspecified(),
        IpAddr::V6(v6) => v6.is_unspecified(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;
    use tempfile::TempDir;

    fn minimal_config_text() -> String {
        r#"
[switch]
instance = "rack-switch"
url = "https://192.168.2.221"
username_file = "/run/credentials/qss-exporter.service/qss-username"
password_file = "/run/credentials/qss-exporter.service/qss-password"
tls_ca_file = "/etc/qss-exporter/switch-ca.pem"
state_directory = "/var/lib/qss-exporter"
max_in_flight = 1
min_request_spacing = "200ms"

[server]
listen = "127.0.0.1:9343"

[observations]
directory = "/var/lib/qss-exporter/observations"
staging_suffix = ".tmp"
sealed_suffix = ".ndjson"
emergency_max_bytes = 268435456
max_records_per_file = 5000
"#
        .to_string()
    }

    fn write_config(text: &str) -> (tempfile::NamedTempFile, Config) {
        let mut file = NamedTempFile::new().expect("temp file");
        file.write_all(text.as_bytes()).expect("write config");
        let config = load_config(file.path()).expect("load config");
        (file, config)
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../examples/qss-exporter.toml");
        let config = toml::from_str::<Config>(text).expect("example config should parse");
        validate_config(&config).expect("example config should be valid");
    }

    #[test]
    fn minimal_config_valid() {
        let (_, config) = write_config(&minimal_config_text());
        validate_config(&config).expect("minimal config should be valid");
    }

    #[test]
    fn duration_config_accepts_humantime_units_and_precision() {
        for (input, expected) in [
            ("1M", Duration::from_secs(2_630_016)),
            (
                "1h 2min 3s 456ms 789us 12ns",
                Duration::new(3_723, 456_789_012),
            ),
            ("250ms", Duration::from_millis(250)),
        ] {
            let config: ServerConfig =
                toml::from_str(&format!("shutdown_timeout = \"{input}\"")).unwrap();
            assert_eq!(config.shutdown_timeout, expected);
            let encoded = toml::to_string(&config).unwrap();
            let roundtrip: ServerConfig = toml::from_str(&encoded).unwrap();
            assert_eq!(roundtrip.shutdown_timeout, expected);
        }
    }

    #[test]
    fn empty_instance_rejected() {
        let text = minimal_config_text().replace("instance = \"rack-switch\"", "instance = \"\"");
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("empty instance should fail");
        assert!(err.problems().iter().any(|p| p.contains("instance")));
    }

    #[test]
    fn invalid_instance_charset_rejected() {
        let text = minimal_config_text()
            .replace("instance = \"rack-switch\"", "instance = \"rack switch\"");
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("invalid instance charset should fail");
        assert!(err.problems().iter().any(|p| p.contains("instance")));
    }

    #[test]
    fn http_without_insecure_http_rejected() {
        let text = minimal_config_text().replace(
            "url = \"https://192.168.2.221\"",
            "url = \"http://192.168.2.221\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("http without insecure_http should fail");
        assert!(err.problems().iter().any(|p| p.contains("insecure_http")));
    }

    #[test]
    fn url_path_component_rejected() {
        let text = minimal_config_text().replace(
            "url = \"https://192.168.2.221\"",
            "url = \"https://192.168.2.221/api\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("url path component should fail");
        assert!(err.problems().iter().any(|p| p.contains("path component")));
    }

    #[test]
    fn missing_ca_for_https_rejected() {
        let text = minimal_config_text().replace(
            "tls_ca_file = \"/etc/qss-exporter/switch-ca.pem\"",
            "tls_ca_file = \"\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("missing CA for https should fail");
        assert!(err.problems().iter().any(|p| p.contains("tls_ca_file")));
    }

    #[test]
    fn tls_insecure_allows_missing_ca() {
        let text = minimal_config_text().replace(
            "tls_ca_file = \"/etc/qss-exporter/switch-ca.pem\"",
            "tls_ca_file = \"\"\ntls_insecure = true",
        );
        let (_, config) = write_config(&text);
        validate_config(&config).expect("tls_insecure should allow missing CA");
    }

    #[test]
    fn unspecified_listen_rejected() {
        let text = minimal_config_text()
            .replace("listen = \"127.0.0.1:9343\"", "listen = \"0.0.0.0:9343\"");
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("unspecified listen should fail");
        assert!(err.problems().iter().any(|p| p.contains("unspecified")));
    }

    #[test]
    fn max_in_flight_out_of_range_rejected() {
        let text = minimal_config_text().replace("max_in_flight = 1", "max_in_flight = 5");
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("max_in_flight out of range should fail");
        assert!(err.problems().iter().any(|p| p.contains("max_in_flight")));
    }

    #[test]
    fn min_request_spacing_too_large_rejected() {
        let text = minimal_config_text().replace(
            "min_request_spacing = \"200ms\"",
            "min_request_spacing = \"6s\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("min_request_spacing too large should fail");
        assert!(
            err.problems()
                .iter()
                .any(|p| p.contains("min_request_spacing"))
        );
    }

    #[test]
    fn interval_too_short_rejected() {
        let mut text = minimal_config_text();
        text.push_str("\n[collectors.sensor]\ninterval = \"500ms\"\n");
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("interval too short should fail");
        assert!(err.problems().iter().any(|p| p.contains("interval")));
    }

    #[test]
    fn timeout_exceeds_interval_rejected() {
        let mut text = minimal_config_text();
        text.push_str("\n[collectors.sensor]\ninterval = \"5s\"\ntimeout = \"10s\"\n");
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("timeout exceeding interval should fail");
        assert!(err.problems().iter().any(|p| p.contains("timeout")));
    }

    #[test]
    fn suffix_rules_rejected() {
        let text = minimal_config_text()
            .replace("sealed_suffix = \".ndjson\"", "sealed_suffix = \".tmp\"");
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("identical suffixes should fail");
        assert!(err.problems().iter().any(|p| p.contains("suffix")));
    }

    #[test]
    fn emergency_max_bytes_too_small_rejected() {
        let text = minimal_config_text().replace(
            "emergency_max_bytes = 268435456",
            "emergency_max_bytes = 1024",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("emergency_max_bytes too small should fail");
        assert!(
            err.problems()
                .iter()
                .any(|p| p.contains("emergency_max_bytes"))
        );
    }

    #[test]
    fn observations_directory_required_when_enabled() {
        let text = minimal_config_text().replace(
            "directory = \"/var/lib/qss-exporter/observations\"",
            "directory = \"\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("missing observations directory should fail");
        assert!(err.problems().iter().any(|p| p.contains("directory")));
    }

    #[test]
    fn syslog_directory_required_when_enabled() {
        let text = minimal_config_text() + "\n[collectors.syslog]\nenabled = true\n";
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("missing syslog directory should fail");
        assert!(err.problems().iter().any(|p| p.contains("syslog")));
    }

    #[test]
    fn empty_username_file_rejected() {
        let text = minimal_config_text().replace(
            "username_file = \"/run/credentials/qss-exporter.service/qss-username\"",
            "username_file = \"\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("empty username_file should fail");
        assert!(err.problems().iter().any(|p| p.contains("username_file")));
    }

    #[test]
    fn empty_password_file_rejected() {
        let text = minimal_config_text().replace(
            "password_file = \"/run/credentials/qss-exporter.service/qss-password\"",
            "password_file = \"\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("empty password_file should fail");
        assert!(err.problems().iter().any(|p| p.contains("password_file")));
    }

    #[test]
    fn empty_state_directory_rejected() {
        let text = minimal_config_text().replace(
            "state_directory = \"/var/lib/qss-exporter\"",
            "state_directory = \"\"",
        );
        let (_, config) = write_config(&text);
        let err = validate_config(&config).expect_err("empty state_directory should fail");
        assert!(err.problems().iter().any(|p| p.contains("state_directory")));
    }

    #[test]
    fn max_records_per_file_out_of_range_rejected() {
        let text = minimal_config_text()
            .replace("max_records_per_file = 5000", "max_records_per_file = 0");
        let (_, config) = write_config(&text);
        let err =
            validate_config(&config).expect_err("max_records_per_file out of range should fail");
        assert!(
            err.problems()
                .iter()
                .any(|p| p.contains("max_records_per_file"))
        );
    }

    #[test]
    fn unknown_key_rejected() {
        let text = minimal_config_text().replace(
            "state_directory = \"/var/lib/qss-exporter\"",
            "state_directory = \"/var/lib/qss-exporter\"\nunknown_key = true",
        );
        let err = toml::from_str::<Config>(&text).expect_err("unknown key should fail");
        assert!(err.to_string().contains("unknown field"));
    }

    #[test]
    fn credentials_load_trims_newline() {
        let dir = TempDir::new().expect("temp dir");
        let user_path = dir.path().join("user");
        let pass_path = dir.path().join("pass");
        fs::write(&user_path, b"admin\n").expect("write user");
        fs::write(&pass_path, b"secret\r\n").expect("write pass");
        let switch = SwitchConfig {
            instance: "test".to_string(),
            url: "https://example".to_string(),
            username_file: user_path,
            password_file: pass_path,
            tls_ca_file: PathBuf::new(),
            tls_insecure: true,
            insecure_http: false,
            request_timeout: default_request_timeout(),
            max_in_flight: 1,
            min_request_spacing: default_min_request_spacing(),
            state_directory: dir.path().to_path_buf(),
        };
        let creds = Credentials::load(&switch).expect("load credentials");
        assert_eq!(creds.username, "admin");
        assert_eq!(creds.password, "secret");
    }

    #[test]
    fn credentials_load_rejects_empty() {
        let dir = TempDir::new().expect("temp dir");
        let user_path = dir.path().join("user");
        let pass_path = dir.path().join("pass");
        fs::write(&user_path, b"\n").expect("write user");
        fs::write(&pass_path, b"secret").expect("write pass");
        let switch = SwitchConfig {
            instance: "test".to_string(),
            url: "https://example".to_string(),
            username_file: user_path,
            password_file: pass_path,
            tls_ca_file: PathBuf::new(),
            tls_insecure: true,
            insecure_http: false,
            request_timeout: default_request_timeout(),
            max_in_flight: 1,
            min_request_spacing: default_min_request_spacing(),
            state_directory: dir.path().to_path_buf(),
        };
        let err = Credentials::load(&switch).expect_err("empty credential should fail");
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn is_unspecified_address() {
        assert!(is_unspecified(&IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))));
        assert!(!is_unspecified(&IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
    }
}
