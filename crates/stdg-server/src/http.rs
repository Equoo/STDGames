//! The HTTP API: game indexes, manifests and chunks for token holders.

use std::fs::File;
use std::io::{Read, Seek as _, SeekFrom};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::json;
use stdg_depot::Id;
use tiny_http::{Header, Method, Request, Response, ResponseBox, StatusCode};

use crate::library::{Access, Library, check_game};
use crate::tokens::{Tokens, User};

const RELOAD_EVERY: Duration = Duration::from_secs(2);

/// A bound server.
pub struct Server {
    http: tiny_http::Server,
    lib: Library,
    loaded: RwLock<Loaded>,
    checked: Mutex<Instant>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server").field("addr", &self.addr()).finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct Loaded {
    access: Access,
    tokens: Tokens,
    stamp: (Option<SystemTime>, Option<SystemTime>),
}

impl Server {
    /// Loads `lib` and listens on `addr`.
    pub fn bind(lib: Library, addr: &str) -> anyhow::Result<Self> {
        let http = tiny_http::Server::http(addr).map_err(|e| anyhow::anyhow!("{addr}: {e}"))?;
        let server = Self {
            http,
            lib,
            loaded: RwLock::new(Loaded::default()),
            checked: Mutex::new(Instant::now()),
        };
        server.reload()?;
        Ok(server)
    }

    /// The address it listens on.
    pub fn addr(&self) -> Option<SocketAddr> {
        self.http.server_addr().to_ip()
    }

    /// Answers requests on `threads` threads, until the process ends.
    pub fn run(&self, threads: usize) {
        std::thread::scope(|s| {
            for _ in 0..threads.max(1) {
                s.spawn(|| {
                    while let Ok(req) = self.http.recv() {
                        let started = Instant::now();
                        let (resp, user) = self.answer(&req);
                        let status = resp.status_code().0;
                        let url = req.url().to_string();
                        if let Err(e) = req.respond(resp) {
                            tracing::debug!("{url}: {e}");
                        }
                        let ms = started.elapsed().as_millis();
                        if url.starts_with("/v1/chunks/") {
                            tracing::debug!("{user} {url} {status} {ms}ms");
                        } else {
                            tracing::info!("{user} {url} {status} {ms}ms");
                        }
                    }
                });
            }
        });
    }

    fn stamp(&self) -> (Option<SystemTime>, Option<SystemTime>) {
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        (
            mtime(&self.lib.games_dir()),
            mtime(&self.lib.tokens_path()),
        )
    }

    fn reload(&self) -> anyhow::Result<()> {
        let stamp = self.stamp();
        let loaded = Loaded {
            access: self.lib.access()?,
            tokens: Tokens::load(&self.lib.tokens_path())?,
            stamp,
        };
        *self.loaded.write().unwrap_or_else(PoisonError::into_inner) = loaded;
        Ok(())
    }

    /// Reloads after a publish, gc or token change, checking at most every 2 s.
    fn refresh(&self) {
        {
            let mut checked = self.checked.lock().unwrap_or_else(PoisonError::into_inner);
            if checked.elapsed() < RELOAD_EVERY {
                return;
            }
            *checked = Instant::now();
        }
        let stale = self.read().stamp != self.stamp();
        if stale && let Err(e) = self.reload() {
            tracing::warn!("reloading the library: {e:#}");
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Loaded> {
        self.loaded.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(&self, req: &Request) -> (ResponseBox, String) {
        if !matches!(req.method(), Method::Get | Method::Head) {
            return (status(405), "-".into());
        }
        self.refresh();
        let loaded = self.read();
        let Some(user) = bearer(req).and_then(|t| loaded.tokens.user(t)) else {
            let resp = with(status(401), "WWW-Authenticate", "Bearer");
            return (resp, "-".into());
        };
        let path = req.url().split('?').next().unwrap_or_default();
        let parts: Vec<&str> = path.split('/').skip(1).collect();
        let range = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Range"))
            .map(|h| h.value.as_str());
        let resp = match parts.as_slice() {
            ["v1", "games"] => self.games(user),
            ["v1", "games", game] if check_game(game).is_ok() && user.may(game) => {
                file(&self.lib.index_path(game), None, "application/json", false)
            }
            ["v1", "manifests", id] => match id.parse::<Id>() {
                Ok(id) if loaded.access.manifest(&id, |g| user.may(g)) => file(
                    &self.lib.manifest_path(&id),
                    range,
                    "application/json",
                    true,
                ),
                _ => status(404),
            },
            ["v1", "chunks", id] => match id.parse::<Id>() {
                Ok(id) if loaded.access.chunk(&id, |g| user.may(g)) => file(
                    &self.lib.chunk_path(&id),
                    range,
                    "application/zstd",
                    true,
                ),
                _ => status(404),
            },
            _ => status(404),
        };
        (resp, user.name.clone())
    }

    fn games(&self, user: &User) -> ResponseBox {
        let mut list = Vec::new();
        for game in self.lib.games().unwrap_or_default() {
            if !user.may(&game) {
                continue;
            }
            if let Ok(Some(index)) = self.lib.index(&game) {
                let latest = index.versions.iter().find(|v| v.manifest == index.latest);
                list.push(json!({
                    "game": game,
                    "latest": index.latest,
                    "version": latest.map(|v| v.version.as_str()),
                    "size": latest.map(|v| v.size),
                }));
            }
        }
        let resp = Response::from_data(serde_json::to_vec(&list).unwrap_or_default()).boxed();
        with(resp, "Content-Type", "application/json")
    }
}

fn bearer(req: &Request) -> Option<&str> {
    req.headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))?
        .value
        .as_str()
        .strip_prefix("Bearer ")
        .map(str::trim)
}

fn header(name: &str, value: &str) -> Option<Header> {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
}

fn with(resp: ResponseBox, name: &str, value: &str) -> ResponseBox {
    match header(name, value) {
        Some(h) => resp.with_header(h),
        None => resp,
    }
}

fn status(code: u16) -> ResponseBox {
    Response::empty(code).boxed()
}

/// A file, or a byte range of it; `immutable` content is named by its hash.
fn file(path: &Path, range: Option<&str>, kind: &str, immutable: bool) -> ResponseBox {
    let Ok(mut f) = File::open(path) else {
        return status(404);
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return status(500);
    };
    let mut headers: Vec<Header> = [("Content-Type", kind), ("Accept-Ranges", "bytes")]
        .into_iter()
        .filter_map(|(n, v)| header(n, v))
        .collect();
    if immutable {
        headers.extend(header("Cache-Control", "private, max-age=31536000, immutable"));
    }
    let Some(range) = range else {
        return Response::new(
            StatusCode(200),
            headers,
            Box::new(f) as Box<dyn Read + Send>,
            usize::try_from(len).ok(),
            None,
        )
        .boxed();
    };
    let Some((start, end)) = parse_range(range, len) else {
        return with(status(416), "Content-Range", &format!("bytes */{len}"));
    };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return status(500);
    }
    headers.extend(header("Content-Range", &format!("bytes {start}-{end}/{len}")));
    let count = end - start + 1;
    Response::new(
        StatusCode(206),
        headers,
        Box::new(f.take(count)) as Box<dyn Read + Send>,
        usize::try_from(count).ok(),
        None,
    )
    .boxed()
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n`, as an inclusive range within `len`.
fn parse_range(range: &str, len: u64) -> Option<(u64, u64)> {
    let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = match (start.trim(), end.trim()) {
        ("", n) => {
            let n: u64 = n.parse().ok()?;
            (len.checked_sub(n.min(len))?, len.checked_sub(1)?)
        }
        (a, "") => (a.parse().ok()?, len.checked_sub(1)?),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.min(len.checked_sub(1)?)),
    };
    (start <= end && end < len).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(parse_range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=50-500", 100), Some((50, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("bytes=5-1", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }
}
