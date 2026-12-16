//! Tests for the save manager.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use stdg_core::{
    BindMode, GameId, LaunchCtx, Layer, ModeId, Plan, ResolvedConfig, RunKind, RunnerId, SessionId,
    SessionInfo, TargetKind, WinePrefix,
};

use crate::{
    GameSaves, Location, ManifestIndex, Os, PathContext, ProfileName, SavesError, SavesLayer,
    resolve,
};

const MANIFEST: &str = r#"
Studio Game:
  files:
    "<winAppData>/Studio/Game":
      tags: [save]
      when:
        - os: windows
    "<xdgData>/studio-game":
      when:
        - os: linux
    "<winDocuments>/Studio/*.cfg":
      when:
        - os: windows
          store: gog
    "<base>/cfg": {}
  steam:
    id: 100
  id:
    steamExtra: [101]
Studio Game Remastered:
  alias: Studio Game
  steam:
    id: 200
No Files:
  steam:
    id: 300
"#;

fn index() -> ManifestIndex {
    ManifestIndex::from_manifest_yaml(MANIFEST).expect("valid manifest")
}

fn rule_paths(index: &ManifestIndex, name: Option<&str>, id: Option<u32>) -> Option<Vec<String>> {
    index
        .rules_for(name, id)
        .map(|(_, rules)| rules.iter().map(|r| r.path.clone()).collect())
}

#[test]
fn index_finds_games_by_name_steam_id_extra_id_and_alias() {
    let index = index();
    assert_eq!(index.len(), 1, "games without files are dropped");
    let by_name = rule_paths(&index, Some("Studio Game"), None);
    assert!(by_name.is_some());
    assert_eq!(rule_paths(&index, None, Some(100)), by_name);
    assert_eq!(rule_paths(&index, None, Some(101)), by_name);
    assert_eq!(rule_paths(&index, None, Some(200)), by_name);
    assert_eq!(
        rule_paths(&index, Some("Studio Game Remastered"), None),
        by_name
    );
    assert_eq!(rule_paths(&index, None, Some(300)), None);
    assert_eq!(rule_paths(&index, None, None), None);
}

#[test]
fn rules_apply_by_os_and_steam_store() {
    let index = index();
    let (_, rules) = index.rules_for(Some("Studio Game"), None).expect("found");
    let applying = |os| -> Vec<&str> {
        rules
            .iter()
            .filter(|r| r.applies_to(os))
            .map(|r| r.path.as_str())
            .collect()
    };
    assert_eq!(
        applying(Os::Windows),
        ["<base>/cfg", "<winAppData>/Studio/Game"]
    );
    assert_eq!(applying(Os::Linux), ["<base>/cfg", "<xdgData>/studio-game"]);
}

#[test]
fn index_round_trips_and_ignores_missing_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("sub/index.json");
    assert!(
        ManifestIndex::load(&path)
            .expect("missing is fine")
            .is_none()
    );
    index().save(&path).expect("save");
    let loaded = ManifestIndex::load(&path).expect("load").expect("present");
    assert_eq!(
        rule_paths(&loaded, None, Some(100)),
        rule_paths(&index(), None, Some(100))
    );
}

#[test]
fn a_broken_manifest_is_an_error() {
    assert!(matches!(
        ManifestIndex::from_manifest_yaml("game: [unclosed"),
        Err(SavesError::Manifest(_))
    ));
}

fn wine() -> WinePrefix {
    WinePrefix {
        drive_c: PathBuf::from("/pfx/drive_c"),
        user: "steamuser".to_string(),
    }
}

fn windows_cx() -> PathContext {
    PathContext {
        os: Os::Windows,
        home: Some(PathBuf::from("/home/u")),
        xdg_data: Some(PathBuf::from("/home/u/.local/share")),
        xdg_config: Some(PathBuf::from("/home/u/.config")),
        wine: Some(wine()),
    }
}

fn linux_cx() -> PathContext {
    PathContext {
        os: Os::Linux,
        wine: None,
        ..windows_cx()
    }
}

fn bind(guest: &str, store_rel: &str) -> Location {
    Location::Bind {
        guest: PathBuf::from(guest),
        store_rel: PathBuf::from(store_rel),
    }
}

#[test]
fn windows_placeholders_land_in_the_wine_prefix() {
    let cx = windows_cx();
    assert_eq!(
        resolve("<winAppData>/Studio/Game", &cx),
        bind(
            "/pfx/drive_c/users/steamuser/AppData/Roaming/Studio/Game",
            "winAppData/Studio/Game"
        )
    );
    assert_eq!(
        resolve("<home>/AppData/LocalLow/semiwork/Repo/saves", &cx),
        bind(
            "/pfx/drive_c/users/steamuser/AppData/LocalLow/semiwork/Repo/saves",
            "home/AppData/LocalLow/semiwork/Repo/saves"
        )
    );
    assert_eq!(
        resolve("<winDocuments>/My Games/<osUserName>/x", &cx),
        bind(
            "/pfx/drive_c/users/steamuser/Documents/My Games/steamuser/x",
            "winDocuments/My Games/steamuser/x"
        )
    );
    assert!(matches!(
        resolve("<xdgData>/game", &cx),
        Location::Skipped(_)
    ));
}

#[test]
fn linux_placeholders_use_the_host_home() {
    let cx = linux_cx();
    assert_eq!(
        resolve("<xdgConfig>/game/settings.ini", &cx),
        bind(
            "/home/u/.config/game/settings.ini",
            "xdgConfig/game/settings.ini"
        )
    );
    assert_eq!(
        resolve("<home>/.game", &cx),
        bind("/home/u/.game", "home/.game")
    );
    assert!(matches!(
        resolve("<winAppData>/Studio", &cx),
        Location::Skipped(_)
    ));
}

#[test]
fn globs_cut_the_path_and_too_broad_paths_are_skipped() {
    let cx = windows_cx();
    assert_eq!(
        resolve("<winAppData>/Studio/*.sav", &cx),
        bind(
            "/pfx/drive_c/users/steamuser/AppData/Roaming/Studio",
            "winAppData/Studio"
        )
    );
    assert!(matches!(
        resolve("<winDocuments>/*.sav", &cx),
        Location::Skipped(_)
    ));
    assert!(matches!(resolve("<home>", &cx), Location::Skipped(_)));
}

#[test]
fn game_dir_cloud_and_unsafe_paths_are_not_bound() {
    let cx = windows_cx();
    assert_eq!(
        resolve("<base>/Saves/<osUserName>/*.sav", &cx),
        Location::GameDir(vec!["Saves".to_string(), "steamuser".to_string()])
    );
    assert_eq!(resolve("<base>/*.sav", &cx), Location::GameDir(vec![]));
    assert_eq!(
        resolve("<root>/userdata/<storeUserId>/220/remote", &cx),
        Location::SteamCloud
    );
    assert!(matches!(
        resolve("<winAppData>/../x", &cx),
        Location::Skipped(_)
    ));
    assert!(matches!(resolve("/abs/path", &cx), Location::Skipped(_)));
    assert!(matches!(
        resolve("<storeUserId>/x", &cx),
        Location::Skipped(_)
    ));
}

#[test]
fn profile_names_must_be_plain_file_names() {
    assert!("speedrun-2".parse::<ProfileName>().is_ok());
    for bad in ["", ".hidden", "a/b", "..", "with space"] {
        assert!(bad.parse::<ProfileName>().is_err(), "{bad:?}");
    }
    assert!(GameSaves::new(Path::new("/s"), "../escape").is_err());
}

fn name(s: &str) -> ProfileName {
    s.parse().expect("valid name")
}

#[test]
fn profiles_are_created_copied_listed_and_picked() {
    let store = tempfile::tempdir().expect("tempdir");
    let saves = GameSaves::new(store.path(), "game").expect("valid game");
    assert_eq!(saves.list().expect("list"), Vec::<ProfileName>::new());
    assert_eq!(
        saves.current().expect("current"),
        ProfileName::default_profile()
    );

    saves.create(&name("main"), None).expect("create");
    std::fs::write(saves.profile_dir(&name("main")).join("slot.sav"), "1").expect("write");
    saves
        .create(&name("copy"), Some(&name("main")))
        .expect("copy");
    assert_eq!(
        std::fs::read_to_string(saves.profile_dir(&name("copy")).join("slot.sav")).expect("read"),
        "1"
    );
    assert!(matches!(
        saves.create(&name("main"), None),
        Err(SavesError::ProfileExists(_))
    ));
    assert!(matches!(
        saves.create(&name("x"), Some(&name("missing"))),
        Err(SavesError::NoSuchProfile(_))
    ));

    saves.set_current(&name("copy")).expect("use");
    assert_eq!(saves.current().expect("current"), name("copy"));
    assert!(saves.set_current(&name("missing")).is_err());
    assert_eq!(
        saves.list().expect("list"),
        vec![name("copy"), name("main")]
    );
}

#[test]
fn export_then_import_restores_a_profile() {
    let store = tempfile::tempdir().expect("tempdir");
    let saves = GameSaves::new(store.path(), "game").expect("valid game");
    saves.create(&name("main"), None).expect("create");
    let nested = saves
        .profile_dir(&name("main"))
        .join("paths/winAppData/Studio");
    std::fs::create_dir_all(&nested).expect("mkdir");
    std::fs::write(nested.join("slot.sav"), "42").expect("write");

    let archive = store.path().join("main.tar.gz");
    saves.export(&name("main"), &archive).expect("export");
    saves.import(&name("restored"), &archive).expect("import");
    let restored = saves
        .profile_dir(&name("restored"))
        .join("paths/winAppData/Studio/slot.sav");
    assert_eq!(std::fs::read_to_string(restored).expect("read"), "42");
    assert!(matches!(
        saves.import(&name("restored"), &archive),
        Err(SavesError::ProfileExists(_))
    ));
}

fn ctx(root: &Path, run_kind: RunKind) -> LaunchCtx {
    let config = ResolvedConfig {
        app_id: None,
        game_id: GameId("game".to_string()),
        target: TargetKind::Windows,
        root: root.to_path_buf(),
        executable: PathBuf::from("game.exe"),
        args: vec![],
        command_prefix: vec![],
        env: BTreeMap::new(),
        saves: stdg_core::SavesConfig::default(),
        settings: Vec::new(),
        needs: Vec::new(),
        client: None,
        persist: None,
        program: None,
    };
    LaunchCtx {
        plan: Plan {
            packages: std::collections::BTreeSet::new(),
            game_id: config.game_id.clone(),
            mode_id: ModeId("m".to_string()),
            target: config.target.clone(),
            runner: RunnerId("windows".to_string()),
            slots: BTreeMap::new(),
            config,
        },
        session: SessionInfo {
            id: SessionId("s".to_string()),
            tmp_dir: PathBuf::from("/nonexistent"),
        },
        bindings: Vec::new(),
        run_kind,
        wine_prefix: None,
    }
}

fn layer(store: &Path, profile: &str, rules: &[&str]) -> SavesLayer {
    SavesLayer {
        game_root: PathBuf::from("/games/game"),
        game_dir: stdg_core::GameDir::Overlay,
        os: Os::Windows,
        saves: GameSaves::new(store, "game").expect("valid game"),
        root_store: None,
        overlays: Vec::new(),
        profile: name(profile),
        rules: rules.iter().map(|r| (*r).to_string()).collect(),
        notice: None,
        cloud: None,
    }
}

#[test]
fn game_dir_is_overlaid_and_nested_save_dirs_bound_once() {
    let store = tempfile::tempdir().expect("tempdir");
    let mut cx = ctx(Path::new("/games/game"), RunKind::DryRun);
    cx.wine_prefix = Some(wine());
    let l = layer(
        store.path(),
        "main",
        &[
            "<winAppData>/Studio/Game/saves",
            "<winAppData>/Studio/Game/*.cfg",
            "<base>/cfg",
        ],
    );
    let needs = l.container_needs(&cx);
    assert_eq!(needs.len(), 2);
    assert_eq!(needs[0].source.effective(), Path::new("/games/game"));
    assert_eq!(
        needs[0].mode,
        BindMode::Overlay {
            upper: store.path().join("game/main/root"),
            work: store.path().join("game/.work/main"),
        }
    );
    assert_eq!(
        needs[1].source.effective(),
        Path::new("/pfx/drive_c/users/steamuser/AppData/Roaming/Studio/Game")
    );
    assert_eq!(
        needs[1].source.host(),
        store.path().join("game/main/paths/winAppData/Studio/Game")
    );
    assert_eq!(needs[1].mode, BindMode::ReadWrite);
}

fn prefix_with_old_save(dir: &Path) -> WinePrefix {
    let prefix = WinePrefix {
        drive_c: dir.join("drive_c"),
        user: "steamuser".to_string(),
    };
    let save_dir = prefix.user_dir().join("AppData/Roaming/Studio");
    std::fs::create_dir_all(&save_dir).expect("mkdir");
    std::fs::write(save_dir.join("old.sav"), "old").expect("write");
    prefix
}

#[test]
fn live_prepare_adopts_existing_saves_into_the_default_profile_only() {
    let store = tempfile::tempdir().expect("tempdir");
    let host = tempfile::tempdir().expect("tempdir");
    let prefix = prefix_with_old_save(host.path());

    for (profile, adopted) in [("default", true), ("fresh", false)] {
        let mut cx = ctx(Path::new("/games/game"), RunKind::Live);
        cx.wine_prefix = Some(prefix.clone());
        layer(store.path(), profile, &["<winAppData>/Studio"])
            .prepare(&mut cx)
            .expect("prepare");
        let stored = store
            .path()
            .join(format!("game/{profile}/paths/winAppData/Studio"));
        assert!(stored.is_dir(), "{profile}: save dir created");
        assert_eq!(stored.join("old.sav").is_file(), adopted, "{profile}");
        assert!(store.path().join(format!("game/{profile}/root")).is_dir());
        assert!(store.path().join(format!("game/.work/{profile}")).is_dir());
    }
}

#[test]
fn dry_run_prepare_touches_nothing() {
    let store = tempfile::tempdir().expect("tempdir");
    let mut cx = ctx(Path::new("/games/game"), RunKind::DryRun);
    cx.wine_prefix = Some(wine());
    layer(store.path(), "default", &["<winAppData>/Studio"])
        .prepare(&mut cx)
        .expect("prepare");
    assert!(!store.path().join("game").exists());
}

#[test]
fn a_profile_is_used_by_one_launch_at_a_time() {
    let store = tempfile::tempdir().expect("tempdir");
    let saves = GameSaves::new(store.path(), "game").expect("valid game");
    saves.create(&name("main"), None).expect("create");

    let lock = saves.lock(&name("main")).expect("first lock");
    assert!(matches!(
        saves.lock(&name("main")),
        Err(SavesError::ProfileInUse(_))
    ));
    assert!(matches!(
        saves.export(&name("main"), &store.path().join("a.tar.gz")),
        Err(SavesError::ProfileInUse(_))
    ));
    assert!(
        saves.lock(&name("other")).is_ok(),
        "other profiles are free"
    );
    drop(lock);
    assert!(saves.lock(&name("main")).is_ok(), "released on drop");
}

#[test]
fn a_live_launch_holds_the_lock_until_its_guard_drops() {
    let store = tempfile::tempdir().expect("tempdir");
    let l = layer(store.path(), "main", &[]);
    let mut cx = ctx(Path::new("/games/game"), RunKind::Live);
    let guard = l.prepare(&mut cx).expect("first launch");
    assert!(l.prepare(&mut cx).is_err(), "second launch refused");
    drop(guard);
    assert!(l.prepare(&mut cx).is_ok());
}

#[test]
fn windows_paths_match_existing_dirs_ignoring_case() {
    let host = tempfile::tempdir().expect("tempdir");
    let prefix = WinePrefix {
        drive_c: host.path().join("drive_c"),
        user: "steamuser".to_string(),
    };
    let low = prefix.user_dir().join("AppData/LocalLow");
    std::fs::create_dir_all(low.join("semiwork/REPO")).expect("mkdir");
    let cx = PathContext {
        wine: Some(prefix),
        ..windows_cx()
    };

    assert_eq!(
        resolve("<winLocalAppDataLow>/semiwork/Repo/*.es3", &cx),
        Location::Bind {
            guest: low.join("semiwork/REPO"),
            store_rel: PathBuf::from("winLocalAppDataLow/semiwork/Repo"),
        }
    );
    assert_eq!(
        crate::literal_path(
            "<winLocalAppDataLow>/SemiWork/repo/New/a.ini",
            &cx,
            Path::new("/g")
        ),
        Ok(low.join("semiwork/REPO/New/a.ini"))
    );
    // Linux paths stay exact.
    let linux = PathContext {
        home: Some(host.path().to_path_buf()),
        ..linux_cx()
    };
    std::fs::create_dir_all(host.path().join("Game")).expect("mkdir");
    assert_eq!(
        crate::literal_path("<home>/game/x", &linux, Path::new("/g")),
        Ok(host.path().join("game/x"))
    );
}

#[test]
fn an_empty_profile_dir_still_adopts_saves_in_other_case() {
    let store = tempfile::tempdir().expect("tempdir");
    let host = tempfile::tempdir().expect("tempdir");
    let prefix = prefix_with_old_save(host.path());
    // Left by a launch that bound the dir before any save existed.
    let stored = store.path().join("game/default/paths/winAppData/studio");
    std::fs::create_dir_all(&stored).expect("mkdir");

    let mut cx = ctx(Path::new("/games/game"), RunKind::Live);
    cx.wine_prefix = Some(prefix);
    layer(store.path(), "default", &["<winAppData>/studio"])
        .prepare(&mut cx)
        .expect("prepare");
    assert_eq!(
        std::fs::read_to_string(stored.join("old.sav")).expect("adopted"),
        "old"
    );
}

#[test]
fn a_dir_with_content_beats_an_empty_one_of_another_case() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("semiwork/Repo")).expect("mkdir");
    std::fs::create_dir_all(dir.path().join("semiwork/REPO")).expect("mkdir");
    std::fs::write(dir.path().join("semiwork/REPO/save.es3"), "x").expect("write");
    assert_eq!(
        crate::location::join_ignoring_case(dir.path(), &["semiwork", "Repo"]),
        dir.path().join("semiwork/REPO")
    );
    // Both empty: the exact spelling.
    std::fs::create_dir_all(dir.path().join("a/X")).expect("mkdir");
    std::fs::create_dir_all(dir.path().join("a/x")).expect("mkdir");
    assert_eq!(
        crate::location::join_ignoring_case(dir.path(), &["a", "x"]),
        dir.path().join("a/x")
    );
}

fn scratch_layer(store: &Path, scratch: &Path, game: &Path, rules: &[&str]) -> SavesLayer {
    SavesLayer {
        game_root: game.to_path_buf(),
        root_store: Some(GameSaves::new(scratch, "game").expect("valid game")),
        ..layer(store, "main", rules)
    }
}

#[test]
fn root_store_takes_game_dir_writes_and_binds_its_save_dirs_from_the_profile() {
    let (store, scratch) = (
        tempfile::tempdir().expect("tmp"),
        tempfile::tempdir().expect("tmp"),
    );
    let cx = ctx(Path::new("/games/game"), RunKind::DryRun);
    let l = scratch_layer(
        store.path(),
        scratch.path(),
        Path::new("/games/game"),
        &["<base>/Saves/*.sav"],
    );
    let needs = l.container_needs(&cx);
    assert_eq!(
        needs[0].mode,
        BindMode::Overlay {
            upper: scratch.path().join("game/main/root"),
            work: scratch.path().join("game/.work/main"),
        }
    );
    assert_eq!(needs[1].source.effective(), Path::new("/games/game/Saves"));
    assert_eq!(
        needs[1].source.host(),
        store.path().join("game/main/paths/base/Saves")
    );
    assert!(l.preflight(&cx).is_ok());
}

#[test]
fn files_right_in_the_game_dir_or_old_writes_keep_the_root_in_the_profile() {
    let (store, scratch) = (
        tempfile::tempdir().expect("tmp"),
        tempfile::tempdir().expect("tmp"),
    );
    let cx = ctx(Path::new("/games/game"), RunKind::DryRun);
    let in_profile = BindMode::Overlay {
        upper: store.path().join("game/main/root"),
        work: store.path().join("game/.work/main"),
    };
    let l = scratch_layer(
        store.path(),
        scratch.path(),
        Path::new("/games/game"),
        &["<base>/*.sav"],
    );
    assert_eq!(l.container_needs(&cx)[0].mode, in_profile);
    assert!(l.preflight(&cx).is_err());

    std::fs::create_dir_all(store.path().join("game/main/root")).expect("mkdir");
    std::fs::write(store.path().join("game/main/root/log.txt"), "x").expect("write");
    let l = scratch_layer(store.path(), scratch.path(), Path::new("/games/game"), &[]);
    assert_eq!(l.container_needs(&cx)[0].mode, in_profile);
}

#[test]
fn live_prepare_seeds_game_dir_saves_and_makes_the_mount_point_in_scratch() {
    let (store, scratch) = (
        tempfile::tempdir().expect("tmp"),
        tempfile::tempdir().expect("tmp"),
    );
    let game = tempfile::tempdir().expect("tmp");
    std::fs::create_dir_all(game.path().join("Saves")).expect("mkdir");
    std::fs::write(game.path().join("Saves/default.sav"), "shipped").expect("write");
    let mut cx = ctx(game.path(), RunKind::Live);
    scratch_layer(store.path(), scratch.path(), game.path(), &["<base>/saves"])
        .prepare(&mut cx)
        .expect("prepare");
    assert!(
        store
            .path()
            .join("game/main/paths/base/Saves/default.sav")
            .is_file()
    );
    assert!(scratch.path().join("game/main/root/Saves").is_dir());
}

#[test]
fn overlays_need_their_lower_and_write_to_their_own_path() {
    let (store, shared) = (
        tempfile::tempdir().expect("tmp"),
        tempfile::tempdir().expect("tmp"),
    );
    let cx = ctx(Path::new("/games/game"), RunKind::DryRun);
    let mut l = layer(store.path(), "main", &[]);
    l.overlays = vec![
        (PathBuf::from("/s/Steam"), shared.path().to_path_buf()),
        (
            PathBuf::from("/s/Other"),
            PathBuf::from("/nonexistent-lower"),
        ),
    ];
    let needs = l.container_needs(&cx);
    assert_eq!(
        needs.len(),
        3,
        "root overlay, then one overlay and its lower"
    );
    assert_eq!(
        needs[1].mode,
        BindMode::Overlay {
            upper: PathBuf::from("/s/Steam"),
            work: PathBuf::from("/s/.Steam.work"),
        }
    );
    assert_eq!(needs[2].source.host(), shared.path());
    assert_eq!(needs[2].mode, BindMode::OverlayLower);
}
