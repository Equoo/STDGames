//! Sets values in Wine's `user.reg` / `system.reg` text, keeping everything else.

use std::fmt::Write as _;

use stdg_core::RegistrySetting;

/// Which registry file a key lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hive {
    /// `HKEY_CURRENT_USER`: `user.reg`.
    User,
    /// `HKEY_LOCAL_MACHINE`: `system.reg`.
    Machine,
}

impl Hive {
    /// The file in the prefix dir.
    pub fn file_name(self) -> &'static str {
        match self {
            Hive::User => "user.reg",
            Hive::Machine => "system.reg",
        }
    }
}

/// The hive and the key below it: `HKCU\Software\X` gives `(User, "Software\X")`.
pub fn split_key(key: &str) -> Result<(Hive, String), String> {
    let (root, rest) = key
        .split_once('\\')
        .ok_or_else(|| format!("{key:?} has no hive (HKCU\\... or HKLM\\...)"))?;
    let hive = match root.to_ascii_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => Hive::User,
        "HKLM" | "HKEY_LOCAL_MACHINE" => Hive::Machine,
        other => return Err(format!("unsupported hive {other:?} in {key:?}")),
    };
    let rest = rest.trim_matches('\\');
    if rest.is_empty() {
        return Err(format!("{key:?} names no key"));
    }
    Ok((hive, rest.to_string()))
}

/// The data of `setting` in `.reg` syntax; exactly one typed field must be set.
pub fn data(setting: &RegistrySetting) -> Result<String, String> {
    let mut found = Vec::new();
    if let Some(v) = setting.dword {
        found.push(format!("dword:{v:08x}"));
    }
    if let Some(v) = setting.qword {
        found.push(format!("hex(b):{}", hex_bytes(&v.to_le_bytes())));
    }
    if let Some(v) = &setting.string {
        found.push(quote(v));
    }
    if let Some(v) = &setting.cstring {
        let mut bytes = v.as_bytes().to_vec();
        bytes.push(0);
        found.push(format!("hex:{}", hex_bytes(&bytes)));
    }
    if let Some(v) = &setting.hex {
        found.push(format!("hex:{}", parse_hex_list(v)?));
    }
    if let Some(v) = &setting.raw {
        found.push(v.clone());
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!(
            "{}: set one of dword, qword, string, cstring, hex, raw",
            setting.name
        )),
        _ => Err(format!("{}: set only one value type", setting.name)),
    }
}

/// `text` with `name` set to `data` under `key` (below the hive).
pub fn set(text: &str, key: &str, name: &str, data: &str, now: u64) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let entry = format!("{}={data}", value_name(name));

    let Some(start) = lines
        .iter()
        .position(|l| section_key(l).is_some_and(|k| k.eq_ignore_ascii_case(key)))
    else {
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        lines.push(String::new());
        lines.push(format!("[{}] {now}", escape_key(key)));
        lines.push(entry);
        return join(&lines);
    };

    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with('['))
        .map_or(lines.len(), |i| start + 1 + i);
    let mut i = start + 1;
    let mut last_entry = start;
    while i < end {
        // A value continues on the next line while its line ends with `\`.
        let mut j = i;
        while j + 1 < end && lines[j].ends_with('\\') {
            j += 1;
        }
        if !lines[i].trim().is_empty() {
            last_entry = j;
        }
        if let Some(existing) = entry_name(&lines[i]).filter(|n| n.eq_ignore_ascii_case(name)) {
            // Keep the file's spelling of the name.
            lines.splice(i..=j, [format!("{}={data}", value_name(&existing))]);
            return join(&lines);
        }
        i = j + 1;
    }
    lines.insert(last_entry + 1, entry);
    join(&lines)
}

/// The key of a `[Software\\X] 123` header, unescaped.
fn section_key(line: &str) -> Option<String> {
    let inner = line.strip_prefix('[')?;
    let close = inner.rfind(']')?;
    Some(inner[..close].replace("\\\\", "\\"))
}

/// The name of a `"name"=...` or `@=...` line, unescaped.
fn entry_name(line: &str) -> Option<String> {
    if line.starts_with("@=") {
        return Some("@".to_string());
    }
    let mut chars = line.strip_prefix('"')?.chars();
    let mut name = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.push(chars.next()?),
            '"' => return chars.as_str().starts_with('=').then_some(name),
            c => name.push(c),
        }
    }
    None
}

fn value_name(name: &str) -> String {
    if name == "@" {
        "@".to_string()
    } else {
        quote(name)
    }
}

fn escape_key(key: &str) -> String {
    key.replace('\\', "\\\\")
}

/// A `.reg` string: `\`, `"` and non-printable chars escaped.
fn quote(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\x{unit:04x}");
                }
            }
        }
    }
    out.push('"');
    out
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// `01,FF` or `01 ff` as `01,ff`.
fn parse_hex_list(s: &str) -> Result<String, String> {
    let bytes: Vec<u8> = s
        .split([',', ' '])
        .filter(|b| !b.is_empty())
        .map(|b| u8::from_str_radix(b, 16).map_err(|_| format!("bad hex byte {b:?}")))
        .collect::<Result<_, _>>()?;
    Ok(hex_bytes(&bytes))
}

fn join(lines: &[String]) -> String {
    let mut out = lines.join("\n");
    out.push('\n');
    out
}
