//! qss-exporter main binary

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && args[1] == "--version" {
        println!(
            "qss-exporter {} ({})",
            env!("QSS_EXPORTER_BUILD_VERSION"),
            env!("QSS_EXPORTER_GIT_REV")
        );
        println!("observation schema 1");
        return ExitCode::SUCCESS;
    }
    eprintln!("Usage: qss-exporter [run|check|--version]");
    ExitCode::from(2)
}
