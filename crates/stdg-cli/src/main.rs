//! `stdgames`: the `STDGames` launcher. With no command it opens the UI
//! (`stdg-ui`, feature `ui`); commands are the CLI to the launch runtime.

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

pub(crate) const GAME_HELP: &str = "Game id: looks up <id>.toml in games/, clients/ \
     (in the working dir, the server's config cache, then $STDG_CONFIG_DIR), \
     falling back to examples/ only while those hold no config";
pub(crate) const MODE_HELP: &str = "Mode id: must be declared and enabled in the game's config";
pub(crate) const PROFILE_HELP: &str =
    "Save profile for this launch (default: the game's current one)";

#[derive(Debug, Parser)]
#[command(
    name = "stdgames",
    version,
    about = "STDGames launcher: opens the UI with no command, else runs the command"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the launcher window (the default with no command).
    #[cfg(feature = "ui")]
    Ui {
        /// Development options, e.g. `--snapshots DIR` (headless PNG frames).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        args: Vec<String>,
    },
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

impl Command {
    /// Whether to sync the server's configs before running: not for `server`
    /// (it reports on the server itself), nor `ui` (it syncs in the background).
    fn syncs_configs(&self) -> bool {
        match self {
            Self::Server { .. } => false,
            #[cfg(feature = "ui")]
            Self::Ui { .. } => false,
            _ => true,
        }
    }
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

    let Some(command) = Cli::parse().command else {
        return open_ui(&[]);
    };
    // Commands read configs: get the server's first.
    if command.syncs_configs()
        && let Err(e) = server::sync_at_startup()
    {
        tracing::error!("{e:#}");
        return ExitCode::FAILURE;
    }
    let result = match command {
        #[cfg(feature = "ui")]
        Command::Ui { args } => return open_ui(&args),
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

/// Runs the launcher window until it closes.
#[cfg(feature = "ui")]
fn open_ui(args: &[String]) -> ExitCode {
    stdg_ui::run(args).map_or_else(
        |e| {
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}

/// Built without the `ui` feature: there is no window, show the commands.
#[cfg(not(feature = "ui"))]
fn open_ui(_args: &[String]) -> ExitCode {
    use clap::CommandFactory as _;
    // Help goes to stdout; nothing to do if that fails.
    let _ = Cli::command().print_help();
    ExitCode::from(2)
}

/// `--remote`: the game's files from the remote storage, else its install.
fn source(remote: bool) -> stdg_launcher::plan::Source {
    if remote {
        stdg_launcher::plan::Source::Remote
    } else {
        stdg_launcher::plan::Source::Local
    }
}
