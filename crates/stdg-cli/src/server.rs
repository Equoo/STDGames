//! `stdgames server`: which `STDGames` server is used, where its address
//! came from, and syncing its configs.

use clap::Subcommand;
use stdg_launcher::{
    library,
    server::{self, ConfigCache, Lang, MetadataCache, NO_SYNC_ENV, SyncError},
};

#[derive(Debug, Clone, Copy, Subcommand)]
pub(crate) enum ServerCommand {
    /// Copy the server's configs into the local cache now, and print what changed.
    Sync,
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(ping: bool, command: Option<ServerCommand>) -> anyhow::Result<()> {
    let Some(address) = server::address()? else {
        println!("server: none: local only");
        return Ok(());
    };
    if let Some(ServerCommand::Sync) = command {
        let report = server::sync_configs(&address.url)?;
        println!("configs from {}: {report}", address.url);
        return Ok(());
    }
    println!("server: {} (from {})", address.url, address.source);
    println!("metadata language: {}", Lang::current());
    if let Some(dir) = MetadataCache::default_dir() {
        println!("metadata cache: {}", dir.display());
    }
    if let Some(dir) = ConfigCache::default_dir() {
        println!("config cache: {}", dir.display());
    }
    if ping {
        server::ping(&address.url)?;
        println!("ping: ok");
    }
    Ok(())
}

/// Copies the server's configs into the cache before a command reads them.
/// A server that cannot be reached is warned about: the cached copy is used.
///
/// # Errors
///
/// When the server address is not valid (plain `http://`...).
pub(crate) fn sync_at_startup() -> anyhow::Result<()> {
    if std::env::var_os(NO_SYNC_ENV).is_some_and(|v| v == "1") {
        return Ok(());
    }
    let Some(address) = server::address()? else {
        return Ok(());
    };
    match server::sync_configs(&address.url) {
        Ok(report) if report.downloaded + report.removed > 0 => {
            tracing::info!("configs from {}: {report}", address.url);
        }
        Ok(report) => tracing::debug!("configs from {}: {report}", address.url),
        Err(error @ SyncError::NoConfigDir(_)) => tracing::warn!("{error}"),
        Err(error) => {
            let cached = library::server_config_cache().is_some_and(|d| d.is_dir());
            let fallback = if cached {
                "using the cached configs"
            } else {
                "no cached configs yet"
            };
            tracing::warn!(
                "cannot sync configs: {:#}; {fallback}",
                anyhow::Error::from(error)
            );
        }
    }
    Ok(())
}
