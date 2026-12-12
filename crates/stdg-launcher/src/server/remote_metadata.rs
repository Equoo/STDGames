//! Game metadata from the server (`GET /v1/metadata/<client>/<id>?lang=`),
//! cached on disk so the UI works offline.

use std::{fmt, io::ErrorKind, path::PathBuf};

use serde::{Deserialize, Deserializer};

use super::{ServerUrl, address, agent};

/// The largest metadata answer read.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// A metadata provider the server knows games by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetadataClient {
    /// Steam, by app id.
    Steam,
    /// IGDB, by game id.
    Igdb,
}

impl MetadataClient {
    /// The name used in URLs and cache paths.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Steam => "steam",
            Self::Igdb => "igdb",
        }
    }
}

impl fmt::Display for MetadataClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A game as the server knows it: a provider and its id there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MetadataKey {
    /// The provider.
    pub client: MetadataClient,
    /// The game's id at that provider.
    pub id: u32,
}

impl fmt::Display for MetadataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.client, self.id)
    }
}

/// A language code (`en`, `fr`, `pt-br`...): 2 to 8 lowercase ASCII letters
/// or dashes, starting with a letter, so it is safe in URLs and file names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Lang(String);

impl Lang {
    /// `code`, lowercased, when it is a valid language code.
    pub fn parse(code: &str) -> Option<Self> {
        let code = code.trim().to_ascii_lowercase();
        let valid = (2..=8).contains(&code.len())
            && code.starts_with(|c: char| c.is_ascii_lowercase())
            && code.chars().all(|c| c.is_ascii_lowercase() || c == '-');
        valid.then_some(Self(code))
    }

    /// The language of a POSIX locale (`fr_FR.UTF-8` → `fr`); `None` for
    /// `C`, `POSIX` and anything unreadable.
    pub fn from_locale(locale: &str) -> Option<Self> {
        let language = locale.split(['_', '.', '@']).next().unwrap_or_default();
        if language.eq_ignore_ascii_case("c") || language.eq_ignore_ascii_case("posix") {
            return None;
        }
        Self::parse(language)
    }

    /// The user's language, from `$LC_ALL`, `$LC_MESSAGES` then `$LANG`;
    /// English when none is set.
    pub fn current() -> Self {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|var| std::env::var(var).ok())
            .find(|value| !value.is_empty())
            .and_then(|locale| Self::from_locale(&locale))
            .unwrap_or_default()
    }

    /// The code.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Lang {
    fn default() -> Self {
        Self("en".to_owned())
    }
}

impl fmt::Display for Lang {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A trailer or gameplay video.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RemoteMovie {
    /// The video's URL.
    pub url: String,
    /// Its still image's URL.
    pub thumbnail: Option<String>,
}

/// A game's metadata as the server gives it. Image and movie URLs are
/// absolute (the server sends them relative to its base URL). Fields the
/// server sends that this version does not know are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct RemoteMetadata {
    /// Display name.
    pub name: Option<String>,
    /// One line shown on cards.
    pub short_description: Option<String>,
    /// Full description.
    pub description: Option<String>,
    /// Genres and labels.
    #[serde(deserialize_with = "null_as_default")]
    pub tags: Vec<String>,
    /// Store pages (Steam, GOG...).
    #[serde(deserialize_with = "null_as_default")]
    pub store_pages: Vec<String>,
    /// Small square icon.
    pub icon: Option<String>,
    /// Transparent logo.
    pub logo: Option<String>,
    /// Wide background.
    pub hero: Option<String>,
    /// Portrait cover.
    pub cover: Option<String>,
    /// Landscape capsule.
    pub header: Option<String>,
    /// Screenshots, in display order.
    #[serde(deserialize_with = "null_as_default")]
    pub screenshots: Vec<String>,
    /// Videos.
    #[serde(deserialize_with = "null_as_default")]
    pub movies: Vec<RemoteMovie>,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

impl RemoteMetadata {
    /// Parses a server answer and makes its URLs absolute under `server`.
    fn parse(bytes: &[u8], server: &ServerUrl) -> Result<Self, serde_json::Error> {
        let mut meta: Self = serde_json::from_slice(bytes)?;
        let join = |url: &mut String| *url = server.join(url);
        for image in [
            &mut meta.icon,
            &mut meta.logo,
            &mut meta.hero,
            &mut meta.cover,
            &mut meta.header,
        ] {
            image.iter_mut().for_each(join);
        }
        meta.screenshots.iter_mut().for_each(join);
        for movie in &mut meta.movies {
            join(&mut movie.url);
            movie.thumbnail.iter_mut().for_each(join);
        }
        Ok(meta)
    }
}

/// Why metadata could not be had from the server.
#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    /// The server does not know the game (HTTP 404).
    #[error("the server does not know {0}")]
    UnknownGame(MetadataKey),
    /// Any other HTTP error status.
    #[error("GET {url}: HTTP {status}")]
    Status {
        /// The request.
        url: String,
        /// The status code.
        status: u16,
    },
    /// The server could not be reached, or its answer read.
    #[error("GET {url}")]
    Request {
        /// The request.
        url: String,
        /// Why.
        #[source]
        source: Box<ureq::Error>,
    },
    /// The answer is not metadata.
    #[error("GET {url}: bad answer")]
    Parse {
        /// The request.
        url: String,
        /// Why.
        #[source]
        source: serde_json::Error,
    },
}

/// Server metadata kept on disk:
/// `<dir>/<client>/<id>.<lang>.json`, as the server sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataCache {
    dir: PathBuf,
}

impl MetadataCache {
    /// A cache in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `<data home>/stdgames/server-cache/metadata`, when there is a data home.
    pub fn default_dir() -> Option<PathBuf> {
        crate::paths::data_home().map(|d| d.join("stdgames/server-cache/metadata"))
    }

    /// Where `key` in `lang` is kept.
    pub fn path(&self, key: MetadataKey, lang: &Lang) -> PathBuf {
        self.dir
            .join(key.client.as_str())
            .join(format!("{}.{lang}.json", key.id))
    }

    /// The kept metadata of `key` in `lang`, URLs made absolute under
    /// `server`. A missing entry is `None`; an unreadable one too, with a
    /// warning.
    pub fn get(&self, server: &ServerUrl, key: MetadataKey, lang: &Lang) -> Option<RemoteMetadata> {
        let path = self.path(key, lang);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return None,
            Err(e) => {
                tracing::warn!("reading {}: {e}", path.display());
                return None;
            }
        };
        RemoteMetadata::parse(&bytes, server)
            .inspect_err(|e| tracing::warn!("parsing {}: {e}", path.display()))
            .ok()
    }

    /// Keeps `bytes` as the metadata of `key` in `lang`: written aside then
    /// renamed, so a reader never sees half a file.
    fn put(&self, key: MetadataKey, lang: &Lang, bytes: &[u8]) -> std::io::Result<()> {
        let path = self.path(key, lang);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let partial = path.with_extension(format!("json.{}.part", std::process::id()));
        std::fs::write(&partial, bytes)?;
        std::fs::rename(&partial, &path)
    }
}

/// Asks `server` for the metadata of `key` in `lang`, and keeps the answer
/// in `cache`. When the server cannot be reached or fails, the cached copy
/// is returned instead (with a warning), if there is one.
///
/// # Errors
///
/// [`MetadataError::UnknownGame`] when the server does not know the game;
/// the other errors when it failed and nothing is cached.
pub fn fetch_metadata(
    server: &ServerUrl,
    key: MetadataKey,
    lang: &Lang,
    cache: Option<&MetadataCache>,
) -> Result<RemoteMetadata, MetadataError> {
    let fetched = fetch_bytes(server, key, lang).and_then(|bytes| {
        let meta =
            RemoteMetadata::parse(&bytes, server).map_err(|source| MetadataError::Parse {
                url: metadata_url(server, key, lang),
                source,
            })?;
        Ok((bytes, meta))
    });
    let error = match fetched {
        Ok((bytes, meta)) => {
            if let Some(cache) = cache
                && let Err(e) = cache.put(key, lang, &bytes)
            {
                tracing::warn!("caching {}: {e}", cache.path(key, lang).display());
            }
            return Ok(meta);
        }
        // The server answered: the game is gone, the cache is not better.
        Err(error @ MetadataError::UnknownGame(_)) => return Err(error),
        Err(error) => error,
    };
    match cache.and_then(|cache| cache.get(server, key, lang)) {
        Some(meta) => {
            tracing::warn!("{error}; using the cached metadata of {key}");
            Ok(meta)
        }
        None => Err(error),
    }
}

fn metadata_url(server: &ServerUrl, key: MetadataKey, lang: &Lang) -> String {
    server.join(&format!(
        "v1/metadata/{}/{}?lang={lang}",
        key.client, key.id
    ))
}

fn fetch_bytes(
    server: &ServerUrl,
    key: MetadataKey,
    lang: &Lang,
) -> Result<Vec<u8>, MetadataError> {
    let url = metadata_url(server, key, lang);
    let request_error = |url: &str, source: ureq::Error| MetadataError::Request {
        url: url.to_owned(),
        source: Box::new(source),
    };
    let mut response = agent()
        .get(&url)
        .call()
        .map_err(|e| request_error(&url, e))?;
    match response.status().as_u16() {
        200 => response
            .body_mut()
            .with_config()
            .limit(MAX_BYTES)
            .read_to_vec()
            .map_err(|e| request_error(&url, e)),
        404 => Err(MetadataError::UnknownGame(key)),
        status => Err(MetadataError::Status { url, status }),
    }
}

/// The configured server, the language to ask in, and where answers are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataServer {
    /// The server.
    pub url: ServerUrl,
    /// The language metadata is asked in.
    pub lang: Lang,
    /// Where answers are kept; `None` when there is no data home.
    pub cache: Option<MetadataCache>,
}

impl MetadataServer {
    /// The server in use ([`address`]), in the user's language
    /// ([`Lang::current`]), with the default cache. `None` when local only;
    /// a bad address is warned about and means local only too.
    pub fn current() -> Option<Self> {
        let address = address()
            .inspect_err(|e| tracing::warn!("{e}; local only"))
            .ok()??;
        Some(Self {
            url: address.url,
            lang: Lang::current(),
            cache: MetadataCache::default_dir().map(MetadataCache::new),
        })
    }

    /// The cached metadata of `key`, without asking the server.
    pub fn cached(&self, key: MetadataKey) -> Option<RemoteMetadata> {
        self.cache
            .as_ref()
            .and_then(|cache| cache.get(&self.url, key, &self.lang))
    }

    /// [`fetch_metadata`] of `key`. Blocks up to [`super::TIMEOUT`].
    ///
    /// # Errors
    ///
    /// As [`fetch_metadata`].
    pub fn fetch(&self, key: MetadataKey) -> Result<RemoteMetadata, MetadataError> {
        fetch_metadata(&self.url, key, &self.lang, self.cache.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use std::{net::TcpListener, thread};

    use super::*;

    const REPO: MetadataKey = MetadataKey {
        client: MetadataClient::Steam,
        id: 3_241_660,
    };

    const ANSWER: &str = r#"{
        "name": "R.E.P.O.",
        "short_description": "Online co-op horror.",
        "tags": ["Co-op"],
        "store_pages": null,
        "icon": "/cdn/steam/3241660/icon.jpg",
        "logo": null,
        "hero": "cdn/steam/3241660/hero.jpg",
        "cover": "https://elsewhere.example/cover.jpg",
        "screenshots": ["/cdn/steam/3241660/s1.jpg"],
        "movies": [{"url": "/cdn/m.webm", "thumbnail": "/cdn/m.jpg"}],
        "added_in_a_later_version": {"x": 1}
    }"#;

    /// A server answering `answers` (status, body) in order, then gone.
    fn fake_server(
        answers: Vec<(u16, &'static str)>,
    ) -> (ServerUrl, thread::JoinHandle<Vec<String>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let handle = thread::spawn(move || {
            let mut urls = Vec::new();
            for (status, body) in answers {
                let request = server.recv().unwrap();
                urls.push(request.url().to_owned());
                let response = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(response).unwrap();
            }
            urls
        });
        let url = ServerUrl::try_from(format!("http://127.0.0.1:{port}/").as_str()).unwrap();
        (url, handle)
    }

    /// An address nothing listens on.
    fn dead_server() -> ServerUrl {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        ServerUrl::try_from(format!("http://127.0.0.1:{port}").as_str()).unwrap()
    }

    fn fr() -> Lang {
        Lang::parse("fr").unwrap()
    }

    #[test]
    fn languages_come_from_locales() {
        assert_eq!(Lang::from_locale("fr_FR.UTF-8"), Lang::parse("fr"));
        assert_eq!(Lang::from_locale("de"), Lang::parse("de"));
        assert_eq!(Lang::from_locale("C.UTF-8"), None);
        assert_eq!(Lang::from_locale("POSIX"), None);
        assert_eq!(Lang::parse("PT-BR").unwrap().as_str(), "pt-br");
        assert_eq!(Lang::parse("../x"), None);
        assert_eq!(Lang::parse("e"), None);
        assert_eq!(Lang::default().as_str(), "en");
    }

    #[test]
    fn fetches_with_absolute_urls_and_ignores_unknown_fields() {
        let (server, handle) = fake_server(vec![(200, ANSWER)]);
        let meta = fetch_metadata(&server, REPO, &fr(), None).unwrap();
        assert_eq!(
            handle.join().unwrap(),
            ["/v1/metadata/steam/3241660?lang=fr"]
        );

        let base = server.as_str();
        assert_eq!(meta.name.as_deref(), Some("R.E.P.O."));
        assert_eq!(meta.tags, ["Co-op"]);
        assert_eq!(meta.store_pages, Vec::<String>::new());
        assert_eq!(
            meta.icon,
            Some(format!("{base}/cdn/steam/3241660/icon.jpg"))
        );
        assert_eq!(
            meta.hero,
            Some(format!("{base}/cdn/steam/3241660/hero.jpg"))
        );
        assert_eq!(
            meta.cover.as_deref(),
            Some("https://elsewhere.example/cover.jpg")
        );
        assert_eq!(meta.logo, None);
        assert_eq!(
            meta.screenshots,
            [format!("{base}/cdn/steam/3241660/s1.jpg")]
        );
        assert_eq!(
            meta.movies,
            [RemoteMovie {
                url: format!("{base}/cdn/m.webm"),
                thumbnail: Some(format!("{base}/cdn/m.jpg")),
            }]
        );
    }

    #[test]
    fn an_unreachable_server_falls_back_to_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MetadataCache::new(dir.path());
        let (server, handle) = fake_server(vec![(200, ANSWER), (500, "boom")]);
        let fresh = fetch_metadata(&server, REPO, &fr(), Some(&cache)).unwrap();
        assert!(dir.path().join("steam/3241660.fr.json").is_file());

        // HTTP 500, then nothing listening: both give the cached copy.
        assert_eq!(
            fetch_metadata(&server, REPO, &fr(), Some(&cache)).unwrap(),
            fresh
        );
        handle.join().unwrap();
        let dead = dead_server();
        let cached = fetch_metadata(&dead, REPO, &fr(), Some(&cache)).unwrap();
        // The cached copy's URLs follow the server asked.
        assert_eq!(cached.icon, Some(dead.join("/cdn/steam/3241660/icon.jpg")));

        // Another language is not cached.
        let en = Lang::default();
        assert!(matches!(
            fetch_metadata(&dead, REPO, &en, Some(&cache)),
            Err(MetadataError::Request { .. })
        ));
    }

    #[test]
    fn unknown_games_and_bad_answers_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MetadataCache::new(dir.path());
        let (server, handle) = fake_server(vec![(404, "not found"), (200, "<html>")]);
        let igdb = MetadataKey {
            client: MetadataClient::Igdb,
            id: 7,
        };
        assert!(matches!(
            fetch_metadata(&server, igdb, &fr(), Some(&cache)),
            Err(MetadataError::UnknownGame(key)) if key == igdb
        ));
        assert!(matches!(
            fetch_metadata(&server, igdb, &fr(), Some(&cache)),
            Err(MetadataError::Parse { .. })
        ));
        assert_eq!(
            handle.join().unwrap(),
            ["/v1/metadata/igdb/7?lang=fr", "/v1/metadata/igdb/7?lang=fr"]
        );
        assert!(
            !cache.path(igdb, &fr()).exists(),
            "bad answers are not kept"
        );
    }

    #[test]
    fn a_broken_cache_entry_is_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MetadataCache::new(dir.path());
        let path = cache.path(REPO, &fr());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{").unwrap();
        assert_eq!(cache.get(&dead_server(), REPO, &fr()), None);
    }
}
