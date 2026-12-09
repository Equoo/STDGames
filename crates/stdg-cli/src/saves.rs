//! `stdgames saves ...`: manage save profiles and the Ludusavi manifest.

use std::path::PathBuf;

use clap::Subcommand;
use stdg_launcher::saves;
use stdg_launcher::storage::human;

#[derive(Debug, Subcommand)]
pub(crate) enum SavesCommand {
    /// Download the Ludusavi manifest and rebuild the save-location index.
    UpdateManifest {
        /// Use this manifest.yaml instead of downloading it.
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// List a game's profiles; `*` marks the current one.
    List {
        #[arg(long)]
        game: String,
    },
    /// Create a profile, empty or as a copy of another.
    New {
        #[arg(long)]
        game: String,
        #[arg(long)]
        name: String,
        /// Profile to copy.
        #[arg(long)]
        from: Option<String>,
    },
    /// Use this profile for the next launches.
    Use {
        #[arg(long)]
        game: String,
        #[arg(long)]
        name: String,
    },
    /// Write a profile to a .tar.gz archive.
    Export {
        #[arg(long)]
        game: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Create a profile from an archive made by `export`.
    Import {
        #[arg(long)]
        game: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        file: PathBuf,
    },
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(command: SavesCommand) -> anyhow::Result<()> {
    match command {
        SavesCommand::UpdateManifest { from } => {
            let count = saves::update_manifest(from.as_deref())?;
            println!("indexed {count} games");
        }
        SavesCommand::List { game } => {
            for profile in saves::list(&game)? {
                let mark = if profile.current { "*" } else { " " };
                println!("{mark} {}  {}", profile.name, human(profile.size));
            }
        }
        SavesCommand::New { game, name, from } => saves::create(&game, &name, from.as_deref())?,
        SavesCommand::Use { game, name } => saves::set_current(&game, &name)?,
        SavesCommand::Export { game, name, out } => saves::export(&game, &name, &out)?,
        SavesCommand::Import { game, name, file } => saves::import(&game, &name, &file)?,
    }
    Ok(())
}
