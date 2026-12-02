//! Reads and sets one key in INI text, keeping everything else as is.

/// `text` with `key` set to `value` in `section` (`None`: before any section).
pub fn set(text: &str, section: Option<&str>, key: &str, value: &str) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();

    let mut current: Option<String> = None;
    // Last non-blank line of the wanted section, where a new key goes.
    let mut section_end: Option<usize> = None;
    let mut in_section = section.is_none();
    let mut top_end = None;

    for (i, line) in lines.iter_mut().enumerate() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            current = Some(name.trim().to_string());
            in_section = section.is_some_and(|s| s.eq_ignore_ascii_case(name.trim()));
            if in_section {
                section_end = Some(i);
            }
            continue;
        }
        if current.is_none() && !trimmed.is_empty() {
            top_end = Some(i);
        }
        if !in_section || trimmed.is_empty() || trimmed.starts_with([';', '#']) {
            continue;
        }
        section_end = Some(i);
        if let Some((k, _)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            let eq = k.len() + 1;
            let spaces = line[eq..].len() - line[eq..].trim_start().len();
            *line = format!("{}{value}", &line[..eq + spaces]);
            return join(&lines, eol);
        }
    }

    let entry = format!("{key}={value}");
    match (section, section_end) {
        (Some(_), Some(i)) => lines.insert(i + 1, entry),
        (Some(name), None) => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{name}]"));
            lines.push(entry);
        }
        (None, _) => lines.insert(top_end.map_or(0, |i| i + 1), entry),
    }
    join(&lines, eol)
}

/// The value of `key` in `section` (`None`: before any section).
pub fn get(text: &str, section: Option<&str>, key: &str) -> Option<String> {
    let mut in_section = section.is_none();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            in_section = section.is_some_and(|s| s.eq_ignore_ascii_case(name.trim()));
            continue;
        }
        if !in_section || trimmed.starts_with([';', '#']) {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn join(lines: &[String], eol: &str) -> String {
    let mut out = lines.join(eol);
    out.push_str(eol);
    out
}
