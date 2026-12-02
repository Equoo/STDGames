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
    std::fs::write(
        s.upper.join("Config/game.ini"),
        "[Graphics]\nQuality = Medium\nFov=90\n",
    )
    .expect("write");
    let captured = capture(&preset, &writes).expect("capture");
    assert_eq!(captured.files, vec![from.clone()]);
    assert_eq!(std::fs::read(&from).expect("read"), b"tuned");
    assert_eq!(captured.preset.ini[0].value, "Medium");
    assert_eq!(captured.missing, Vec::<String>::new());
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
    let err = capture(&preset, &writes).expect_err("nothing yet");
    assert!(err.to_string().contains("does not exist yet"));
}

#[test]
fn json_sets_nested_keys_and_keeps_order_and_layout() {
    let low = serde_json::json!("low");
    let fov = serde_json::json!(90);
    let pretty = "{\n  \"b\": 1,\n  \"graphics\": {\n    \"quality\": \"high\"\n  },\n  \"a\": [10, 20]\n}\n";
    let out = crate::json::set(pretty, &[("graphics.quality", &low), ("/a/1", &fov)]).expect("set");
    assert_eq!(
        out,
        "{\n  \"b\": 1,\n  \"graphics\": {\n    \"quality\": \"low\"\n  },\n  \"a\": [\n    10,\n    90\n  ]\n}\n"
    );

    let out = crate::json::set(r#"{"z":0}"#, &[("new.deep.key", &low)]).expect("set");
    assert_eq!(out, r#"{"z":0,"new":{"deep":{"key":"low"}}}"#);
    assert_eq!(
        crate::json::set("", &[("a", &fov)]).expect("set"),
        "{\n  \"a\": 90\n}\n"
    );
    let dotted = serde_json::json!(1);
    assert_eq!(
        crate::json::set("{}", &[("/a.b~1c", &dotted)]).expect("set"),
        r#"{"a.b/c":1}"#
    );
}

#[test]
fn json_refuses_to_walk_through_values() {
    let v = serde_json::json!(1);
    assert!(crate::json::set(r#"{"a":5}"#, &[("a.b", &v)]).is_err());
    assert!(crate::json::set(r#"{"a":[1]}"#, &[("a.3", &v)]).is_err());
    assert!(crate::json::set("not json", &[("a", &v)]).is_err());
    assert!(crate::json::set("{}", &[("a..b", &v)]).is_err());
}

fn reg_setting(name: &str) -> stdg_core::RegistrySetting {
    stdg_core::RegistrySetting {
        key: r"HKCU\Software\semiwork\REPO".to_string(),
        name: name.to_string(),
        ..stdg_core::RegistrySetting::default()
    }
}

#[test]
fn registry_values_use_wine_syntax() {
    let data = |s: stdg_core::RegistrySetting| crate::reg::data(&s);
    assert_eq!(
        data(stdg_core::RegistrySetting {
            dword: Some(1280),
            ..reg_setting("w")
        }),
        Ok("dword:00000500".to_string())
    );
    assert_eq!(
        data(stdg_core::RegistrySetting {
            qword: Some(1),
            ..reg_setting("q")
        }),
        Ok("hex(b):01,00,00,00,00,00,00,00".to_string())
    );
    assert_eq!(
        data(stdg_core::RegistrySetting {
            string: Some("C:\\Games \"x\" é".to_string()),
            ..reg_setting("s")
        }),
        Ok(r#""C:\\Games \"x\" \x00e9""#.to_string())
    );
    assert_eq!(
        data(stdg_core::RegistrySetting {
            cstring: Some("1".to_string()),
            ..reg_setting("c")
        }),
        Ok("hex:31,00".to_string())
    );
    assert_eq!(
        data(stdg_core::RegistrySetting {
            hex: Some("0A FF".to_string()),
            ..reg_setting("h")
        }),
        Ok("hex:0a,ff".to_string())
    );
    assert!(data(reg_setting("none")).is_err());
    assert!(
        data(stdg_core::RegistrySetting {
            dword: Some(1),
            string: Some("x".to_string()),
            ..reg_setting("two")
        })
        .is_err()
    );
    assert_eq!(
        crate::reg::split_key(r"HKEY_LOCAL_MACHINE\Software\X\"),
        Ok((crate::reg::Hive::Machine, r"Software\X".to_string()))
    );
    assert!(crate::reg::split_key(r"HKCR\x").is_err());
    assert!(crate::reg::split_key("HKCU").is_err());
}

const USER_REG: &str = r#"WINE REGISTRY Version 2
;; All keys relative to \\User\\S-1-5-21-0-0-0-1000

#arch=win64

[Software\\semiwork\\REPO] 1795904238
#time=1dd7f863b3e5862
"player_id_h1005775819"=hex:43,\
  57,4b,00
"Screenmanager Resolution Width_h182942802"=dword:00000780
"UnitySelectMonitor_h17969598"=dword:00000000

[Software\\Valve\\Steam] 1795904223
"language"="english"
"#;

#[test]
fn registry_edits_keep_the_rest_of_the_file() {
    let key = r"Software\semiwork\REPO";
    // Replaces a value, ignoring case of key and name.
    let out = crate::reg::set(
        USER_REG,
        r"software\SEMIWORK\repo",
        "screenmanager resolution width_h182942802",
        "dword:00000500",
        1,
    );
    assert_eq!(out, USER_REG.replace("dword:00000780", "dword:00000500"));
    // A multi-line value is replaced whole.
    let out = crate::reg::set(USER_REG, key, "player_id_h1005775819", "hex:31,00", 1);
    assert_eq!(out, USER_REG.replace("hex:43,\\\n  57,4b,00", "hex:31,00"));
    // A new value goes at the end of its key, before the blank line.
    let out = crate::reg::set(USER_REG, key, "New", "dword:00000001", 1);
    assert_eq!(
        out,
        USER_REG.replace(
            "dword:00000000\n\n[Software\\\\Valve",
            "dword:00000000\n\"New\"=dword:00000001\n\n[Software\\\\Valve"
        )
    );
    // A new key is appended with a timestamp.
    let out = crate::reg::set(USER_REG, r"Software\Studio\Game", "@", "\"v\"", 42);
    assert!(out.starts_with(USER_REG.trim_end()));
    assert!(out.ends_with("\n\n[Software\\\\Studio\\\\Game] 42\n@=\"v\"\n"));
}

#[test]
fn registry_writes_go_to_the_prefix_and_wait_for_it() {
    let s = setup();
    let preset = SettingsPreset {
        name: "low".to_string(),
        registry: vec![stdg_core::RegistrySetting {
            dword: Some(1280),
            ..reg_setting("Screenmanager Resolution Width_h182942802")
        }],
        json: vec![stdg_core::JsonSetting {
            path: "<base>/settings.json".to_string(),
            key: "graphics.quality".to_string(),
            value: serde_json::json!("low"),
        }],
        ..SettingsPreset::default()
    };
    let writes = plan(&preset, &s.cx, &s.root, &s.bindings).expect("plan");
    let user_reg = s.drive_c.parent().expect("prefix").join("user.reg");
    assert_eq!(writes[1].file.write, user_reg);

    // New prefix: the registry is skipped, JSON is written to the overlay.
    assert_eq!(
        apply(&writes).expect("apply"),
        vec![crate::Skipped::NewPrefix(user_reg.clone())]
    );
    assert!(!user_reg.exists());
    assert_eq!(
        std::fs::read_to_string(s.upper.join("settings.json")).expect("read"),
        "{\n  \"graphics\": {\n    \"quality\": \"low\"\n  }\n}\n"
    );

    std::fs::write(&user_reg, USER_REG).expect("write");
    assert_eq!(apply(&writes).expect("apply"), Vec::<crate::Skipped>::new());
    assert!(
        std::fs::read_to_string(&user_reg)
            .expect("read")
            .contains("\"Screenmanager Resolution Width_h182942802\"=dword:00000500\n")
    );
}

#[test]
fn registry_needs_a_windows_prefix() {
    let s = setup();
    let preset = SettingsPreset {
        name: "linux".to_string(),
        registry: vec![stdg_core::RegistrySetting {
            dword: Some(1),
            ..reg_setting("x")
        }],
        ..SettingsPreset::default()
    };
    let linux = PathContext::from_env(Os::Linux, None);
    let err = plan(&preset, &linux, &s.root, &s.bindings).expect_err("no prefix");
    assert!(err.to_string().contains("Wine prefix"));
}

#[test]
fn ini_and_json_values_read_back() {
    let text = "top = 1\n[Graphics]\n; Quality=Old\nquality = High \n[Audio]\nQuality=x\n";
    assert_eq!(
        ini::get(text, Some("graphics"), "Quality"),
        Some("High".into())
    );
    assert_eq!(ini::get(text, None, "top"), Some("1".into()));
    assert_eq!(ini::get(text, None, "Quality"), None);
    assert_eq!(ini::get(text, Some("Video"), "Quality"), None);

    let json = r#"{"a": {"b": [10, {"c": true}]}}"#;
    let get = |key| crate::json::get(json, key).expect("json");
    assert_eq!(get("a.b.1.c"), Some(serde_json::json!(true)));
    assert_eq!(get("/a/b/0"), Some(serde_json::json!(10)));
    assert_eq!(get("a.x"), None);
    assert_eq!(get("a.b.5"), None);
    assert!(crate::json::get("nope", "a").is_err());
}

#[test]
fn registry_values_read_back_in_their_preset_type() {
    let key = r"Software\semiwork\REPO";
    assert_eq!(
        crate::reg::get(USER_REG, r"SOFTWARE\semiwork\repo", "player_id_h1005775819"),
        Some("hex:43,57,4b,00".to_string())
    );
    assert_eq!(crate::reg::get(USER_REG, key, "language"), None);
    assert_eq!(
        crate::reg::get(USER_REG, r"Software\Valve\Steam", "language"),
        Some("\"english\"".to_string())
    );

    let typed = |s: stdg_core::RegistrySetting, data: &str| crate::reg::typed(&s, data);
    let dword = stdg_core::RegistrySetting {
        dword: Some(1),
        ..reg_setting("w")
    };
    assert_eq!(typed(dword.clone(), "dword:00000780").dword, Some(1920));
    let cstring = stdg_core::RegistrySetting {
        cstring: Some("x".into()),
        ..reg_setting("c")
    };
    assert_eq!(
        typed(cstring, "hex:43,57,4b,00").cstring,
        Some("CWK".into())
    );
    let string = stdg_core::RegistrySetting {
        string: Some("x".into()),
        ..reg_setting("s")
    };
    assert_eq!(
        typed(string, r#""C:\\Games \"x\" \x00e9""#).string,
        Some("C:\\Games \"x\" é".into())
    );
    let qword = stdg_core::RegistrySetting {
        qword: Some(0),
        ..reg_setting("q")
    };
    assert_eq!(
        typed(qword, "hex(b):01,00,00,00,00,00,00,00").qword,
        Some(1)
    );
    // The type changed in the game: kept as written.
    let changed = typed(dword, "\"text\"");
    assert_eq!(
        (changed.dword, changed.raw),
        (None, Some("\"text\"".into()))
    );
    for s in [
        stdg_core::RegistrySetting {
            hex: Some("00".into()),
            ..reg_setting("h")
        },
        stdg_core::RegistrySetting {
            raw: Some("hex(2):00".into()),
            ..reg_setting("r")
        },
    ] {
        let data = crate::reg::data(&s).expect("data");
        assert_eq!(typed(s.clone(), &data), s);
    }
}

#[test]
fn capture_reads_json_and_registry_back() {
    let s = setup();
    let preset = SettingsPreset {
        name: "low".to_string(),
        registry: vec![
            stdg_core::RegistrySetting {
                dword: Some(1280),
                ..reg_setting("Screenmanager Resolution Width_h182942802")
            },
            stdg_core::RegistrySetting {
                dword: Some(1),
                ..reg_setting("Gone")
            },
        ],
        json: vec![stdg_core::JsonSetting {
            path: "<base>/settings.json".to_string(),
            key: "graphics.quality".to_string(),
            value: serde_json::json!("low"),
        }],
        ..SettingsPreset::default()
    };
    let writes = plan(&preset, &s.cx, &s.root, &s.bindings).expect("plan");
    // Nothing written by the game yet.
    assert!(capture(&preset, &writes).is_err());

    std::fs::create_dir_all(&s.upper).expect("mkdir");
    std::fs::write(
        s.upper.join("settings.json"),
        r#"{"graphics": {"quality": {"preset": 3}}}"#,
    )
    .expect("write");
    let user_reg = s.drive_c.parent().expect("prefix").join("user.reg");
    std::fs::create_dir_all(&s.drive_c).expect("mkdir");
    std::fs::write(&user_reg, USER_REG).expect("write");

    let captured = capture(&preset, &writes).expect("capture");
    assert_eq!(
        captured.preset.json[0].value,
        serde_json::json!({"preset": 3})
    );
    assert_eq!(captured.preset.registry[0].dword, Some(1920));
    assert_eq!(captured.preset.registry[1], preset.registry[1]);
    assert_eq!(
        captured.missing,
        vec![r"HKCU\Software\semiwork\REPO Gone".to_string()]
    );
    assert_eq!(captured.files, Vec::<PathBuf>::new());
}

#[test]
fn wine_is_found_by_its_server_dir() {
    use std::os::unix::fs::MetadataExt as _;
    let prefix = tempfile::tempdir().expect("tempdir");
    let meta = std::fs::metadata(prefix.path()).expect("meta");
    let dir = crate::wine::server_dir(prefix.path()).expect("dir");
    assert!(
        dir.to_string_lossy()
            .ends_with(&format!("/server-{:x}-{:x}", meta.dev(), meta.ino())),
        "{}",
        dir.display()
    );
    assert_eq!(crate::wine::server_dir(&prefix.path().join("none")), None);

    // A process working in a dir stands for the wineserver.
    let server = tempfile::tempdir().expect("tempdir");
    let server_path = server.path().canonicalize().expect("canonical");
    let proc = std::path::Path::new("/proc");
    assert!(!crate::wine::has_process_in(proc, &server_path));
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .current_dir(&server_path)
        .spawn()
        .expect("spawn");
    let found = crate::wine::has_process_in(proc, &server_path);
    child.kill().expect("kill");
    child.wait().expect("wait");
    assert!(found);
    // No wineserver for a fresh prefix: no wait.
    assert!(crate::wine::wait_idle(
        prefix.path(),
        std::time::Duration::ZERO
    ));
}
