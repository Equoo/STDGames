//! Remote storages mounted with sshfs, so games run from a server's disk
//! without being installed (e.g. the serverfs container).
//!
//! With a setuid-root `fusermount3`, the mount is made on the host before the
//! launch and kept for the next one. Without one, FUSE can only be mounted
//! inside a user namespace: the mount is then made in the game's own
//! namespace, in front of Conty, and goes away with the game.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// sshfs names looked up on `PATH` when `sshfs_path` is unset or missing.
const SSHFS_BINARY_NAMES: [&str; 1] = ["sshfs"];

/// One remote dir to mount read-only at `mountpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMount {
    /// The storage's name, for messages.
    pub storage: String,
    /// Where it is mounted.
    pub mountpoint: PathBuf,
    /// `user@host:path`.
    pub source: String,
    /// SSH port.
    pub port: u16,
    /// Private key, for a server asking for one (Gamefs does not); `None`
    /// leaves it to ssh.
    pub identity: Option<PathBuf>,
    /// ssh's known hosts. Given explicitly: inside a user namespace ssh runs
    /// as root and would look under `/root`.
    pub known_hosts: Option<PathBuf>,
}

impl RemoteMount {
    /// sshfs's arguments: read-only, reconnecting, never prompting (there is
    /// no terminal), trusting a server on first use like `ssh` does.
    pub fn sshfs_args(&self) -> Vec<OsString> {
        let mut options = vec![
            "ro".to_string(),
            "reconnect".to_string(),
            "ServerAliveInterval=15".to_string(),
            "ServerAliveCountMax=3".to_string(),
            "BatchMode=yes".to_string(),
            "StrictHostKeyChecking=accept-new".to_string(),
        ];
        if let Some(identity) = &self.identity {
            options.push(format!("IdentityFile={}", identity.display()));
            options.push("IdentitiesOnly=yes".to_string());
        }
        if let Some(known_hosts) = &self.known_hosts {
            options.push(format!("UserKnownHostsFile={}", known_hosts.display()));
        }
        vec![
            "-p".into(),
            self.port.to_string().into(),
            "-o".into(),
            options.join(",").into(),
            self.source.clone().into(),
            self.mountpoint.clone().into_os_string(),
        ]
    }

    /// Whether something is mounted at `mountpoint` in this namespace.
    pub fn is_mounted(&self) -> bool {
        std::fs::read_to_string("/proc/self/mountinfo").is_ok_and(|info| {
            info.lines()
                .filter_map(|line| line.split(' ').nth(4))
                .any(|point| Path::new(&unescape_mountinfo(point)) == self.mountpoint)
        })
    }

    /// Mounts on the host, unless already mounted. sshfs returns once the
    /// mount is up, or with an error.
    ///
    /// # Errors
    ///
    /// sshfs could not run, or failed (server down, IP address not allowed, ...).
    pub fn mount_on_host(&self, sshfs: &Path) -> Result<(), String> {
        if self.is_mounted() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.mountpoint)
            .map_err(|e| format!("could not create {}: {e}", self.mountpoint.display()))?;
        let output = Command::new(sshfs)
            .args(self.sshfs_args())
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("could not run {}: {e}", sshfs.display()))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(self.failure(&String::from_utf8_lossy(&output.stderr)))
        }
    }

    fn failure(&self, stderr: &str) -> String {
        format!("{}: {} ({})", self.headline(), stderr.trim(), self.hint())
    }

    fn headline(&self) -> String {
        format!(
            "could not mount storage `{}` ({} port {})",
            self.storage, self.source, self.port
        )
    }

    /// sshfs hides ssh's own error behind "Connection reset by peer": the
    /// usual causes, and the fix for a server whose host key changed.
    fn hint(&self) -> String {
        let host = self
            .source
            .split_once(':')
            .map_or(self.source.as_str(), |(login, _)| login);
        let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
        let entry = if self.port == 22 {
            host.to_string()
        } else {
            format!("[{host}]:{}", self.port)
        };
        format!(
            "server down, this machine's IP address not allowed there, or a server reinstalled with a new host key: \
             check with ssh, and forget the old key with `ssh-keygen -R '{entry}'`"
        )
    }
}

/// `sshfs_path` when it is a file, else sshfs on `PATH`.
pub fn resolve_sshfs(sshfs_path: Option<&Path>) -> Option<PathBuf> {
    sshfs_path
        .filter(|p| p.is_file())
        .map(Path::to_path_buf)
        .or_else(|| {
            SSHFS_BINARY_NAMES
                .iter()
                .find_map(|name| crate::find_on_path(name))
        })
}

/// The `sh -c` script that mounts each storage, runs `"$@"`, then unmounts:
/// run inside the game's user namespace, where the mounts live.
pub(crate) fn namespace_script(sshfs: &Path, mounts: &[RemoteMount]) -> String {
    use std::fmt::Write as _;
    let mut script = String::new();
    for mount in mounts {
        let mut words = vec![quote(&sshfs.to_string_lossy())];
        words.extend(
            mount
                .sshfs_args()
                .iter()
                .map(|a| quote(&a.to_string_lossy())),
        );
        let _ = writeln!(
            script,
            "{} || {{ echo {} >&2; exit 1; }}",
            words.join(" "),
            quote(&format!(
                "stdgames: {} ({})",
                mount.headline(),
                mount.hint()
            ))
        );
    }
    script.push_str("\"$@\"\nstatus=$?\n");
    for mount in mounts.iter().rev() {
        let _ = writeln!(
            script,
            "umount {} 2>/dev/null",
            quote(&mount.mountpoint.to_string_lossy())
        );
    }
    script.push_str("exit $status\n");
    script
}

/// Single-quoted for `sh`.
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// `/proc/self/mountinfo` escapes space, tab, newline and backslash as octal.
fn unescape_mountinfo(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let code: String = chars.by_ref().take(3).collect();
            if let Ok(byte) = u8::from_str_radix(&code, 8) {
                out.push(char::from(byte));
            } else {
                out.push('\\');
                out.push_str(&code);
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount() -> RemoteMount {
        RemoteMount {
            storage: "remote".into(),
            mountpoint: PathBuf::from("/tmp/stdg mnt/remote"),
            source: "std@games.lan:".into(),
            port: 2222,
            identity: Some(PathBuf::from("/home/u/.ssh/id_ed25519")),
            known_hosts: Some(PathBuf::from("/home/u/.ssh/known_hosts")),
        }
    }

    #[test]
    fn sshfs_mounts_read_only_without_prompting() {
        let args: Vec<String> = mount()
            .sshfs_args()
            .into_iter()
            .map(|a| a.into_string().expect("utf-8"))
            .collect();
        assert_eq!(args[..2], ["-p", "2222"]);
        assert_eq!(args[2], "-o");
        let options: Vec<&str> = args[3].split(',').collect();
        for wanted in [
            "ro",
            "reconnect",
            "BatchMode=yes",
            "IdentityFile=/home/u/.ssh/id_ed25519",
            "IdentitiesOnly=yes",
            "UserKnownHostsFile=/home/u/.ssh/known_hosts",
        ] {
            assert!(
                options.contains(&wanted),
                "{wanted} missing from {options:?}"
            );
        }
        assert_eq!(args[4..], ["std@games.lan:", "/tmp/stdg mnt/remote"]);
    }

    #[test]
    fn the_namespace_script_mounts_runs_and_unmounts() {
        let script = namespace_script(Path::new("/opt/sshfs"), &[mount()]);
        let lines: Vec<&str> = script.lines().collect();
        assert!(
            lines[0].starts_with("'/opt/sshfs' '-p' '2222' '-o' 'ro,"),
            "{script}"
        );
        assert!(
            lines[0].contains("'/tmp/stdg mnt/remote' || { echo"),
            "{script}"
        );
        assert_eq!(
            lines[1..],
            [
                "\"$@\"",
                "status=$?",
                "umount '/tmp/stdg mnt/remote' 2>/dev/null",
                "exit $status",
            ]
        );
    }

    #[test]
    fn the_hint_names_the_known_hosts_entry() {
        assert!(mount().hint().contains("ssh-keygen -R '[games.lan]:2222'"));
        let on_22 = RemoteMount {
            port: 22,
            source: "games.lan:/srv".into(),
            ..mount()
        };
        assert!(on_22.hint().contains("ssh-keygen -R 'games.lan'"));
    }

    #[test]
    fn quoting_survives_single_quotes() {
        assert_eq!(quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn mountinfo_paths_are_unescaped() {
        assert_eq!(unescape_mountinfo(r"/tmp/stdg\040mnt"), "/tmp/stdg mnt");
        assert_eq!(unescape_mountinfo("/plain"), "/plain");
    }
}
