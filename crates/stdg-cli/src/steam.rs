//! `stdgames steam ...`: the Steam login Steam Cloud uses, and syncs by hand.

use std::io::{BufRead as _, Write as _};
use std::time::Duration;

use anyhow::Context as _;
use clap::Subcommand;
use stdg_core::{LaunchCtx, RunKind};
use stdg_saves::{CloudFiles, GameSaves, Os, PathContext, save_dirs};
use stdg_steamcloud::{Direction, Guard, Login, Session, SteamCloud, begin_login};

use crate::loading::load_plan;
use crate::registry::saves_store;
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

fn login_path() -> anyhow::Result<std::path::PathBuf> {
    Login::default_path().context("neither XDG_DATA_HOME nor HOME is set")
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
            let password = rpassword::prompt_password("Password: ")?;
            let pending = begin_login(&account, &password)?;
            match pending.guard {
                Guard::DeviceCode { or_approve } => {
                    let hint = if or_approve {
                        " (or approve on the phone, then press Enter)"
                    } else {
                        ""
                    };
                    let code = ask(&format!("Steam Guard code from the mobile app{hint}: "))?;
                    if !code.is_empty() {
                        pending.submit_code(&code)?;
                    }
                }
                Guard::EmailCode => {
                    pending.submit_code(&ask("Steam Guard code from your email: ")?)?;
                }
                Guard::Approve => println!("Approve the login on your phone or in the email."),
                Guard::None => {}
            }
            let login = pending.wait(Duration::from_secs(180))?;
            let path = login_path()?;
            login.save(&path)?;
            println!(
                "logged in as {}; login kept in {}",
                login.account,
                path.display()
            );
        }
        SteamCommand::Logout => {
            let path = login_path()?;
            match std::fs::remove_file(&path) {
                Ok(()) => println!("removed {}", path.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("not logged in"),
                Err(e) => return Err(e).context(format!("removing {}", path.display())),
            }
        }
        SteamCommand::Cloud { app } => {
            let login = Login::load(&login_path()?)?.ok_or(stdg_steamcloud::Error::NotLoggedIn)?;
            let listing = Session::open(&login)?.list(app)?;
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
    let (registry, plan) = load_plan(game, mode, profile)?;
    let app = plan
        .config
        .app_id
        .as_deref()
        .and_then(|id| id.parse().ok())
        .context("the game has no numeric `app_id`")?;
    let ctx = LaunchCtx {
        plan: plan.clone(),
        session: stdg_exec::new_session_info(&std::env::temp_dir()),
        bindings: Vec::new(),
        run_kind: RunKind::DryRun,
        wine_prefix: None,
    };
    let output = stdg_exec::run_pipeline(&registry, ctx)?;
    let saves = GameSaves::new(&saves_store()?, &plan.game_id.0)?;
    let profile = match &plan.config.saves.profile {
        Some(name) => name.parse()?,
        None => saves.current()?,
    };
    let _lock = saves.lock(&profile)?;
    let files = CloudFiles {
        profile_dir: saves.profile_dir(&profile),
        cx: PathContext::from_env(Os::of(&plan.target), output.wine_prefix),
        dirs: save_dirs(&output.bindings),
    };
    let cloud = SteamCloud {
        app,
        login: login_path()?,
    };
    let report = cloud.sync(&files, direction)?;
    println!("{game} ({profile}): {report}");
    for name in &report.unmapped {
        println!("  not in a save dir of this launch: {name}");
    }
    Ok(())
}
