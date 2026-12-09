//! `stdgames steam ...`: the Steam login Steam Cloud uses, and syncs by hand.

use std::io::{BufRead as _, Write as _};
use std::sync::atomic::AtomicBool;

use clap::Subcommand;
use stdg_launcher::steam::{self, Direction, Guard, LOGIN_TIMEOUT, Logout};
use zeroize::Zeroizing;

use crate::{GAME_HELP, MODE_HELP, PROFILE_HELP};

#[derive(Debug, Subcommand)]
pub(crate) enum SteamCommand {
    /// Log in to Steam for Steam Cloud: asks the password, then Steam Guard.
    Login {
        /// The account name; asked when not given.
        #[arg(long)]
        account: Option<String>,
    },
    /// Forget the kept Steam login.
    Logout,
    /// List a game's Steam Cloud files.
    Cloud {
        /// The game's Steam app id.
        app: u32,
    },
    /// Bring a game's Steam Cloud changes into its save profile now.
    Pull {
        #[arg(long, help = GAME_HELP)]
        game: String,
        #[arg(long, help = MODE_HELP)]
        mode: String,
        #[arg(long, help = PROFILE_HELP)]
        profile: Option<String>,
    },
    /// Send a game's save profile changes to its Steam Cloud now.
    Push {
        #[arg(long, help = GAME_HELP)]
        game: String,
        #[arg(long, help = MODE_HELP)]
        mode: String,
        #[arg(long, help = PROFILE_HELP)]
        profile: Option<String>,
    },
}

#[expect(clippy::print_stdout, reason = "a prompt")]
fn ask(question: &str) -> anyhow::Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(command: SteamCommand) -> anyhow::Result<()> {
    match command {
        SteamCommand::Login { account } => {
            let account = match account {
                Some(a) => a,
                None => ask("Steam account name: ")?,
            };
            let password = Zeroizing::new(rpassword::prompt_password("Password: ")?);
            let flow = steam::begin_login(&account, &password)?;
            match flow.guard() {
                Guard::DeviceCode { or_approve } => {
                    let hint = if or_approve {
                        " (or approve on the phone, then press Enter)"
                    } else {
                        ""
                    };
                    let code = ask(&format!("Steam Guard code from the mobile app{hint}: "))?;
                    if !code.is_empty() {
                        flow.submit_code(&code)?;
                    }
                }
                Guard::EmailCode => {
                    flow.submit_code(&ask("Steam Guard code from your email: ")?)?;
                }
                Guard::Approve => println!("Approve the login on your phone or in the email."),
                Guard::None => {}
            }
            let login = flow.wait(LOGIN_TIMEOUT, &AtomicBool::new(false))?;
            println!(
                "logged in as {}; login kept in {}",
                login.account,
                login.path.display()
            );
        }
        SteamCommand::Logout => match steam::logout()? {
            Logout::Removed(path) => println!("removed {}", path.display()),
            Logout::NotLoggedIn => println!("not logged in"),
        },
        SteamCommand::Cloud { app } => {
            let listing = steam::cloud_files(app)?;
            println!("{} files, change {}", listing.files.len(), listing.change);
            for f in &listing.files {
                println!("  {:>10}  {}", f.size, f.name);
            }
        }
        SteamCommand::Pull {
            game,
            mode,
            profile,
        } => sync(&game, &mode, profile, Direction::Pull)?,
        SteamCommand::Push {
            game,
            mode,
            profile,
        } => sync(&game, &mode, profile, Direction::Push)?,
    }
    Ok(())
}

/// Syncs as a launch would, with the save dirs a launch would bind.
#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
fn sync(
    game: &str,
    mode: &str,
    profile: Option<String>,
    direction: Direction,
) -> anyhow::Result<()> {
    let synced = steam::sync(
        game,
        mode,
        profile,
        direction,
        |_| {},
        &AtomicBool::new(false),
    )?;
    let report = &synced.report;
    println!("{game} ({}): {report}", synced.profile);
    for name in &report.unmapped {
        println!("  not in a save dir of this launch: {name}");
    }
    Ok(())
}
