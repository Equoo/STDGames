use std::path::{Path, PathBuf};

use stdg_core::{
    BindMode, BindPurpose, Binding, FileSetting, HostMatch, IniSetting, PathValue, SettingsPreset,
    WinePrefix,
};
use stdg_saves::{Os, PathContext};

use crate::facts::gpus_in;
use crate::matching::glob_match;
use crate::{Action, Gpu, HostFacts, apply, capture, ini, matches, plan, select};

fn amd_facts() -> HostFacts {
    HostFacts {
        hostname: "pc-room2-07".to_string(),
        machine_id: "abc123".to_string(),
        kernel: "5.15.0-204-generic".to_string(),
        gpus: vec![
            Gpu {
                vendor: 0x8086,
                device: 0x4680,
            },
            Gpu {
                vendor: 0x1002,
                device: 0x743f,
            },
        ],
    }
}

fn preset(name: &str, when: HostMatch) -> SettingsPreset {
    SettingsPreset {
        name: name.to_string(),
        when,
        ..SettingsPreset::default()
    }
}

#[test]
fn ini_replaces_a_key_and_keeps_the_rest() {
    let text = "; graphics\n[Graphics]\nQuality = High\nVsync=1\n\n[Audio]\nQuality=High\n";
    let out = ini::set(text, Some("graphics"), "quality", "Low");
    assert_eq!(
        out,
        "; graphics\n[Graphics]\nQuality = Low\nVsync=1\n\n[Audio]\nQuality=High\n"
    );
}

#[test]
fn ini_adds_missing_keys_and_sections() {
    let out = ini::set(
        "[Graphics]\nVsync=1\n\n[Audio]\n",
        Some("Graphics"),
        "Quality",
        "Low",
    );
    assert_eq!(out, "[Graphics]\nVsync=1\nQuality=Low\n\n[Audio]\n");

    let out = ini::set("[Audio]\nVolume=5\n", Some("Graphics"), "Quality", "Low");
    assert_eq!(out, "[Audio]\nVolume=5\n\n[Graphics]\nQuality=Low\n");

    assert_eq!(ini::set("", Some("G"), "Q", "1"), "[G]\nQ=1\n");
}

#[test]
fn ini_top_level_keys_and_crlf() {
    let out = ini::set("a=1\r\n[S]\r\nb=2\r\n", None, "c", "3");
    assert_eq!(out, "a=1\r\nc=3\r\n[S]\r\nb=2\r\n");
    let out = ini::set("a=1\n[S]\na=2\n", None, "a", "9");
    assert_eq!(out, "a=9\n[S]\na=2\n");
}

#[test]
fn glob_matches_hostnames() {
    assert!(glob_match("pc-room2-*", "pc-room2-07"));
    assert!(glob_match("pc-room?-0*", "pc-room2-07"));
    assert!(glob_match("*", ""));
    assert!(!glob_match("pc-room1-*", "pc-room2-07"));
    assert!(!glob_match("pc-room2", "pc-room2-07"));
}

#[test]
fn match_rules_check_every_set_condition() {
    let facts = amd_facts();
    let ok = |m: HostMatch| matches(&m, &facts).expect("valid rule");

    assert!(ok(HostMatch::default()));
    assert!(ok(HostMatch {
        gpu_vendor: Some("amd".to_string()),
        gpu_device: Some("0x743F".to_string()),
        ..HostMatch::default()
    }));
    // Vendor and device must hold on the same GPU.
    assert!(!ok(HostMatch {
        gpu_vendor: Some("intel".to_string()),
        gpu_device: Some("0x743f".to_string()),
        ..HostMatch::default()
    }));
    assert!(ok(HostMatch {
        kernel_below: Some("6.6".to_string()),
        kernel_at_least: Some("5.15".to_string()),
        ..HostMatch::default()
    }));
    assert!(!ok(HostMatch {
        kernel_at_least: Some("5.15.1".to_string()),
        ..HostMatch::default()
    }));
    assert!(!ok(HostMatch {
        hostname: Some("pc-room1-*".to_string()),
        ..HostMatch::default()
    }));
    assert!(!ok(HostMatch {
        gpu_vendor: Some("nvidia".to_string()),
        ..HostMatch::default()
    }));
}

#[test]
fn bad_match_values_are_errors() {
    let presets = [preset(
        "x",
        HostMatch {
            gpu_vendor: Some("matrox?".to_string()),
            ..HostMatch::default()
        },
    )];
    let err = select(&presets, &amd_facts()).expect_err("bad vendor");
    assert!(err.to_string().contains("gpu_vendor"));
}

#[test]
fn first_matching_preset_wins() {
    let presets = [
        preset(
            "nvidia",
            HostMatch {
                gpu_vendor: Some("nvidia".to_string()),
                ..HostMatch::default()
            },
        ),
        preset(
            "room2",
            HostMatch {
                hostname: Some("pc-room2-*".to_string()),
                ..HostMatch::default()
            },
        ),
        preset("fallback", HostMatch::default()),
    ];
    let chosen = select(&presets, &amd_facts()).expect("valid");
    assert_eq!(chosen.map(|p| p.name.as_str()), Some("room2"));
}

#[test]
fn gpus_are_read_from_drm_cards() {
    let drm = tempfile::tempdir().expect("tempdir");
    for (card, vendor, device) in [
        ("card0", "0x1002", "0x743f"),
        ("card1", "0x8086", "0x4680"),
        ("card1-HDMI-A-1", "0xffff", "0xffff"),
    ] {
        let dev = drm.path().join(card).join("device");
        std::fs::create_dir_all(&dev).expect("mkdir");
        std::fs::write(dev.join("vendor"), format!("{vendor}\n")).expect("write");
        std::fs::write(dev.join("device"), format!("{device}\n")).expect("write");
    }
    assert_eq!(
        gpus_in(drm.path()),
        vec![
            Gpu {
                vendor: 0x1002,
                device: 0x743f
            },
            Gpu {
                vendor: 0x8086,
                device: 0x4680
            },
        ]
    );
}

/// A Windows game with a save-profile bind and a read-only game dir overlay.
struct Setup {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    drive_c: PathBuf,
    store: PathBuf,
    upper: PathBuf,
    fix: PathBuf,
    bindings: Vec<Binding>,
    cx: PathContext,
}

fn setup() -> Setup {
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = |s: &str| tmp.path().join(s);
    let (root, drive_c, store, upper, fix) = (
        p("game"),
        p("pfx/drive_c"),
        p("profile/paths/winLocalAppDataLow/Studio/Game"),
        p("profile/root"),
        p("onlinefix"),
    );
    let save_dir = drive_c.join("users/steamuser/AppData/LocalLow/Studio/Game");
    let bindings = vec![
        Binding {
            source: PathValue::Host(root.clone()),
            mode: BindMode::Overlay {
                upper: upper.clone(),
                work: p("work"),
            },
            purpose: BindPurpose("saves-root".to_string()),
        },
        Binding {
            source: PathValue::Translated {
                host: fix.clone(),
                guest: root.clone(),
            },
            mode: BindMode::OverlayLower,
            purpose: BindPurpose("onlinefix".to_string()),
        },
        Binding {
            source: PathValue::Translated {
                host: store.clone(),
                guest: save_dir,
            },
            mode: BindMode::ReadWrite,
            purpose: BindPurpose("saves".to_string()),
        },
        Binding {
            source: PathValue::Host(p("proton")),
            mode: BindMode::ReadOnly,
            purpose: BindPurpose("proton".to_string()),
        },
    ];
    let cx = PathContext::from_env(
        Os::Windows,
        Some(WinePrefix {
            drive_c: drive_c.clone(),
            user: "steamuser".to_string(),
        }),
    );
    Setup {
        _tmp: tmp,
        root,
        drive_c,
        store,
        upper,
        fix,
        bindings,
        cx,
    }
}

#[test]
fn targets_land_where_the_game_reads_them() {
    let s = setup();
    let preset = SettingsPreset {
        name: "low".to_string(),
        files: vec![FileSetting {
            from: PathBuf::from("/presets/low.es3"),
            to: "<winLocalAppDataLow>/Studio/Game/Settings.es3".to_string(),
        }],
        ini: vec![
            IniSetting {
                path: "<base>/Config/game.ini".to_string(),
                section: Some("Graphics".to_string()),
                key: "Quality".to_string(),
                value: "Low".to_string(),
            },
            IniSetting {
                path: "<base>/Config/game.ini".to_string(),
                section: Some("Graphics".to_string()),
                key: "Vsync".to_string(),
                value: "0".to_string(),
            },
            IniSetting {
                path: "<winDir>/system.ini".to_string(),
                section: None,
                key: "x".to_string(),
                value: "1".to_string(),
            },
        ],
        ..SettingsPreset::default()
    };
    let writes = plan(&preset, &s.cx, &s.root, &s.bindings).expect("plan");
    assert_eq!(writes.len(), 3);

    // Under a save bind: into the profile.
    assert_eq!(writes[0].file.write, s.store.join("Settings.es3"));
    // Game dir: into the overlay upper; read upper, online-fix, then the game.
    assert_eq!(writes[1].file.write, s.upper.join("Config/game.ini"));
    assert_eq!(
        writes[1].file.read,
        vec![
            s.upper.join("Config/game.ini"),
            s.fix.join("Config/game.ini"),
            s.root.join("Config/game.ini"),
        ]
    );
    assert!(matches!(&writes[1].action, Action::Ini(keys) if keys.len() == 2));
    // Not mounted: straight to the prefix.
    assert_eq!(writes[2].file.write, s.drive_c.join("windows/system.ini"));
}

#[test]
fn read_only_targets_and_bad_paths_are_errors() {
    let s = setup();
    let to = |to: &str| SettingsPreset {
        name: "x".to_string(),
        files: vec![FileSetting {
            from: PathBuf::from("/p"),
            to: to.to_string(),
        }],
        ..SettingsPreset::default()
    };
    let proton = s.bindings[3].source.host().display().to_string();
    let ro = plan(
        &to(&format!("<base>/{proton}")),
        &s.cx,
        Path::new("/"),
        &s.bindings,
    );
    assert!(ro.expect_err("read-only").to_string().contains("read-only"));
    for bad in [
        "no-placeholder.ini",
        "<base>",
        "<base>/../x",
        "<base>/*.ini",
        "<nope>/x",
    ] {
        assert!(
            plan(&to(bad), &s.cx, &s.root, &s.bindings).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn apply_writes_presets_and_capture_reads_them_back() {
    let s = setup();
    let presets = tempfile::tempdir().expect("tempdir");
    let from = presets.path().join("high/Settings.es3");
    std::fs::create_dir_all(from.parent().expect("parent")).expect("mkdir");
    std::fs::write(&from, b"high").expect("write");
    // The game ships an INI; the online-fix overlay replaces it.
    for (dir, text) in [
        (&s.root, "[Graphics]\nQuality=Ultra\n"),
        (&s.fix, "[Graphics]\nQuality=Epic\nFov=90\n"),
    ] {
        std::fs::create_dir_all(dir.join("Config")).expect("mkdir");
        std::fs::write(dir.join("Config/game.ini"), text).expect("write");
    }

    let preset = SettingsPreset {
        name: "high".to_string(),
        files: vec![FileSetting {
            from: from.clone(),
            to: "<winLocalAppDataLow>/Studio/Game/Settings.es3".to_string(),
        }],
        ini: vec![IniSetting {
            path: "<base>/Config/game.ini".to_string(),
            section: Some("Graphics".to_string()),
            key: "Quality".to_string(),
            value: "High".to_string(),
        }],
        ..SettingsPreset::default()
    };
    let writes = plan(&preset, &s.cx, &s.root, &s.bindings).expect("plan");
    apply(&writes).expect("apply");

    assert_eq!(
        std::fs::read(s.store.join("Settings.es3")).expect("read"),
        b"high"
    );
    assert_eq!(
        std::fs::read_to_string(s.upper.join("Config/game.ini")).expect("read"),
        "[Graphics]\nQuality=High\nFov=90\n"
    );
    // The game dir itself is never written.
    assert_eq!(
        std::fs::read_to_string(s.root.join("Config/game.ini")).expect("read"),
        "[Graphics]\nQuality=Ultra\n"
    );

    // The player changes the settings; capture brings them into the preset.
    std::fs::write(s.store.join("Settings.es3"), b"tuned").expect("write");
    assert_eq!(capture(&writes).expect("capture"), vec![from.clone()]);
    assert_eq!(std::fs::read(&from).expect("read"), b"tuned");
}

#[test]
fn capture_needs_the_game_file() {
    let s = setup();
    let preset = SettingsPreset {
        name: "high".to_string(),
        files: vec![FileSetting {
            from: s.root.join("unused"),
            to: "<winLocalAppDataLow>/Studio/Game/Settings.es3".to_string(),
        }],
        ..SettingsPreset::default()
    };
    let writes = plan(&preset, &s.cx, &s.root, &s.bindings).expect("plan");
    let err = capture(&writes).expect_err("nothing yet");
    assert!(err.to_string().contains("does not exist yet"));
}
