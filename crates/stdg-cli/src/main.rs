//! `stdgames`: debug CLI for the `STDGames` launch runtime.

mod client;
mod defaults;
mod emulator;
mod explain;
mod loading;
mod persist;
mod preset_toml;
mod registry;
mod run;
mod saves;
mod settings;
mod storage;
mod style;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::run::Program;

pub(crate) const GAME_HELP: &str =
    "Game id: looks up <id>.toml in games/, clients/, examples/games/, examples/clients/";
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
    /// Where each `[storage.NAME]` is and how much stdgames uses there.
    Storage,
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
    let result = match cli.command {
        Command::Explain {
            game,
            mode,
            profile,
            verbose,
            linear,
            full_paths,
            color,
        } => {
            let options = explain::Options {
                verbose,
                linear,
                full_paths,
                color,
            };
            explain::run(&game, &mode, profile, options).map(|()| ExitCode::SUCCESS)
        }
        Command::Run {
            game,
            mode,
            profile,
            shell,
        } => {
            let program = if shell { Program::Shell } else { Program::Game };
            run::run(&game, &mode, profile, program).map(ExitCode::from)
        }
        Command::Saves { command } => saves::run(command).map(|()| ExitCode::SUCCESS),
        Command::Settings { command } => settings::run(command).map(|()| ExitCode::SUCCESS),
        Command::Client { command } => client::run(command).map(|()| ExitCode::SUCCESS),
        Command::Storage => storage::run().map(|()| ExitCode::SUCCESS),
        Command::Session {
            command: SessionCommand::End,
        } => client::session_end().map(|()| ExitCode::SUCCESS),
    };

    result.unwrap_or_else(|e| {
        tracing::error!("{e:#}");
        ExitCode::FAILURE
    })
}
