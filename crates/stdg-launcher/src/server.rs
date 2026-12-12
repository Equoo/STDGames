//! The `STDGames` server: its address, the HTTP agent used to reach it, the
//! configs it serves ([`sync_configs`], copied into a local cache) and its
//! game metadata ([`fetch_metadata`], cached on disk).
//!
//! The address comes from `$STDG_SERVER`, else from `STDG_SERVER_URL` at
//! build time; with neither, the launcher is local only. `STDG_SERVER=`
//! (empty) forces local only over a build default. It must be `https://`
//! (see [`HttpPolicy`]); `$STDG_SERVER_CA` adds a CA to trust.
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

use std::{fmt, sync::OnceLock, time::Duration};

mod config_sync;
mod remote_metadata;

pub use config_sync::{
    CONFIG_ROOTS, ConfigCache, IndexPath, IndexPathError, SyncError, SyncReport, sync_configs,
    sync_configs_into,
};
pub use remote_metadata::{
    Lang, MetadataCache, MetadataClient, MetadataError, MetadataKey, MetadataServer,
    RemoteMetadata, RemoteMovie, UNKNOWN_TTL, fetch_metadata,
};
pub use stdg_net::{ALLOW_HTTP_ENV, CaError, HttpPolicy, SERVER_CA_ENV, ServerUrl, ServerUrlError};

use ureq::Agent;

/// Runtime override of the address, read at startup.
pub const SERVER_ENV: &str = "STDG_SERVER";

/// Build-time default: `STDG_SERVER_URL=https://… cargo build --release`.
pub const BUILD_DEFAULT: Option<&str> = option_env!("STDG_SERVER_URL");

/// `STDG_NO_SYNC=1` skips the config sync a command makes at startup (the
/// launcher UI sets it for the `stdgames` it runs, having synced already).
pub const NO_SYNC_ENV: &str = "STDG_NO_SYNC";

/// Timeout of a whole request to the server.
pub const TIMEOUT: Duration = Duration::from_secs(10);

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
/// default), `https://` only (`http://` for this machine). An empty `env`
/// means local only, whatever `build` says.
pub fn resolve(env: Option<&str>, build: Option<&str>) -> Result<Option<Address>, AddressError> {
    resolve_with(env, build, HttpPolicy::HttpsOnly)
}

/// [`resolve`] under `policy`.
pub fn resolve_with(
    env: Option<&str>,
    build: Option<&str>,
    policy: HttpPolicy,
) -> Result<Option<Address>, AddressError> {
    let (value, source) = match (env, build) {
        (Some(env), _) => (env, Source::Env),
        (None, Some(build)) => (build, Source::Build),
        (None, None) => return Ok(None),
    };
    if value.trim().is_empty() {
        return Ok(None);
    }
    ServerUrl::parse(value, policy)
        .map(|url| Some(Address { url, source }))
        .map_err(|error| AddressError::Url { source, error })
}

/// The address in use: [`resolve_with`] on `$STDG_SERVER` and
/// [`BUILD_DEFAULT`], under `$STDG_ALLOW_HTTP` ([`HttpPolicy::from_env`]).
/// `None` means local only.
pub fn address() -> Result<Option<Address>, AddressError> {
    let env = match std::env::var(SERVER_ENV) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => return Err(AddressError::NotUnicode),
    };
    resolve_with(env.as_deref(), BUILD_DEFAULT, HttpPolicy::from_env())
}

/// A new HTTP agent for the server and what it points to (images, the game
/// server): [`stdg_net::http_agent`] trusting `$STDG_SERVER_CA` too.
///
/// # Errors
///
/// When `$STDG_SERVER_CA` names a file that is missing or not PEM.
pub fn http_agent(timeout: Duration) -> Result<Agent, CaError> {
    Ok(stdg_net::http_agent(timeout, &stdg_net::server_ca()?))
}

/// The shared agent for calls to the server, with [`TIMEOUT`].
///
/// # Errors
///
/// As [`http_agent`]; tried again on the next call.
pub fn agent() -> Result<&'static Agent, CaError> {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    if let Some(agent) = AGENT.get() {
        return Ok(agent);
    }
    let agent = http_agent(TIMEOUT)?;
    Ok(AGENT.get_or_init(|| agent))
}

/// Asks the server's `/healthz`.
///
/// # Errors
///
/// When the server cannot be reached or does not answer `ok`.
pub fn ping(server: &ServerUrl) -> anyhow::Result<()> {
    let url = server.join("healthz");
    let mut response = agent()?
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

    fn url(s: &str) -> ServerUrl {
        ServerUrl::try_from(s).unwrap()
    }

    #[test]
    fn env_wins_over_the_build_default() {
        let a = resolve(Some("https://env"), Some("https://build")).unwrap();
        assert_eq!(
            a,
            Some(Address {
                url: url("https://env"),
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
    fn plain_http_needs_the_policy_unless_local() {
        assert!(matches!(
            resolve(Some("http://example.org"), None),
            Err(AddressError::Url {
                error: ServerUrlError::Insecure(_),
                ..
            })
        ));
        assert!(resolve(Some("http://127.0.0.1:3999"), None).is_ok());
        let allowed = resolve_with(Some("http://example.org"), None, HttpPolicy::AllowHttp);
        assert_eq!(
            allowed.unwrap().map(|a| a.url),
            Some(ServerUrl::parse("http://example.org", HttpPolicy::AllowHttp).unwrap())
        );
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
