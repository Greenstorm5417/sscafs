#![allow(clippy::too_many_arguments)]

mod chat;
mod config;
mod db;
mod rate_limit;
mod sftp;
mod ssh;
mod state;
mod util;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::Configuration;
use crate::db::Database;
use crate::sftp::cleanup_temp_dir;
use crate::state::AppState;

#[derive(Debug, Parser)]
#[command(
    name = "ssh-chat-server",
    about = "sscafs — simple SSH chat and file server"
)]
struct Args {
    /// Path to the TOML configuration file
    #[arg(long, short = 'c')]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let args = Args::parse();
    let configuration = Arc::new(Configuration::load(&args.config)?);
    let allowlist = configuration.allowlist()?;

    tokio::fs::create_dir_all(&configuration.files.directory)
        .await
        .with_context(|| {
            format!(
                "create files directory {}",
                configuration.files.directory.display()
            )
        })?;
    tokio::fs::create_dir_all(&configuration.files.temporary_directory)
        .await
        .with_context(|| {
            format!(
                "create temp directory {}",
                configuration.files.temporary_directory.display()
            )
        })?;

    cleanup_temp_dir(&configuration.files.temporary_directory)
        .await
        .context("cleanup temporary uploads")?;

    let database = Database::connect(&configuration.server.database).await?;
    match database.mark_missing_files(&configuration).await {
        Ok(n) if n > 0 => warn!(count = n, "marked missing files as unavailable"),
        Ok(_) => {}
        Err(e) => warn!(error = %e, "failed scanning for missing files"),
    }

    let state = AppState::new(database, configuration.clone(), allowlist);
    info!(
        users = state.allowlist.len(),
        listen = %configuration.server.listen,
        "sscafs starting"
    );

    ssh::run(state).await
}
