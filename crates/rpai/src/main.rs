//! `rpai`: the single entry point (`serve`, `tui`, `doctor`, `init`).

mod init;

use std::{error::Error, path::PathBuf};

use clap::{Parser, Subcommand};
use rpai_core::{
    config::{self, Config},
    db::{self, Db},
    doctor::{self, Level},
    state::AppState,
};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "rpai", version, about = "Local personal AI assistant")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server (API, WebSocket events and web client).
    Serve,
    /// Open the terminal client.
    Tui,
    /// Check Ollama, models, Docker, ports and configuration.
    Doctor {
        /// Also measure model speed (slow on CPU-only machines).
        #[arg(long)]
        bench: bool,
    },
    /// First-run wizard that writes the config file.
    Init,
    /// Import a pre-v2 database (default `./rpai.db`) into the data directory.
    Import { path: Option<PathBuf> },
}

fn init_logging() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,rpai=info")),
        )
        .with_target(false)
        .init();
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Tui) {
        Command::Serve => serve().await,
        Command::Tui => tui(),
        Command::Doctor { bench } => doctor_command(bench).await,
        Command::Init => init::run().await,
        Command::Import { path } => init::import(path),
    }
}

fn tui() -> Result<(), Box<dyn Error>> {
    Err("the terminal client is not built into this binary yet".into())
}

async fn doctor_command(bench: bool) -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    let checks = doctor::run(&config, bench).await;
    let mut failed = false;
    for check in &checks {
        let mark = match check.level {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => {
                failed = true;
                "FAIL"
            }
        };
        println!("[{mark}] {:<16} {}", check.name, check.detail);
        if let Some(hint) = &check.hint {
            println!("       -> {hint}");
        }
    }
    if failed {
        Err("some checks failed".into())
    } else {
        Ok(())
    }
}

async fn serve() -> Result<(), Box<dyn Error>> {
    init_logging();
    let config = Config::load()?;
    let address = config.address;

    // First run on v2: copy a pre-v2 database from the working directory. The
    // original stays where it is.
    let database = PathBuf::from(&config.database_path);
    if db::import_legacy(&PathBuf::from("rpai.db"), &database)? {
        tracing::info!(target = %database.display(), "imported ./rpai.db");
    }
    if let Some(parent) = database.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = Db::open(&config.database_path)?;
    tracing::info!(
        config = %config::config_file_path().display(),
        model = %config.ollama.chat_model,
        ollama = %config.ollama.base_url,
        "configuration loaded"
    );
    if config.api_token.is_none() && !address.ip().is_loopback() {
        tracing::warn!(%address, "listening on a non-loopback address without server.token");
    }

    let bot_name = config.bot_name.clone();
    let state = AppState::new(config, db).await?;
    match state.llm.version().await {
        Ok(version) => tracing::info!(%version, "Ollama reachable"),
        Err(error) => tracing::warn!(%error, "Ollama is not reachable yet"),
    }
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!("{bot_name} online at http://{address}");
    rpai_server::serve(listener, state).await?;
    Ok(())
}
