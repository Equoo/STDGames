//! Sets keys in JSON text, keeping key order and the compact or pretty layout.

use serde_json::Value;

/// `text` with every `(key, value)` set; missing objects are created.
pub fn set(text: &str, entries: &[(&str, &Value)]) -> Result<String, String> {
    let mut doc: Value = if text.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?
    };
    for (key, value) in entries {
        *slot(&mut doc, key)? = (*value).clone();
    }
    let pretty = text.trim().is_empty() || text.trim_end().contains('\n');
    let mut out = if pretty {
        serde_json::to_string_pretty(&doc)
    } else {
        serde_json::to_string(&doc)
    }
    .map_err(|e| e.to_string())?;
    if text.ends_with('\n') || text.trim().is_empty() {
        out.push('\n');
    }
    Ok(out)
}

/// The value at `key`: a JSON pointer (`/a/0/b`) or dotted (`a.b`).
fn slot<'a>(doc: &'a mut Value, key: &str) -> Result<&'a mut Value, String> {
    let parts: Vec<String> = match key.strip_prefix('/') {
        Some(pointer) => pointer
            .split('/')
            .map(|p| p.replace("~1", "/").replace("~0", "~"))
            .collect(),
        None => key.split('.').map(str::to_string).collect(),
    };
    if parts.iter().any(String::is_empty) {
        return Err(format!("empty part in key {key:?}"));
    }
    let mut node = doc;
    for part in &parts {
        node = match node {
            Value::Array(items) => {
                let len = items.len();
                part.parse::<usize>()
                    .ok()
                    .and_then(|i| items.get_mut(i))
                    .ok_or_else(|| format!("{key:?}: no index {part} in an array of {len}"))?
            }
            Value::Object(map) => map
                .entry(part.clone())
                .or_insert_with(|| Value::Object(serde_json::Map::new())),
            other => {
                return Err(format!("{key:?}: {part:?} is under {other}, not an object"));
            }
        };
    }
    Ok(node)
}
