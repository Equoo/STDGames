//! Reads and sets values in Wine's `user.reg` / `system.reg` text, keeping everything else.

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

/// The data of `name` under `key`, in `.reg` syntax, continuation lines joined.
pub fn get(text: &str, key: &str, name: &str) -> Option<String> {
    let mut lines = text.lines();
    lines.find(|l| section_key(l).is_some_and(|k| k.eq_ignore_ascii_case(key)))?;
    let mut lines = lines.take_while(|l| !l.starts_with('['));
    while let Some(line) = lines.next() {
        let Some((found, data)) = entry(line) else {
            continue;
        };
        if !found.eq_ignore_ascii_case(name) {
            continue;
        }
        let mut data = data.to_string();
        while data.ends_with('\\') {
            data.pop();
            data.push_str(lines.next().unwrap_or_default().trim_start());
        }
        return Some(data);
    }
    None
}

/// `setting` with its value replaced by `data`, kept in the same field when it fits.
pub fn typed(setting: &RegistrySetting, data: &str) -> RegistrySetting {
    let mut out = RegistrySetting {
        key: setting.key.clone(),
        name: setting.name.clone(),
        ..RegistrySetting::default()
    };
    let bytes = data.strip_prefix("hex:").and_then(|h| unhex(h).ok());
    if setting.dword.is_some()
        && let Some(v) = data
            .strip_prefix("dword:")
            .and_then(|h| u32::from_str_radix(h, 16).ok())
    {
        out.dword = Some(v);
    } else if setting.qword.is_some()
        && let Some(Ok(b)) = data.strip_prefix("hex(b):").map(unhex)
        && let Ok(b) = <[u8; 8]>::try_from(b)
        && i64::try_from(u64::from_le_bytes(b)).is_ok()
    {
        out.qword = Some(u64::from_le_bytes(b));
    } else if setting.string.is_some()
        && let Some(v) = unquote(data)
    {
        out.string = Some(v);
    } else if setting.cstring.is_some()
        && let Some(v) = bytes
            .as_deref()
            .and_then(|b| b.strip_suffix(&[0]))
            .and_then(|b| String::from_utf8(b.to_vec()).ok())
    {
        out.cstring = Some(v);
    } else if setting.hex.is_some()
        && let Some(b) = &bytes
    {
        out.hex = Some(hex_bytes(b));
    } else {
        out.raw = Some(data.to_string());
    }
    out
}

/// The text of a quoted `.reg` string.
fn unquote(data: &str) -> Option<String> {
    let mut chars = data
        .strip_prefix('"')?
        .strip_suffix('"')?
        .chars()
        .peekable();
    let mut units: Vec<u16> = Vec::new();
    while let Some(c) = chars.next() {
        let c = if c == '\\' {
            match chars.next()? {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '0' => '\0',
                'x' => {
                    let mut hex = String::new();
                    while hex.len() < 4 && chars.peek().is_some_and(char::is_ascii_hexdigit) {
                        hex.extend(chars.next());
                    }
                    units.push(u16::from_str_radix(&hex, 16).ok()?);
                    continue;
                }
                other => other,
            }
        } else {
            c
        };
        units.extend(c.encode_utf16(&mut [0; 2]).iter());
    }
    String::from_utf16(&units).ok()
}

fn unhex(list: &str) -> Result<Vec<u8>, String> {
    list.split([',', ' '])
        .filter(|b| !b.is_empty())
        .map(|b| u8::from_str_radix(b, 16).map_err(|_| format!("bad hex byte {b:?}")))
        .collect()
}

/// The key of a `[Software\\X] 123` header, unescaped.
fn section_key(line: &str) -> Option<String> {
    let inner = line.strip_prefix('[')?;
    let close = inner.rfind(']')?;
    Some(inner[..close].replace("\\\\", "\\"))
}

/// The name of a `"name"=...` or `@=...` line, unescaped.
fn entry_name(line: &str) -> Option<String> {
    entry(line).map(|(name, _)| name)
}

/// The unescaped name and the data of a value line.
fn entry(line: &str) -> Option<(String, &str)> {
    if let Some(data) = line.strip_prefix("@=") {
        return Some(("@".to_string(), data));
    }
    let mut chars = line.strip_prefix('"')?.chars();
    let mut name = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.push(chars.next()?),
            '"' => return chars.as_str().strip_prefix('=').map(|data| (name, data)),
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
    Ok(hex_bytes(&unhex(s)?))
}

fn join(lines: &[String]) -> String {
    let mut out = lines.join("\n");
    out.push('\n');
    out
}
