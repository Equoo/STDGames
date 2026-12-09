use std::path::PathBuf;

use stdg_core::WinePrefix;
use stdg_saves::{CloudFiles, Os, PathContext};

use super::*;
use crate::cloud::{Listing, RemoteFile};

const SAVE: &str = "%WinAppDataLocalLow%semiwork/Repo/saves/a/a.es3";
const META: &str = "%WinAppDataLocalLow%semiwork/Repo/MetaSave.es3";

fn remote(name: &str, sha: u8, time: u64) -> RemoteFile {
    RemoteFile {
        name: name.to_string(),
        sha: [sha; 20],
        time,
        size: 1,
    }
}

fn listing(files: Vec<RemoteFile>) -> Listing {
    Listing { change: 1, files }
}

fn local(sha: u8, time: u64) -> LocalFile {
    LocalFile {
        path: PathBuf::from(format!("/p/{sha}")),
        sha: [sha; 20],
        time,
    }
}

fn downloads(steps: &[Step]) -> Vec<(&str, bool)> {
    steps
        .iter()
        .filter_map(|s| match s {
            Step::Download { name, backup, .. } => Some((name.as_str(), *backup)),
            _ => None,
        })
        .collect()
}

#[test]
fn pull_takes_cloud_changes_and_keeps_newer_local_ones() {
    let cloud = listing(vec![remote(SAVE, 2, 200), remote(META, 3, 100)]);
    // Synced at 1; the save changed in the cloud only, META on both sides.
    let state = State::of(&[remote(SAVE, 1, 0), remote(META, 1, 0)]);
    let here = |name: &str| {
        let file = if name == SAVE {
            local(1, 50)
        } else {
            local(9, 500)
        };
        Some((PathBuf::from(name), Some(file)))
    };
    let (steps, unmapped) = plan_pull(&cloud, &state, &here);
    // META is newer here: kept, pushed later.
    assert_eq!(downloads(&steps), vec![(SAVE, false)]);
    assert_eq!(unmapped, Vec::<String>::new());

    // Both changed and the cloud is newer: download, keeping ours aside.
    let here = |_: &str| Some((PathBuf::from("x"), Some(local(9, 10))));
    let (steps, _) = plan_pull(&cloud, &state, &here);
    assert_eq!(downloads(&steps), vec![(SAVE, true), (META, true)]);

    // Missing here: download; outside the save dirs: reported.
    let here = |name: &str| (name == SAVE).then(|| (PathBuf::from("x"), None));
    let (steps, unmapped) = plan_pull(&cloud, &state, &here);
    assert_eq!(downloads(&steps), vec![(SAVE, false)]);
    assert_eq!(unmapped, vec![META.to_string()]);
}

#[test]
fn pull_deletes_what_the_cloud_deleted_unless_changed_here() {
    let cloud = listing(vec![]);
    let state = State::of(&[remote(SAVE, 1, 0), remote(META, 1, 0)]);
    let here = |name: &str| {
        let sha = if name == SAVE { 1 } else { 2 };
        Some((PathBuf::from(name), Some(local(sha, 0))))
    };
    let (steps, _) = plan_pull(&cloud, &state, &here);
    assert_eq!(
        steps,
        vec![Step::DeleteLocal {
            path: PathBuf::from(SAVE)
        }]
    );
}

#[test]
fn push_sends_changes_and_new_saves_next_to_the_cloud_files() {
    let cloud = listing(vec![remote(SAVE, 1, 0), remote(META, 1, 0)]);
    let state = State::of(&cloud.files);
    let new_save = "%WinAppDataLocalLow%semiwork/REPO/saves/b/b.es3";
    let locals = vec![
        (SAVE.to_string(), local(2, 10)),
        (META.to_string(), local(1, 10)),
        (new_save.to_string(), local(3, 10)),
        // Not a save: other extension, or outside the cloud's dirs.
        (
            "%WinAppDataLocalLow%semiwork/Repo/Player.log".to_string(),
            local(4, 10),
        ),
        ("%WinAppDataLocalLow%other/x.es3".to_string(), local(5, 10)),
    ];
    let steps = plan_push(&cloud, &state, &locals, &|_| Some(PathBuf::from("x")));
    let uploads: Vec<&str> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Upload { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    // The new save takes the cloud's spelling of its dirs.
    assert_eq!(
        uploads,
        vec![SAVE, "%WinAppDataLocalLow%semiwork/Repo/saves/b/b.es3"]
    );
}

#[test]
fn push_deletes_removed_saves_and_resolves_conflicts() {
    let synced = vec![remote(SAVE, 1, 0), remote(META, 1, 0)];
    let state = State::of(&synced);

    // The save was deleted here, META still is in sync.
    let cloud = listing(synced.clone());
    let locals = vec![(META.to_string(), local(1, 10))];
    let steps = plan_push(&cloud, &state, &locals, &|_| Some(PathBuf::from("x")));
    assert_eq!(
        steps,
        vec![Step::DeleteRemote {
            name: SAVE.to_string()
        }]
    );
    // Not in this launch's save dirs: not deleted.
    assert_eq!(plan_push(&cloud, &state, &locals, &|_| None), Vec::new());

    // Another machine changed META while we did too.
    let cloud = listing(vec![remote(SAVE, 1, 0), remote(META, 7, 100)]);
    let locals = vec![
        (SAVE.to_string(), local(1, 0)),
        (META.to_string(), local(2, 200)),
    ];
    let steps = plan_push(&cloud, &state, &locals, &|_| Some(PathBuf::from("x")));
    assert!(matches!(
        &steps[..],
        [Step::BackupRemote { .. }, Step::Upload { .. }]
    ));
    // Theirs is newer: ours goes aside, theirs comes here.
    let locals = vec![(META.to_string(), local(2, 50))];
    let steps = plan_push(&cloud, &state, &locals, &|_| None);
    assert_eq!(downloads(&steps), vec![(META, true)]);
}

#[test]
fn state_round_trips() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(STATE_FILE);
    assert_eq!(State::load(&path).expect("load"), State::default());
    let mut state = State::of(&[remote(SAVE, 0xab, 0)]);
    state.set(META, [1; 20]);
    state.save(&path).expect("save");
    assert_eq!(State::load(&path).expect("load"), state);
    state.remove(&SAVE.to_uppercase());
    assert_eq!(state.sha(SAVE), None);
}

#[test]
fn names_map_through_the_save_dirs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prefix = dir.path().join("pfx/drive_c");
    let store = dir
        .path()
        .join("profile/paths/home/AppData/LocalLow/semiwork/Repo");
    std::fs::create_dir_all(store.join("saves/a")).expect("mkdir");
    std::fs::write(store.join("saves/a/a.es3"), "s").expect("write");
    std::fs::write(store.join("Player.log"), "l").expect("write");
    let guest = prefix.join("users/steamuser/AppData/LocalLow/semiwork/Repo");
    let files = CloudFiles {
        profile_dir: dir.path().join("profile"),
        cx: PathContext {
            os: Os::Windows,
            home: None,
            xdg_data: None,
            xdg_config: None,
            wine: Some(WinePrefix {
                drive_c: prefix.clone(),
                user: "steamuser".to_string(),
            }),
        },
        dirs: vec![(guest, store.clone())],
    };
    let layout = Layout::new(&files);
    // Case differs from the store's dirs: matched like Windows does.
    assert_eq!(
        layout.path("%WinAppDataLocalLow%SEMIWORK/repo/saves/a/a.es3"),
        Some(store.join("saves/a/a.es3"))
    );
    assert_eq!(
        layout.path("%WinAppDataLocalLow%semiwork/Repo/new.es3"),
        Some(store.join("new.es3"))
    );
    for outside in [
        "%WinAppDataLocalLow%other/x.es3",
        "%WinAppDataLocalLow%semiwork/Repo",
        "%WinAppDataLocalLow%semiwork/Repo/../x",
        "remote_file.sav",
        "%GameInstall%save.dat",
    ] {
        assert_eq!(layout.path(outside), None, "{outside}");
    }
    let names: Vec<String> = layout
        .files()
        .expect("files")
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(
        names,
        vec![
            "%WinAppDataLocalLow%semiwork/Repo/Player.log".to_string(),
            "%WinAppDataLocalLow%semiwork/Repo/saves/a/a.es3".to_string(),
        ]
    );
}
