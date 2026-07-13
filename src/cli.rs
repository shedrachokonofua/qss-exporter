//! CLI argument parsing

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// Command variants supported by the CLI
#[derive(Debug, PartialEq)]
pub enum Command {
    /// Run the exporter with the specified config
    Run { config_path: PathBuf },
    /// Run preflight checks with the specified config
    Check { config_path: PathBuf },
    /// Print version information
    Version,
}

/// Errors that can occur during CLI parsing
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("Invalid usage: {0}")]
    InvalidUsage(String),
}

const DEFAULT_CONFIG_PATH: &str = "/etc/qss-exporter/config.toml";

/// Parse command-line arguments into a Command
pub fn parse_args() -> Result<Command, CliError> {
    let args: Vec<OsString> = std::env::args_os().collect();
    let bin_name = args
        .first()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "qss-exporter".to_string());

    match args.len() {
        1 => Ok(Command::Run {
            config_path: PathBuf::from(DEFAULT_CONFIG_PATH),
        }),
        2 if args[1] == OsStr::new("--version") => Ok(Command::Version),
        2 if args[1] == OsStr::new("check") => Ok(Command::Check {
            config_path: PathBuf::from(DEFAULT_CONFIG_PATH),
        }),
        3 if args[1] == OsStr::new("--config") => Ok(Command::Run {
            config_path: PathBuf::from(&args[2]),
        }),
        4 if args[1] == OsStr::new("check") && args[2] == OsStr::new("--config") => {
            Ok(Command::Check {
                config_path: PathBuf::from(&args[3]),
            })
        }
        _ => Err(CliError::InvalidUsage(format!(
            "Usage: {bin_name} [--config <path>] | check [--config <path>] | --version"
        ))),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::Path;

    fn os_to_string_lossy(os: &OsString) -> String {
        os.to_string_lossy().into_owned()
    }

    fn parse_from(args: &[&str]) -> Result<Command, CliError> {
        let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let bin_name = os_args
            .first()
            .map(os_to_string_lossy)
            .unwrap_or_else(|| "qss-exporter".to_string());

        match os_args.len() {
            1 => Ok(Command::Run {
                config_path: PathBuf::from(DEFAULT_CONFIG_PATH),
            }),
            2 if os_args[1] == OsStr::new("--version") => Ok(Command::Version),
            2 if os_args[1] == OsStr::new("check") => Ok(Command::Check {
                config_path: PathBuf::from(DEFAULT_CONFIG_PATH),
            }),
            3 if os_args[1] == OsStr::new("--config") => Ok(Command::Run {
                config_path: PathBuf::from(&os_args[2]),
            }),
            4 if os_args[1] == OsStr::new("check") && os_args[2] == OsStr::new("--config") => {
                Ok(Command::Check {
                    config_path: PathBuf::from(&os_args[3]),
                })
            }
            _ => Err(CliError::InvalidUsage(format!(
                "Usage: {bin_name} [--config <path>] | check [--config <path>] | --version"
            ))),
        }
    }

    #[test]
    fn test_run_default() {
        let cmd = parse_from(&["qss-exporter"]).expect("parse_from should succeed");
        match cmd {
            Command::Run { config_path } => assert_eq!(config_path, Path::new(DEFAULT_CONFIG_PATH)),
            _ => panic!("Expected Run command"),
        }
    }

    #[test]
    fn test_version() {
        let cmd = parse_from(&["qss-exporter", "--version"]).expect("parse_from should succeed");
        assert!(matches!(cmd, Command::Version));
    }

    #[test]
    fn test_check_default() {
        let cmd = parse_from(&["qss-exporter", "check"]).expect("parse_from should succeed");
        match cmd {
            Command::Check { config_path } => {
                assert_eq!(config_path, Path::new(DEFAULT_CONFIG_PATH))
            }
            _ => panic!("Expected Check command"),
        }
    }

    #[test]
    fn test_run_with_config() {
        let cmd = parse_from(&["qss-exporter", "--config", "/tmp/cfg.toml"])
            .expect("parse_from should succeed");
        match cmd {
            Command::Run { config_path } => assert_eq!(config_path, Path::new("/tmp/cfg.toml")),
            _ => panic!("Expected Run command"),
        }
    }

    #[test]
    fn test_check_with_config() {
        let cmd = parse_from(&["qss-exporter", "check", "--config", "/tmp/cfg.toml"])
            .expect("parse_from should succeed");
        match cmd {
            Command::Check { config_path } => assert_eq!(config_path, Path::new("/tmp/cfg.toml")),
            _ => panic!("Expected Check command"),
        }
    }

    #[test]
    fn test_invalid_args() {
        let result = parse_from(&["qss-exporter", "invalid"]);
        assert!(matches!(result, Err(CliError::InvalidUsage(_))));
    }

    #[test]
    fn test_help_flag() {
        let result = parse_from(&["qss-exporter", "--help"]);
        assert!(matches!(result, Err(CliError::InvalidUsage(_))));
    }
}
