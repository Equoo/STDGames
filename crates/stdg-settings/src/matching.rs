//! Whether a preset's `match` fits the machine.

use std::cmp::Ordering;

use stdg_core::{HostMatch, SettingsPreset};

use crate::facts::parse_hex;
use crate::{HostFacts, SettingsError};

/// The first preset matching `facts`.
pub fn select<'a>(
    presets: &'a [SettingsPreset],
    facts: &HostFacts,
) -> Result<Option<&'a SettingsPreset>, SettingsError> {
    for preset in presets {
        if matches(&preset.when, facts).map_err(|(field, value)| SettingsError::InvalidMatch {
            preset: preset.name.clone(),
            field,
            value,
        })? {
            return Ok(Some(preset));
        }
    }
    Ok(None)
}

/// Whether every set condition holds; `Err((field, value))` for a bad value.
pub fn matches(m: &HostMatch, facts: &HostFacts) -> Result<bool, (&'static str, String)> {
    let bad = |field: &'static str, value: &str| (field, value.to_string());

    if let Some(glob) = &m.hostname
        && !glob_match(glob, &facts.hostname)
    {
        return Ok(false);
    }
    if let Some(id) = &m.machine_id
        && id.trim() != facts.machine_id
    {
        return Ok(false);
    }

    let vendor = m
        .gpu_vendor
        .as_deref()
        .map(|v| vendor_id(v).ok_or_else(|| bad("gpu_vendor", v)))
        .transpose()?;
    let device = m
        .gpu_device
        .as_deref()
        .map(|d| parse_hex(d).ok_or_else(|| bad("gpu_device", d)))
        .transpose()?;
    if (vendor.is_some() || device.is_some())
        && !facts
            .gpus
            .iter()
            .any(|g| vendor.is_none_or(|v| g.vendor == v) && device.is_none_or(|d| g.device == d))
    {
        return Ok(false);
    }

    let kernel = version(&facts.kernel);
    if let Some(min) = &m.kernel_at_least {
        let min = version(min).ok_or_else(|| bad("kernel_at_least", min))?;
        if kernel
            .as_ref()
            .is_none_or(|k| cmp_versions(k, &min) == Ordering::Less)
        {
            return Ok(false);
        }
    }
    if let Some(max) = &m.kernel_below {
        let max = version(max).ok_or_else(|| bad("kernel_below", max))?;
        if kernel
            .as_ref()
            .is_none_or(|k| cmp_versions(k, &max) != Ordering::Less)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn vendor_id(name: &str) -> Option<u16> {
    match name.to_ascii_lowercase().as_str() {
        "amd" | "ati" => Some(0x1002),
        "intel" => Some(0x8086),
        "nvidia" => Some(0x10de),
        other => parse_hex(other),
    }
}

/// Leading numbers of `5.15.0-204-generic`: `[5, 15, 0]`.
fn version(s: &str) -> Option<Vec<u32>> {
    let nums: Vec<u32> = s
        .split(|c: char| !c.is_ascii_digit())
        .take_while(|p| !p.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    (!nums.is_empty()).then_some(nums)
}

/// Missing trailing parts count as 0: `6.6` == `6.6.0`.
fn cmp_versions(a: &[u32], b: &[u32]) -> Ordering {
    (0..a.len().max(b.len()))
        .map(|i| a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0)))
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

/// `*` matches any run, `?` one char.
pub(crate) fn glob_match(glob: &str, text: &str) -> bool {
    let (g, t): (Vec<char>, Vec<char>) = (glob.chars().collect(), text.chars().collect());
    let (mut gi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match g.get(gi) {
            Some('*') => {
                star = Some((gi, ti));
                gi += 1;
            }
            Some(&c) if c == '?' || c == t[ti] => {
                gi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sg, st)) => {
                    gi = sg + 1;
                    ti = st + 1;
                    star = Some((sg, st + 1));
                }
                None => return false,
            },
        }
    }
    g[gi..].iter().all(|&c| c == '*')
}
