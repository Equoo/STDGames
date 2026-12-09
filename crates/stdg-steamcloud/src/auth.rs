//! Logging in to Steam as the Steam client does, and keeping the login.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use num_bigint::BigUint;
use serde_json::json;

use crate::Error;
use crate::http::{api, api_get};

/// A kept login: the refresh token a CM logon takes, valid for months.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    /// The account name.
    pub account: String,
    /// The account's `SteamID`.
    pub steamid: u64,
    /// The refresh token.
    pub refresh_token: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("account", &self.account)
            .field("steamid", &self.steamid)
            .finish_non_exhaustive()
    }
}

impl Login {
    /// `$XDG_DATA_HOME/stdgames/steam-cloud/login.json`.
    pub fn default_path() -> Option<PathBuf> {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
        Some(data.join("stdgames/steam-cloud/login.json"))
    }

    /// The login kept at `path`, if any.
    pub fn load(path: &Path) -> Result<Option<Self>, Error> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let v: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| Error::Protocol(format!("{}: {e}", path.display())))?;
        let field = |k: &str| v[k].as_str().map(str::to_string);
        match (field("account"), field("steamid"), field("refresh_token")) {
            (Some(account), Some(steamid), Some(refresh_token)) => Ok(Some(Self {
                account,
                steamid: steamid
                    .parse()
                    .map_err(|_| Error::Protocol(format!("{}: bad steamid", path.display())))?,
                refresh_token,
            })),
            _ => Err(Error::Protocol(format!(
                "{}: not a Steam login",
                path.display()
            ))),
        }
    }

    /// Writes the login to `path`, readable by this user only.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        let text = json!({
            "account": self.account,
            "steamid": self.steamid.to_string(),
            "refresh_token": self.refresh_token,
        });
        f.write_all(text.to_string().as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// How Steam wants a new login confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    /// Nothing more.
    None,
    /// A code from the mobile app; approving on the phone works too when `or_approve`.
    DeviceCode {
        /// The phone can approve instead.
        or_approve: bool,
    },
    /// A code sent by email.
    EmailCode,
    /// Approve on the phone or by email; no code.
    Approve,
}

/// A login waiting for its Steam Guard confirmation.
#[derive(Debug)]
pub struct PendingLogin {
    client_id: String,
    request_id: String,
    steamid: String,
    interval: Duration,
    /// What Steam asks for.
    pub guard: Guard,
}

/// Starts a login with an account name and password.
pub fn begin_login(account: &str, password: &str) -> Result<PendingLogin, Error> {
    let key = api_get(
        "IAuthenticationService/GetPasswordRSAPublicKey",
        &format!("account_name={}", escape(account)),
    )?;
    let (Some(modulus), Some(exponent), Some(timestamp)) = (
        key["publickey_mod"].as_str(),
        key["publickey_exp"].as_str(),
        key["timestamp"].as_str(),
    ) else {
        return Err(Error::Logon(
            "Steam gave no key for this account".to_string(),
        ));
    };
    let encrypted = encrypt(password.as_bytes(), modulus, exponent)?;
    let session = api(
        "IAuthenticationService/BeginAuthSessionViaCredentials",
        &json!({
            "account_name": account,
            "encrypted_password": encrypted,
            "encryption_timestamp": timestamp,
            "remember_login": true,
            "persistence": 1,
            "website_id": "Client",
            "device_details": { "device_friendly_name": "stdgames", "platform_type": 1 },
        }),
    )?;
    let text = |k: &str| match &session[k] {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let kinds: Vec<u64> = session["allowed_confirmations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["confirmation_type"].as_u64())
        .collect();
    let guard = if kinds.contains(&3) {
        Guard::DeviceCode {
            or_approve: kinds.contains(&4),
        }
    } else if kinds.contains(&2) {
        Guard::EmailCode
    } else if kinds.contains(&4) || kinds.contains(&5) {
        Guard::Approve
    } else {
        Guard::None
    };
    Ok(PendingLogin {
        client_id: text("client_id"),
        request_id: text("request_id"),
        steamid: text("steamid"),
        interval: Duration::from_secs_f64(session["interval"].as_f64().unwrap_or(5.0).max(1.0)),
        guard,
    })
}

impl PendingLogin {
    /// Sends the Steam Guard code.
    pub fn submit_code(&self, code: &str) -> Result<(), Error> {
        let code_type = if self.guard == Guard::EmailCode { 2 } else { 3 };
        api(
            "IAuthenticationService/UpdateAuthSessionWithSteamGuardCode",
            &json!({
                "client_id": self.client_id,
                "steamid": self.steamid,
                "code": code,
                "code_type": code_type,
            }),
        )
        .map(drop)
    }

    /// Waits up to `timeout` for the login to be confirmed.
    pub fn wait(self, timeout: Duration) -> Result<Login, Error> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if let Some(login) = self.poll()? {
                return Ok(login);
            }
            std::thread::sleep(self.interval);
        }
        Err(Error::Logon(
            "the login was not confirmed in time".to_string(),
        ))
    }

    /// Asks Steam once whether the login is confirmed yet.
    ///
    /// [`PendingLogin::wait`] polls this every [`PendingLogin::interval`].
    pub fn poll(&self) -> Result<Option<Login>, Error> {
        let status = api(
            "IAuthenticationService/PollAuthSessionStatus",
            &json!({ "client_id": self.client_id, "request_id": self.request_id }),
        )?;
        let Some(refresh_token) = status["refresh_token"].as_str() else {
            return Ok(None);
        };
        Ok(Some(Login {
            account: status["account_name"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            steamid: self
                .steamid
                .parse()
                .map_err(|_| Error::Logon("Steam gave no SteamID".to_string()))?,
            refresh_token: refresh_token.to_string(),
        }))
    }

    /// How often Steam wants [`PendingLogin::poll`] called.
    pub fn interval(&self) -> Duration {
        self.interval
    }
}

/// `msg` encrypted with RSA PKCS#1 v1.5, as base64.
fn encrypt(msg: &[u8], modulus_hex: &str, exponent_hex: &str) -> Result<String, Error> {
    let bad = || Error::Logon("Steam gave a bad RSA key".to_string());
    let n = BigUint::parse_bytes(modulus_hex.as_bytes(), 16).ok_or_else(bad)?;
    let e = BigUint::parse_bytes(exponent_hex.as_bytes(), 16).ok_or_else(bad)?;
    let size = usize::try_from(n.bits().div_ceil(8)).map_err(|_| bad())?;
    if msg.len() + 11 > size {
        return Err(Error::Logon("password too long".to_string()));
    }
    let mut block = vec![0u8, 2];
    while block.len() < size - msg.len() - 1 {
        let [b] = crate::random::<1>()?;
        if b != 0 {
            block.push(b);
        }
    }
    block.push(0);
    block.extend_from_slice(msg);
    let c = BigUint::from_bytes_be(&block).modpow(&e, &n).to_bytes_be();
    let mut out = vec![0u8; size - c.len()];
    out.extend_from_slice(&c);
    Ok(crate::base64(&out))
}

fn escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsa_pkcs1_round_trips_with_a_small_key() {
        // p = 2^127 - 1 and q = 2^89 - 1 are primes; d is e^-1 mod (p-1)(q-1).
        let prime_p = (BigUint::from(1u8) << 127u32) - 1u8;
        let prime_q = (BigUint::from(1u8) << 89u32) - 1u8;
        let modulus = &prime_p * &prime_q;
        let phi = (&prime_p - 1u8) * (&prime_q - 1u8);
        let private = BigUint::from(65_537u32).modinv(&phi).expect("inverse");
        let out = encrypt(b"hunter2", &modulus.to_str_radix(16), "10001").expect("encrypt");
        let cipher = BigUint::from_bytes_be(&crate::unbase64(&out));
        let m = cipher.modpow(&private, &modulus).to_bytes_be();
        // Leading 0 is dropped by to_bytes_be: 02, padding, 00, message.
        assert_eq!(m[0], 2);
        assert!(m.ends_with(b"\0hunter2"));
        assert!(!m[1..m.len() - 8].contains(&0));
    }

    #[test]
    fn logins_are_kept_private_and_read_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a/login.json");
        let login = Login {
            account: "me".to_string(),
            steamid: 76_561_198_000_000_001,
            refresh_token: "secret".to_string(),
        };
        login.save(&path).expect("save");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(Login::load(&path).expect("load"), Some(login.clone()));
        assert!(!format!("{login:?}").contains("secret"));
        assert_eq!(Login::load(&dir.path().join("none")).expect("load"), None);
        assert_eq!(escape("a b+c"), "a%20b%2Bc");
    }
}
