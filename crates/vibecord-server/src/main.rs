use std::{error::Error, path::PathBuf, process::ExitCode};

use clap::Parser;
use tracing_subscriber::EnvFilter;

const DEFAULT_CONFIG: &str = "/etc/vibecord-server/config.toml";
const LOG_VARIABLE: &str = "VIBECORD_SERVER_LOG";

#[derive(Parser)]
#[command(
    version,
    about = "Keeps vibecord's plugin settings for the Discord accounts it allows, encrypted end to end"
)]
struct Arguments {
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

fn report(error: &dyn Error) {
    eprintln!("vibecord-server: {error}");

    let mut source = error.source();

    while let Some(cause) = source {
        eprintln!("  caused by: {cause}");
        source = cause.source();
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let arguments = Arguments::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env(LOG_VARIABLE).unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    match vibecord_server::serve(&arguments.config).await {
        Ok(()) => ExitCode::SUCCESS,

        Err(error) => {
            report(&error);
            ExitCode::FAILURE
        }
    }
}
