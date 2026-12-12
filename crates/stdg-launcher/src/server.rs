//! The `STDGames` server: its address, the HTTP agent used to reach it, and
//! the game metadata it serves ([`fetch_metadata`], cached on disk).
//!
//! The address comes from `$STDG_SERVER`, else from `STDG_SERVER_URL` at
//! build time; with neither, the launcher is local only. `STDG_SERVER=`
//! (empty) forces local only over a build default.
//!
//! ```
//! use stdg_launcher::server::{self, Source};
//!
//! let address = server::resolve(Some("https://games.example.org/"), None)?;
//! assert_eq!(
//!     address.map(|a| (a.url.to_string(), a.source)),
//!     Some(("https://games.example.org".to_owned(), Source::Env)),
//! );
//! # Ok::<(), server::AddressError>(())
//! ```

use std::{fmt, str::FromStr, sync::OnceLock, time::Duration};

mod remote_metadata;

pub use remote_metadata::{
    Lang, MetadataCache, MetadataClient, MetadataError, MetadataKey, MetadataServer,
    RemoteMetadata, RemoteMovie, UNKNOWN_TTL, fetch_metadata,
};

use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

/// Runtime override of the address, read at startup.
pub const SERVER_ENV: &str = "STDG_SERVER";

/// Build-time default: `STDG_SERVER_URL=https://… cargo build --release`.
pub const BUILD_DEFAULT: Option<&str> = option_env!("STDG_SERVER_URL");

/// Timeout of a whole request to the server.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// An `http(s)://` base URL, without a trailing slash.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerUrl(String);

/// Why a server address was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServerUrlError {
    /// Neither `http://` nor `https://`.
    #[error("{0:?} is not an http:// or https:// URL")]
    Scheme(String),
    /// Nothing after the scheme.
    #[error("{0:?} has no host")]
    NoHost(String),
    /// Whitespace, a query or a fragment.
    #[error("{0:?} must be a plain base URL (no spaces, `?` or `#`)")]
    Invalid(String),
}

impl ServerUrl {
    /// The URL, without a trailing slash.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `path` under this URL; `path` may start with `/` or not. Absolute
    /// `http(s)://` URLs are kept as they are.
    pub fn join(&self, path: &str) -> String {
        if has_http_scheme(path) {
            path.to_owned()
        } else {
            format!("{}/{}", self.0, path.trim_start_matches('/'))
        }
    }
}

fn has_http_scheme(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

impl TryFrom<&str> for ServerUrl {
    type Error = ServerUrlError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        if !has_http_scheme(trimmed) {
            return Err(ServerUrlError::Scheme(value.to_owned()));
        }
        let trimmed = trimmed.trim_end_matches('/');
        let rest = trimmed.split_once("://").map_or("", |(_, rest)| rest);
        if rest.is_empty() || rest.starts_with('/') {
            return Err(ServerUrlError::NoHost(value.to_owned()));
        }
        if trimmed.contains(|c: char| c.is_whitespace() || c == '?' || c == '#') {
            return Err(ServerUrlError::Invalid(value.to_owned()));
        }
        Ok(Self(trimmed.to_owned()))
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

/// Where the server address came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// `$STDG_SERVER`.
    Env,
    /// `STDG_SERVER_URL` at build time.
    Build,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Env => "$STDG_SERVER",
            Self::Build => "build default (STDG_SERVER_URL)",
        })
    }
}

/// The server in use, and where its address came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// The base URL.
    pub url: ServerUrl,
    /// Where it was set.
    pub source: Source,
}

/// A server address that could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    /// `$STDG_SERVER` is not valid UTF-8.
    #[error("${SERVER_ENV} is not valid UTF-8")]
    NotUnicode,
    /// The address is not a valid URL.
    #[error("bad server address from {source}")]
    Url {
        /// Where it was set.
        source: Source,
        /// Why it was refused.
        #[source]
        error: ServerUrlError,
    },
}

/// The address from `env` (`$STDG_SERVER`), then `build` (the build
/// default). An empty `env` means local only, whatever `build` says.
pub fn resolve(env: Option<&str>, build: Option<&str>) -> Result<Option<Address>, AddressError> {
    let (value, source) = match (env, build) {
        (Some(env), _) => (env, Source::Env),
        (None, Some(build)) => (build, Source::Build),
        (None, None) => return Ok(None),
    };
    if value.trim().is_empty() {
        return Ok(None);
    }
    ServerUrl::try_from(value)
        .map(|url| Some(Address { url, source }))
        .map_err(|error| AddressError::Url { source, error })
}

/// The address in use: [`resolve`] on `$STDG_SERVER` and [`BUILD_DEFAULT`].
/// `None` means local only.
pub fn address() -> Result<Option<Address>, AddressError> {
    let env = match std::env::var(SERVER_ENV) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => return Err(AddressError::NotUnicode),
    };
    resolve(env.as_deref(), BUILD_DEFAULT)
}

/// A new HTTP agent with the launcher's TLS setup: rustls (ring) and the
/// webpki roots. `timeout` bounds a whole request, the connection takes at
/// most 10 s. HTTP error statuses are responses, not errors.
pub fn http_agent(timeout: Duration) -> Agent {
    // TODO(phase 4): add `$STDG_SERVER_CA` to the root store here
    // (`RootCerts::new_with_certs` on top of the webpki roots).
    let roots = RootCerts::WebPki;

    #[expect(
        deprecated,
        reason = "ring lacks post-quantum key exchange; enough here"
    )]
    let provider = rustls::crypto::ring::default_provider();
    // Fails only when a provider is already installed, which is fine.
    let _ = provider.install_default();
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(roots)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(10).min(timeout)))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// The shared agent for calls to the server, with [`TIMEOUT`].
pub fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| http_agent(TIMEOUT))
}

/// Asks the server's `/healthz`.
///
/// # Errors
///
/// When the server cannot be reached or does not answer `ok`.
pub fn ping(server: &ServerUrl) -> anyhow::Result<()> {
    let url = server.join("healthz");
    let mut response = agent()
        .get(&url)
        .call()
        .map_err(|e| anyhow::anyhow!("GET {url}: {e}"))?;
    let status = response.status().as_u16();
    anyhow::ensure!(status == 200, "GET {url}: HTTP {status}");
    let body = response
        .body_mut()
        .with_config()
        .limit(1024)
        .read_to_string()
        .map_err(|e| anyhow::anyhow!("GET {url}: {e}"))?;
    anyhow::ensure!(body.trim() == "ok", "GET {url}: unexpected answer {body:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Result<ServerUrl, ServerUrlError> {
        ServerUrl::try_from(s)
    }

    #[test]
    fn urls_need_an_http_scheme_and_a_host() {
        assert_eq!(url("https://h/").unwrap().as_str(), "https://h");
        assert_eq!(
            url(" http://h:3000/base// ").unwrap().as_str(),
            "http://h:3000/base"
        );
        assert!(matches!(url("ftp://h"), Err(ServerUrlError::Scheme(_))));
        assert!(matches!(url("h:3000"), Err(ServerUrlError::Scheme(_))));
        assert!(matches!(url("HTTPS://h"), Err(ServerUrlError::Scheme(_))));
        assert!(matches!(url("https://"), Err(ServerUrlError::NoHost(_))));
        assert!(matches!(url("https:///x"), Err(ServerUrlError::NoHost(_))));
        assert!(matches!(
            url("https://h?x=1"),
            Err(ServerUrlError::Invalid(_))
        ));
        assert!(matches!(
            url("https://a b"),
            Err(ServerUrlError::Invalid(_))
        ));
        assert_eq!("https://h".parse::<ServerUrl>(), url("https://h"));
    }

    #[test]
    fn joins_paths_with_one_slash_and_keeps_absolute_urls() {
        let base = url("https://h/stdg/").unwrap();
        assert_eq!(base.join("/cdn/a.jpg"), "https://h/stdg/cdn/a.jpg");
        assert_eq!(base.join("healthz"), "https://h/stdg/healthz");
        assert_eq!(base.join("https://o/x.jpg"), "https://o/x.jpg");
    }

    #[test]
    fn env_wins_over_the_build_default() {
        let a = resolve(Some("https://env"), Some("https://build")).unwrap();
        assert_eq!(
            a,
            Some(Address {
                url: url("https://env").unwrap(),
                source: Source::Env
            })
        );
        let a = resolve(None, Some("https://build")).unwrap().unwrap();
        assert_eq!((a.url.as_str(), a.source), ("https://build", Source::Build));
        assert_eq!(resolve(None, None), Ok(None));
    }

    #[test]
    fn an_empty_env_forces_local_only() {
        assert_eq!(resolve(Some(""), Some("https://build")), Ok(None));
        assert_eq!(resolve(Some("  "), None), Ok(None));
        assert_eq!(resolve(None, Some("")), Ok(None));
    }

    #[test]
    fn a_bad_address_says_where_it_came_from() {
        assert!(matches!(
            resolve(Some("nope"), None),
            Err(AddressError::Url {
                source: Source::Env,
                ..
            })
        ));
        assert!(matches!(
            resolve(None, Some("nope")),
            Err(AddressError::Url {
                source: Source::Build,
                ..
            })
        ));
    }
}
