//! Writes captured preset values into a game config, keeping its comments and layout.

use anyhow::{Context as _, bail};
use stdg_core::{RegistrySetting, SettingsPreset};
use toml_edit::{Array, DocumentMut, InlineTable, Item, TableLike, Value};

/// The registry fields holding a value; a setting uses exactly one.
const REG_FIELDS: [&str; 6] = ["dword", "qword", "string", "cstring", "hex", "raw"];

/// `text` with the values that differ between `old` and `new` (both the preset
/// `old.name`) rewritten; returns the text and what changed.
pub(crate) fn update(
    text: &str,
    old: &SettingsPreset,
    new: &SettingsPreset,
) -> anyhow::Result<(String, Vec<String>)> {
    let mut doc: DocumentMut = text.parse().context("parsing the game config")?;
    let preset = doc
        .get_mut("settings")
        .map(rows)
        .unwrap_or_default()
        .into_iter()
        .find(|t| t.get("name").and_then(Item::as_str) == Some(old.name.as_str()))
        .with_context(|| format!("no [[settings]] named {:?} in the file", old.name))?;
    let mut changed = Vec::new();

    let mut ini = preset.get_mut("ini").map(rows).unwrap_or_default();
    check(ini.len(), old.ini.len(), "ini")?;
    for ((row, before), after) in ini.iter_mut().zip(&old.ini).zip(&new.ini) {
        if before.value != after.value {
            set(*row, "value", after.value.as_str().into());
            changed.push(format!("{} {} = {}", after.path, after.key, after.value));
        }
    }
    drop(ini);

    let mut json = preset.get_mut("json").map(rows).unwrap_or_default();
    check(json.len(), old.json.len(), "json")?;
    for ((row, before), after) in json.iter_mut().zip(&old.json).zip(&new.json) {
        if before.value == after.value {
            continue;
        }
        let Some(value) = toml_value(&after.value) else {
            changed.push(format!("{} {}: has a null, kept", after.path, after.key));
            continue;
        };
        set(*row, "value", value);
        changed.push(format!("{} {} = {}", after.path, after.key, after.value));
    }
    drop(json);

    let mut registry = preset.get_mut("registry").map(rows).unwrap_or_default();
    check(registry.len(), old.registry.len(), "registry")?;
    for ((row, before), after) in registry.iter_mut().zip(&old.registry).zip(&new.registry) {
        if before == after {
            continue;
        }
        let (field, value) = reg_field(after);
        for other in REG_FIELDS.iter().filter(|f| **f != field) {
            row.remove(other);
        }
        changed.push(format!("{} {} = {value}", after.key, after.name));
        set(*row, field, value);
    }
    Ok((doc.to_string(), changed))
}

/// The tables of `[[a]]` or `a = [{..}, ..]`.
fn rows(item: &mut Item) -> Vec<&mut dyn TableLike> {
    match item {
        Item::ArrayOfTables(tables) => tables.iter_mut().map(|t| t as &mut dyn TableLike).collect(),
        Item::Value(Value::Array(items)) => items
            .iter_mut()
            .filter_map(|v| v.as_inline_table_mut().map(|t| t as &mut dyn TableLike))
            .collect(),
        _ => Vec::new(),
    }
}

fn check(found: usize, expected: usize, kind: &str) -> anyhow::Result<()> {
    if found != expected {
        bail!("the preset's {kind} list has {found} tables in the file, {expected} loaded");
    }
    Ok(())
}

/// Replaces `key`, keeping the spacing around its old value.
fn set(row: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(old) = row.get(key).and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
    }
    row.insert(key, Item::Value(value));
}

fn reg_field(s: &RegistrySetting) -> (&'static str, Value) {
    match s {
        RegistrySetting { dword: Some(v), .. } => ("dword", i64::from(*v).into()),
        RegistrySetting { qword: Some(v), .. } => match i64::try_from(*v) {
            Ok(v) => ("qword", v.into()),
            Err(_) => ("raw", reg_raw(s).into()),
        },
        RegistrySetting {
            string: Some(v), ..
        } => ("string", v.as_str().into()),
        RegistrySetting {
            cstring: Some(v), ..
        } => ("cstring", v.as_str().into()),
        RegistrySetting { hex: Some(v), .. } => ("hex", v.as_str().into()),
        _ => ("raw", reg_raw(s).into()),
    }
}

fn reg_raw(s: &RegistrySetting) -> String {
    s.raw
        .clone()
        .or_else(|| stdg_settings::reg::data(s).ok())
        .unwrap_or_default()
}

/// `v` as TOML; `None` when it holds a null, which TOML has no word for.
fn toml_value(v: &serde_json::Value) -> Option<Value> {
    Some(match v {
        serde_json::Value::Null => return None,
        serde_json::Value::Bool(b) => (*b).into(),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64()?.into(),
        },
        serde_json::Value::String(s) => s.as_str().into(),
        serde_json::Value::Array(items) => {
            let mut out = Array::new();
            for item in items {
                out.push(toml_value(item)?);
            }
            Value::Array(out)
        }
        serde_json::Value::Object(map) => {
            let mut out = InlineTable::new();
            for (k, item) in map {
                out.insert(k, toml_value(item)?);
            }
            Value::InlineTable(out)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: &str = r#"# My game.
target = { kind = "windows" }

# Tuned on the RX 6500.
[[settings]]
name = "rx6500"
ini = [
	{ path = "<base>/game.ini", section = "Graphics", key = "Quality", value = "High" },
	{ path = "<base>/game.ini", key = "Fov", value = "90" },
]
registry = [
	{ key = 'HKCU\Software\X', name = "Width", dword = 1920 }, # the window
	{ key = 'HKCU\Software\X', name = "Mode", dword = 1 },
]

[[settings]]
name = "other"

[[settings.json]]
path = "<base>/s.json"
key = "graphics"
value = "low"
"#;

    fn load(name: &str) -> SettingsPreset {
        #[derive(serde::Deserialize)]
        struct File {
            settings: Vec<SettingsPreset>,
        }
        let file: File = toml::from_str(GAME).expect("parse");
        file.settings
            .into_iter()
            .find(|p| p.name == name)
            .expect("preset")
    }

    #[test]
    fn changed_values_are_rewritten_in_place() {
        let old = load("rx6500");
        let mut new = old.clone();
        new.ini[0].value = "Low".to_string();
        new.registry[0].dword = Some(1280);
        new.registry[1] = RegistrySetting {
            dword: None,
            raw: Some("hex(2):00".to_string()),
            ..new.registry[1].clone()
        };
        let (text, changed) = update(GAME, &old, &new).expect("update");
        assert_eq!(changed.len(), 3);
        let expected = GAME
            .replace(
                r#"key = "Quality", value = "High" }"#,
                r#"key = "Quality", value = "Low" }"#,
            )
            .replace(
                "dword = 1920 }, # the window",
                "dword = 1280 }, # the window",
            )
            .replace(
                r#"name = "Mode", dword = 1 }"#,
                r#"name = "Mode", raw = "hex(2):00" }"#,
            );
        assert_eq!(text, expected);
        // Read back, it is the captured preset.
        let file: toml::Table = toml::from_str(&text).expect("parse");
        assert!(file.contains_key("settings"));
    }

    #[test]
    fn tables_and_json_values_are_written() {
        let old = load("other");
        let mut new = old.clone();
        new.json[0].value = serde_json::json!({ "preset": 3, "scale": [1.5, true] });
        let (text, _) = update(GAME, &old, &new).expect("update");
        assert!(
            text.ends_with("value = { preset = 3, scale = [1.5, true] }\n"),
            "{text}"
        );

        new.json[0].value = serde_json::json!([null]);
        let (text, changed) = update(GAME, &old, &new).expect("update");
        assert_eq!(text, GAME);
        assert!(changed[0].ends_with("kept"));

        let mut missing = old.clone();
        missing.name = "nope".to_string();
        assert!(update(GAME, &missing, &missing).is_err());
    }
}
