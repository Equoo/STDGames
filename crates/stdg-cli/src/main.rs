//! `stdgames`: debug CLI for the `STDGames` launch runtime.

mod client;
mod download;
mod explain;
mod persist;
mod preset_toml;
mod run;
mod saves;
mod server;
mod settings;
mod steam;
mod storage;
mod style;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::run::Program;

pub(crate) const GAME_HELP: &str = "Game id: looks up <id>.toml in games/, clients/, examples/games/, examples/clients/ \
     (in the working dir, the server's config cache, then $STDG_CONFIG_DIR)";
pub(crate) const MODE_HELP: &str = "Mode id: must be declared and enabled in the game's config";
pub(crate) const PROFILE_HELP: &str =
    "Save profile for this launch (default: the game's current one)";

#[derive(Debug, Parser)]
#[command(
    name = "stdgames",
    version,
    about = "STDGames launch runtime — debug CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print the resolved plan without launching anything.
    Explain {
        #[arg(long, help = GAME_HELP)]
        game: String,
        #[arg(long, help = MODE_HELP)]
        mode: String,
        #[arg(long, help = PROFILE_HELP)]
        profile: Option<String>,
        /// Also show layer params, mount details, variable values and settings writes.
        #[arg(short, long)]
        verbose: bool,
        /// Print the exact command on one line, shell-quoted, instead of the tree.
        #[arg(long)]
        linear: bool,
        /// Show paths in full instead of `~` for the home.
        #[arg(long)]
        full_paths: bool,
        /// Colored output.
        #[arg(long, value_enum, default_value_t)]
        color: style::ColorChoice,
        /// Play from the remote storage (`[download] remote`) instead of the install.
        #[arg(long)]
        remote: bool,
    },
    /// Resolve the plan and launch it.
    Run {
        #[arg(long, help = GAME_HELP)]
        game: String,
        #[arg(long, help = MODE_HELP)]
        mode: String,
        #[arg(long, help = PROFILE_HELP)]
        profile: Option<String>,
        /// Open a shell in the wrapped environment instead of the game.
        #[arg(long)]
        shell: bool,
        /// Play from the remote storage (`[download] remote`) instead of the install.
        #[arg(long)]
        remote: bool,
    },
    /// Manage save profiles.
    Saves {
        #[command(subcommand)]
        command: saves::SavesCommand,
    },
    /// Per-machine game settings presets.
    Settings {
        #[command(subcommand)]
        command: settings::SettingsCommand,
    },
    /// Stores and tools games depend on (Steam, emulators...).
    Client {
        #[command(subcommand)]
        command: client::ClientCommand,
    },
    /// Steam login for Steam Cloud, and syncing a game's saves by hand.
    Steam {
        #[command(subcommand)]
        command: steam::SteamCommand,
    },
    /// Install a game with `install` from the game server, or resume its download.
    Install {
        #[arg(long, help = GAME_HELP)]
        game: String,
    },
    /// Update a game, or every installed game, to the server's latest version.
    Update {
        #[arg(long, help = GAME_HELP)]
        game: Option<String>,
    },
    /// Remove an installed game.
    Uninstall {
        #[arg(long, help = GAME_HELP)]
        game: String,
    },
    /// The game server: token, available games, installed games.
    Download {
        #[command(subcommand)]
        command: download::DownloadCommand,
    },
    /// Where each `[storage.NAME]` is and how much stdgames uses there.
    Storage,
    /// The `STDGames` server in use (`$STDG_SERVER`, else the build default), or none.
    Server {
        /// Also check that it answers (`/healthz`).
        #[arg(long)]
        ping: bool,
        #[command(subcommand)]
        command: Option<server::ServerCommand>,
    },
    /// A player's session (café kiosk, logout hook).
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// Stop the clients with `stop_after = "session"`, saving their `persist` files.
    End,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .without_time()
        .init();

    let cli = Cli::parse();
    // Every other command reads configs: get the server's first.
    if !matches!(cli.command, Command::Server { .. })
        && let Err(e) = server::sync_at_startup()
    {
        tracing::error!("{e:#}");
        return ExitCode::FAILURE;
    }
    let result = match cli.command {
        Command::Explain {
            game,
            mode,
            profile,
            verbose,
            linear,
            full_paths,
            color,
            remote,
        } => {
            let options = explain::Options {
                verbose,
                linear,
                full_paths,
                color,
            };
            explain::run(&game, &mode, profile, source(remote), options).map(|()| ExitCode::SUCCESS)
        }
        Command::Run {
            game,
            mode,
            profile,
            shell,
            remote,
        } => {
            let program = if shell { Program::Shell } else { Program::Game };
            run::run(&game, &mode, profile, source(remote), program).map(ExitCode::from)
        }
        Command::Saves { command } => saves::run(command).map(|()| ExitCode::SUCCESS),
        Command::Settings { command } => settings::run(command).map(|()| ExitCode::SUCCESS),
        Command::Client { command } => client::run(command).map(|()| ExitCode::SUCCESS),
        Command::Steam { command } => steam::run(command).map(|()| ExitCode::SUCCESS),
        Command::Install { game } => download::install_command(&game).map(|()| ExitCode::SUCCESS),
        Command::Update { game } => {
            download::update_command(game.as_deref()).map(|()| ExitCode::SUCCESS)
        }
        Command::Uninstall { game } => {
            download::uninstall_command(&game).map(|()| ExitCode::SUCCESS)
        }
        Command::Download { command } => download::run(command).map(|()| ExitCode::SUCCESS),
        Command::Storage => storage::run().map(|()| ExitCode::SUCCESS),
        Command::Server { ping, command } => server::run(ping, command).map(|()| ExitCode::SUCCESS),
        Command::Session {
            command: SessionCommand::End,
        } => client::session_end().map(|()| ExitCode::SUCCESS),
    };

    result.unwrap_or_else(|e| {
        tracing::error!("{e:#}");
        ExitCode::FAILURE
    })
}

/// `--remote`: the game's files from the remote storage, else its install.
fn source(remote: bool) -> stdg_launcher::plan::Source {
    if remote {
        stdg_launcher::plan::Source::Remote
    } else {
        stdg_launcher::plan::Source::Local
    }
}
