//! qss-exporter main binary

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use qss_exporter::api::ApiClient;
use qss_exporter::api::client::{ProductionClient, RequestMetrics};
#[cfg(feature = "fixtures")]
use qss_exporter::api::fixtures::FixtureClient;
use qss_exporter::cli::{Command, parse_args};
use qss_exporter::clock::{Clock, SystemClock};
use qss_exporter::collectors::build_collectors;
use qss_exporter::config::{Config, Credentials, load_config, validate_config};
use qss_exporter::outputs::prometheus::{DataAgeRender, SelfMetrics};
use qss_exporter::outputs::state_store::StateStore;
use qss_exporter::runtime::Runtime;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    match parse_args() {
        Ok(Command::Version) => {
            println!(
                "qss-exporter {} ({})",
                env!("QSS_EXPORTER_BUILD_VERSION"),
                env!("QSS_EXPORTER_GIT_REV")
            );
            println!("observation schema 1");
            ExitCode::SUCCESS
        }
        Ok(Command::Run { config_path }) => run(config_path),
        Ok(Command::Check { config_path }) => check(config_path),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}

fn build_runtime() -> Result<tokio::runtime::Runtime, std::io::Error> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .thread_name("qss-exporter")
        .enable_all()
        .build()
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    if std::io::stdout().is_terminal() {
        tracing_subscriber::fmt()
            .pretty()
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init();
    }
}

fn run(config_path: PathBuf) -> ExitCode {
    let config = match load_config(&config_path) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("config error: {error}");
            return ExitCode::from(2);
        }
    };
    if let Err(error) = validate_config(&config) {
        eprintln!("config validation error: {error}");
        return ExitCode::from(2);
    }

    init_tracing();

    let runtime = match build_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("failed to start runtime: {error}");
            return ExitCode::from(1);
        }
    };
    runtime.block_on(run_exporter(config))
}

fn check(config_path: PathBuf) -> ExitCode {
    let runtime = match build_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("failed to start runtime: {error}");
            return ExitCode::from(1);
        }
    };
    let path = config_path.to_string_lossy().into_owned();
    let results = runtime.block_on(qss_exporter::check::check(&path));
    for result in &results {
        println!("{result}");
    }
    if qss_exporter::check::all_ok(&results) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

async fn run_exporter(config: Config) -> ExitCode {
    let mut registry = prometheus_client::registry::Registry::default();
    let self_metrics = SelfMetrics::new(&mut registry);
    let metrics = Arc::new(self_metrics.clone());

    let client: Arc<dyn ApiClient> = {
        #[cfg(feature = "fixtures")]
        {
            if let Ok(directory) = std::env::var("QSS_EXPORTER_FIXTURES_DIR") {
                tracing::warn!(
                    directory = %directory,
                    "using FixtureClient rooted at configured directory (fixtures feature)"
                );
                Arc::new(FixtureClient::new(PathBuf::from(directory)))
            } else {
                match production_client(&config, Arc::clone(&metrics)) {
                    Ok(client) => Arc::new(client),
                    Err(error) => {
                        eprintln!("client startup failed: {error}");
                        return ExitCode::from(1);
                    }
                }
            }
        }
        #[cfg(not(feature = "fixtures"))]
        {
            match production_client(&config, Arc::clone(&metrics)) {
                Ok(client) => Arc::new(client),
                Err(error) => {
                    eprintln!("client startup failed: {error}");
                    return ExitCode::from(1);
                }
            }
        }
    };

    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut data_age = DataAgeRender::new(Vec::new());
    let state = Arc::new(StateStore::new(config.switch.state_directory.join("state")));
    let collectors = build_collectors(
        &config,
        Arc::clone(&client),
        Arc::clone(&clock),
        None,
        state,
        self_metrics.clone(),
        &mut registry,
        &mut data_age,
    );
    registry.register_collector(Box::new(data_age));

    match Runtime::start(config, client, clock, collectors, registry, self_metrics).await {
        Ok(handle) => {
            handle.wait().await;
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("runtime startup failed: {error}");
            ExitCode::from(1)
        }
    }
}

fn production_client(
    config: &Config,
    metrics: Arc<SelfMetrics>,
) -> Result<ProductionClient, String> {
    let credentials =
        Credentials::load(&config.switch).map_err(|error| format!("credential error: {error}"))?;
    let request_metrics: Arc<dyn RequestMetrics> = metrics.clone();
    let session_metrics: Arc<dyn qss_exporter::api::session::SessionMetrics> = metrics;
    ProductionClient::new(
        &config.switch,
        &credentials,
        request_metrics,
        session_metrics,
    )
    .map_err(|error| error.to_string())
}
