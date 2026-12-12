//! HTTP for the launcher: server URLs ([`ServerUrl`]) under an HTTPS policy
//! ([`HttpPolicy`]), extra root CAs ([`load_ca`]), and the one agent factory
//! ([`http_agent`]) every crate reaching a server uses.
//!
//! Servers are reached over HTTPS only. Plain `http://` is allowed for
//! `localhost`, `127.0.0.1` and `::1`, or anywhere with `STDG_ALLOW_HTTP=1`.
//! Certificates are checked against Mozilla's roots, plus the CAs of
//! `$STDG_SERVER_CA` when set (a LAN server with its own CA).
//!
//! ```
//! use stdg_net::{HttpPolicy, ServerUrl, ServerUrlError};
//!
//! let url = ServerUrl::try_from("https://games.example.org/")?;
//! assert_eq!(url.join("v1/config/index"), "https://games.example.org/v1/config/index");
//! assert!(matches!(
//!     ServerUrl::try_from("http://games.example.org"),
//!     Err(ServerUrlError::Insecure(_))
//! ));
//! assert!(ServerUrl::parse("http://games.example.org", HttpPolicy::AllowHttp).is_ok());
//! assert!(ServerUrl::try_from("http://localhost:3000").is_ok());
//! # Ok::<(), ServerUrlError>(())
//! ```
//!
//! No feature flags.

use std::{
    fmt,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use ureq::{
    Agent,
    tls::{Certificate, PemItem, RootCerts, TlsConfig, TlsProvider},
};

/// `STDG_ALLOW_HTTP=1` allows plain `http://` servers anywhere.
pub const ALLOW_HTTP_ENV: &str = "STDG_ALLOW_HTTP";

/// `STDG_SERVER_CA=/path/root.crt`: PEM certificates trusted on top of
/// Mozilla's roots.
pub const SERVER_CA_ENV: &str = "STDG_SERVER_CA";

/// The longest a connection may take to open.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether plain `http://` servers are allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HttpPolicy {
    /// `https://` only; `http://` for loopback hosts.
    #[default]
    HttpsOnly,
    /// `http://` anywhere.
    AllowHttp,
}

impl HttpPolicy {
    /// The policy a value of `$STDG_ALLOW_HTTP` asks for: `1` allows HTTP.
    pub fn from_value(value: Option<&str>) -> Self {
        if value.is_some_and(|v| v.trim() == "1") {
            Self::AllowHttp
        } else {
            Self::HttpsOnly
        }
    }

    /// The policy of `$STDG_ALLOW_HTTP`.
    pub fn from_env() -> Self {
        Self::from_value(std::env::var(ALLOW_HTTP_ENV).ok().as_deref())
    }
}

/// An `http(s)://` base URL, without a trailing slash, that the HTTPS policy
/// allowed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerUrl(String);

/// Why a server address was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ServerUrlError {
    /// Neither `http://` nor `https://`.
    #[error("{0:?} is not an http:// or https:// URL")]
    Scheme(String),
    /// Nothing after the scheme.
    #[error("{0:?} has no host")]
    NoHost(String),
    /// Whitespace, a query, a fragment or credentials.
    #[error("{0:?} must be a plain base URL (no spaces, `?`, `#` or `@`)")]
    Invalid(String),
    /// Plain `http://` to a host that is not this machine.
    #[error(
        "{0:?} is plain http://: use https://, or set {ALLOW_HTTP_ENV}=1 to allow it \
         (http:// is allowed for localhost only)"
    )]
    Insecure(String),
}

impl ServerUrl {
    /// Parses `value` and applies `policy`.
    ///
    /// # Errors
    ///
    /// When `value` is not a plain `http(s)://` base URL, or is `http://` to
    /// a host other than this machine and `policy` is
    /// [`HttpPolicy::HttpsOnly`].
    pub fn parse(value: &str, policy: HttpPolicy) -> Result<Self, ServerUrlError> {
        let trimmed = value.trim();
        let https = trimmed.starts_with("https://");
        if !https && !trimmed.starts_with("http://") {
            return Err(ServerUrlError::Scheme(value.to_owned()));
        }
        let trimmed = trimmed.trim_end_matches('/');
        let rest = trimmed.split_once("://").map_or("", |(_, rest)| rest);
        if rest.is_empty() || rest.starts_with('/') {
            return Err(ServerUrlError::NoHost(value.to_owned()));
        }
        if trimmed.contains(|c: char| c.is_whitespace() || c == '?' || c == '#')
            || authority(rest).contains('@')
        {
            return Err(ServerUrlError::Invalid(value.to_owned()));
        }
        if !https && policy == HttpPolicy::HttpsOnly && !is_loopback(host(rest)) {
            return Err(ServerUrlError::Insecure(value.to_owned()));
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// The URL, without a trailing slash.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The host, without port or brackets: `games.example.org`, `::1`.
    pub fn host(&self) -> &str {
        host(self.0.split_once("://").map_or("", |(_, rest)| rest))
    }

    /// `path` under this URL; `path` may start with `/` or not. Absolute
    /// `http(s)://` URLs are kept as they are.
    pub fn join(&self, path: &str) -> String {
        if path.starts_with("https://") || path.starts_with("http://") {
            path.to_owned()
        } else {
            format!("{}/{}", self.0, path.trim_start_matches('/'))
        }
    }
}

/// `host:port` of `rest` (what follows `scheme://`).
fn authority(rest: &str) -> &str {
    rest.split('/').next().unwrap_or_default()
}

fn host(rest: &str) -> &str {
    let authority = authority(rest);
    match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    }
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

/// [`ServerUrl::parse`] with [`HttpPolicy::HttpsOnly`].
impl TryFrom<&str> for ServerUrl {
    type Error = ServerUrlError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value, HttpPolicy::HttpsOnly)
    }
}

impl FromStr for ServerUrl {
    type Err = ServerUrlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from(s)
    }
}

impl fmt::Display for ServerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A CA file that could not be used.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum CaError {
    /// The file could not be read.
    #[error("{origin}: cannot read the CA file {}", path.display())]
    Read {
        /// Where the path was set (`$STDG_SERVER_CA`...).
        origin: String,
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: Arc<std::io::Error>,
    },
    /// The file is not valid PEM.
    #[error("{origin}: {} is not valid PEM: {detail}", path.display())]
    Parse {
        /// Where the path was set.
        origin: String,
        /// The file.
        path: PathBuf,
        /// The parser's complaint.
        detail: String,
    },
    /// The file holds no certificate.
    #[error("{origin}: {} holds no PEM certificate", path.display())]
    NoCertificate {
        /// Where the path was set.
        origin: String,
        /// The file.
        path: PathBuf,
    },
}

/// The certificates of the PEM file at `path` (several are fine). `origin`
/// names where the path was set, for the error message.
///
/// # Errors
///
/// When the file cannot be read, is not PEM, or holds no certificate.
pub fn load_ca(path: &Path, origin: &str) -> Result<Vec<Certificate<'static>>, CaError> {
    let bytes = std::fs::read(path).map_err(|source| CaError::Read {
        origin: origin.to_owned(),
        path: path.to_owned(),
        source: Arc::new(source),
    })?;
    let mut certs = Vec::new();
    for item in ureq::tls::parse_pem(&bytes) {
        let item = item.map_err(|e| CaError::Parse {
            origin: origin.to_owned(),
            path: path.to_owned(),
            detail: e.to_string(),
        })?;
        if let PemItem::Certificate(cert) = item {
            certs.push(cert);
        }
    }
    if certs.is_empty() {
        return Err(CaError::NoCertificate {
            origin: origin.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(certs)
}

/// The path in `$STDG_SERVER_CA`, when set and not empty.
pub fn server_ca_path() -> Option<PathBuf> {
    std::env::var_os(SERVER_CA_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The certificates of `$STDG_SERVER_CA` ([`load_ca`]); none when unset.
///
/// # Errors
///
/// When the variable names a file [`load_ca`] refuses.
pub fn server_ca() -> Result<Vec<Certificate<'static>>, CaError> {
    server_ca_path().map_or(Ok(Vec::new()), |path| {
        load_ca(&path, &format!("${SERVER_CA_ENV}"))
    })
}

/// Mozilla's root certificates, then `extra`.
pub fn root_certs(extra: &[Certificate<'static>]) -> Vec<Certificate<'static>> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|der| Certificate::from_der(der.as_ref()))
        .chain(extra.iter().cloned())
        .collect()
}

/// [`root_certs`] as a rustls store, for code using rustls directly.
pub fn root_store(extra: &[Certificate<'static>]) -> rustls::RootCertStore {
    let mut store = rustls::RootCertStore::empty();
    store.add_parsable_certificates(
        root_certs(extra)
            .iter()
            .map(|c| rustls::pki_types::CertificateDer::from(c.der()).into_owned()),
    );
    store
}

/// The TLS crypto: *ring*, which builds without a C toolchain.
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    #[expect(
        deprecated,
        reason = "ring lacks post-quantum key exchange; enough here"
    )]
    rustls::crypto::ring::default_provider()
}

/// A new HTTP agent: rustls ([`crypto_provider`]) trusting [`root_certs`]
/// with `extra_roots`. `timeout` bounds a whole request, the connection takes
/// at most [`CONNECT_TIMEOUT`]. HTTP error statuses are responses, not
/// errors.
pub fn http_agent(timeout: Duration, extra_roots: &[Certificate<'static>]) -> Agent {
    // ureq has no provider of its own. Fails only when one is already
    // installed, which is fine.
    let _ = crypto_provider().install_default();
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(RootCerts::from(root_certs(extra_roots)))
                .build(),
        )
        .timeout_connect(Some(CONNECT_TIMEOUT.min(timeout)))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

#[cfg(test)]
mod tests;
