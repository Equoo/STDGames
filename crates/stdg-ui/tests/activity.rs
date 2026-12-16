//! The toast and the game page each say what goes on once, in the right place.

#[test]
fn activity_shows_once_and_away_from_its_game_page() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let args = [
        "--download-snapshots".to_owned(),
        dir.path().display().to_string(),
    ];
    stdg_ui::run(&args)
}
