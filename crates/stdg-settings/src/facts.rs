//! What the machine is: read from `/etc`, `/proc` and `/sys`.

use std::path::Path;

/// One GPU's PCI ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gpu {
    /// PCI vendor id, e.g. `0x1002` for AMD.
    pub vendor: u16,
    /// PCI device id.
    pub device: u16,
}

/// The machine facts presets match on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostFacts {
    /// `/etc/hostname`, else the kernel's.
    pub hostname: String,
    /// `/etc/machine-id`.
    pub machine_id: String,
    /// Kernel release, e.g. `5.15.0-204-generic`.
    pub kernel: String,
    /// Every GPU with a DRM card.
    pub gpus: Vec<Gpu>,
}

impl HostFacts {
    /// Reads the facts of this machine; missing ones are left empty.
    pub fn detect() -> Self {
        let read = |path: &str| {
            std::fs::read_to_string(path)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        Self {
            hostname: Some(read("/etc/hostname"))
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| read("/proc/sys/kernel/hostname")),
            machine_id: read("/etc/machine-id"),
            kernel: read("/proc/sys/kernel/osrelease"),
            gpus: gpus_in(Path::new("/sys/class/drm")),
        }
    }
}

/// GPUs of the `cardN` entries under `drm`, deduplicated.
pub(crate) fn gpus_in(drm: &Path) -> Vec<Gpu> {
    let Ok(entries) = std::fs::read_dir(drm) else {
        return Vec::new();
    };
    let mut cards: Vec<_> = entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("card"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|e| e.path().join("device"))
        .collect();
    cards.sort();
    let mut gpus = Vec::new();
    for dev in cards {
        let id = |file: &str| {
            std::fs::read_to_string(dev.join(file))
                .ok()
                .and_then(|s| parse_hex(s.trim()))
        };
        if let (Some(vendor), Some(device)) = (id("vendor"), id("device")) {
            let gpu = Gpu { vendor, device };
            if !gpus.contains(&gpu) {
                gpus.push(gpu);
            }
        }
    }
    gpus
}

/// `0x1002` or `1002`.
pub(crate) fn parse_hex(s: &str) -> Option<u16> {
    let digits = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u16::from_str_radix(digits, 16).ok()
}
