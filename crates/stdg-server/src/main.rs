//! `stdgames-server`: publishes games as chunks and serves them to the launcher.

mod http;
mod library;
mod tokens;

use std::path::PathBuf;

use anyhow::bail;
use clap::{Parser, Subcommand};

use crate::library::Library;
use crate::tokens::Tokens;

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// The library folder.
    #[arg(long, short = 'L')]
    library: PathBuf,
    /// Log every chunk request.
    #[arg(long, short)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Publish an installed game folder as the game's latest version.
    Publish {
        /// The game's id, e.g. `repo`.
        #[arg(long)]
        game: String,
        /// A label for this version, e.g. a date or the store's build id.
        #[arg(long)]
        version: String,
        /// Threads hashing and compressing.
        #[arg(long, default_value_t = 4)]
        threads: usize,
        /// The installed game.
        dir: PathBuf,
    },
    /// List the published games and their versions.
    List,
    /// Drop old versions and delete what no kept version uses.
    Gc {
        /// Versions kept per game.
        #[arg(long, default_value_t = 2)]
        keep: usize,
    },
    /// Manage download tokens.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Serve the library over HTTP; put a TLS proxy in front for the internet.
    Serve {
        /// Address to listen on.
        #[arg(long, default_value = "0.0.0.0:8080")]
        listen: String,
        /// Threads answering requests.
        #[arg(long, default_value_t = 32)]
        threads: usize,
    },
}

#[derive(Debug, Subcommand)]
enum TokenCommand {
    /// Create a user and print its token, shown only once.
    Add {
        /// The user's name.
        #[arg(long)]
        name: String,
        /// Games it may download, comma-separated; `*` for all.
        #[arg(long, value_delimiter = ',', default_value = "*")]
        games: Vec<String>,
    },
    /// Remove a user; its token stops working within seconds.
    Remove {
        /// The user's name.
        #[arg(long)]
        name: String,
    },
    /// List users and their games.
    List,
}

fn main() {
    let cli = Cli::parse();
    let level = if cli.verbose {
        tracing::Level::DEBUG
    } else {
        tracing::Level::INFO
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(level)
        .init();
    if let Err(e) = run(cli) {
        tracing::error!("{e:#}");
        std::process::exit(1);
    }
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
fn run(cli: Cli) -> anyhow::Result<()> {
    let lib = Library::open(&cli.library)?;
    match cli.command {
        Command::Publish {
            game,
            version,
            threads,
            dir,
        } => {
            let done = lib.publish(&game, &version, &dir, threads)?;
            if done.unchanged {
                println!("{game}: unchanged, still {}", done.manifest);
            } else {
                println!(
                    "{game} {version}: {} ({}), {} new chunks ({} compressed)",
                    done.manifest,
                    size(done.size),
                    done.new_chunks,
                    size(done.new_bytes)
                );
            }
        }
        Command::List => {
            for game in lib.games()? {
                let Some(index) = lib.index(&game)? else {
                    continue;
                };
                println!("{game}");
                for v in &index.versions {
                    let mark = if v.manifest == index.latest { "*" } else { " " };
                    println!(
                        " {mark} {:<20} {:>10}  {}",
                        v.version,
                        size(v.size),
                        v.manifest
                    );
                }
            }
        }
        Command::Gc { keep } => {
            let done = lib.gc(keep)?;
            println!(
                "dropped {} versions; deleted {} manifests and {} chunks ({})",
                done.versions,
                done.manifests,
                done.chunks,
                size(done.bytes)
            );
        }
        Command::Token { command } => {
            let path = lib.tokens_path();
            let mut tokens = Tokens::load(&path)?;
            match command {
                TokenCommand::Add { name, games } => {
                    let token = tokens.add(&name, games)?;
                    tokens.save(&path)?;
                    println!("{token}");
                }
                TokenCommand::Remove { name } => {
                    if !tokens.remove(&name) {
                        bail!("no user {name:?}");
                    }
                    tokens.save(&path)?;
                }
                TokenCommand::List => {
                    for u in &tokens.users {
                        println!("{}: {}", u.name, u.games.join(", "));
                    }
                }
            }
        }
        Command::Serve { listen, threads } => {
            let server = http::Server::bind(lib, &listen)?;
            tracing::info!("serving {} on {listen}", cli.library.display());
            server.run(threads);
        }
    }
    Ok(())
}

#[expect(clippy::cast_precision_loss, reason = "for display")]
fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if value < 1024.0 {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    format!("{value:.1} TiB")
}

#[cfg(test)]
mod tests;
