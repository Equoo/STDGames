use std::{
    collections::BTreeMap,
    fs,
    net::TcpListener,
    sync::{Arc, Mutex},
    time::Duration,
};

use super::*;

/// A config server over `files`, answering until dropped.
struct FakeServer {
    url: ServerUrl,
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    /// Sent instead of the index built from `files` when set.
    raw_index: Arc<Mutex<Option<(u16, String)>>>,
    /// Sent instead of a file's real bytes when set.
    corrupt: Arc<Mutex<Option<Vec<u8>>>>,
    requests: Arc<Mutex<Vec<String>>>,
    server: Arc<tiny_http::Server>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

impl FakeServer {
    fn new(files: &[(&str, &str)]) -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let port = server.server_addr().to_ip().unwrap().port();
        let fake = Self {
            url: ServerUrl::try_from(format!("http://127.0.0.1:{port}").as_str()).unwrap(),
            files: Arc::default(),
            raw_index: Arc::default(),
            corrupt: Arc::default(),
            requests: Arc::default(),
            server: server.clone(),
        };
        fake.set(files);
        let (files, raw_index, corrupt, requests) = (
            fake.files.clone(),
            fake.raw_index.clone(),
            fake.corrupt.clone(),
            fake.requests.clone(),
        );
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let url = request.url().to_owned();
                requests.lock().unwrap().push(url.clone());
                let files = files.lock().unwrap();
                let (status, body) = if url == "/v1/config/index" {
                    raw_index.lock().unwrap().clone().map_or_else(
                        || (200, index_of(&files).into_bytes()),
                        |(s, b)| (s, b.into_bytes()),
                    )
                } else if let Some(path) = url.strip_prefix("/v1/config/files/") {
                    let path = path.replace("%20", " ");
                    match files.get(&path) {
                        Some(bytes) => (
                            200,
                            corrupt
                                .lock()
                                .unwrap()
                                .clone()
                                .unwrap_or_else(|| bytes.clone()),
                        ),
                        None => (404, b"{\"error\": \"not found\"}".to_vec()),
                    }
                } else {
                    (404, Vec::new())
                };
                let response = tiny_http::Response::from_data(body).with_status_code(status);
                let _ = request.respond(response);
            }
        });
        fake
    }

    fn set(&self, files: &[(&str, &str)]) {
        *self.files.lock().unwrap() = files
            .iter()
            .map(|(p, c)| ((*p).to_owned(), c.as_bytes().to_vec()))
            .collect();
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }
}

fn index_of(files: &BTreeMap<String, Vec<u8>>) -> String {
    let files: Vec<_> = files
        .iter()
        .map(|(path, bytes)| {
            serde_json::json!({"path": path, "sha256": sha256_hex(bytes), "size": bytes.len()})
        })
        .collect();
    serde_json::json!({"files": files, "generation": 7}).to_string()
}

fn agent() -> Agent {
    stdg_net::http_agent(Duration::from_secs(5), &[])
}

fn sync(fake: &FakeServer, cache: &ConfigCache) -> Result<SyncReport, SyncError> {
    sync_configs_into(&fake.url, cache, &agent())
}

fn read(cache: &ConfigCache, rel: &str) -> String {
    fs::read_to_string(cache.dir().join(rel)).unwrap()
}

/// Every file under the cache, `/`-separated.
fn listing(cache: &ConfigCache) -> Vec<String> {
    local_files(cache.dir()).unwrap().into_keys().collect()
}

fn new_cache() -> (tempfile::TempDir, ConfigCache) {
    let dir = tempfile::tempdir().unwrap();
    let cache = ConfigCache::new(dir.path().join("server-cache/config"));
    (dir, cache)
}

#[test]
fn downloads_new_files_then_only_what_changed() {
    let (_dir, cache) = new_cache();
    let fake = FakeServer::new(&[
        ("games/repo.toml", "a"),
        ("defaults/global.toml", "g"),
        ("games/art/my cover.png", "png"),
    ]);

    let report = sync(&fake, &cache).unwrap();
    assert_eq!(
        report,
        SyncReport {
            downloaded: 3,
            unchanged: 0,
            removed: 0,
            generation: 7
        }
    );
    assert_eq!(read(&cache, "games/art/my cover.png"), "png");
    assert!(
        fake.take_requests()
            .contains(&"/v1/config/files/games/art/my%20cover.png".to_owned())
    );

    let report = sync(&fake, &cache).unwrap();
    assert_eq!((report.downloaded, report.unchanged), (0, 3));
    assert_eq!(fake.take_requests(), ["/v1/config/index"]);

    fake.set(&[
        ("games/repo.toml", "changed"),
        ("defaults/global.toml", "g"),
        ("games/art/my cover.png", "png"),
    ]);
    let report = sync(&fake, &cache).unwrap();
    assert_eq!((report.downloaded, report.unchanged), (1, 2));
    assert_eq!(read(&cache, "games/repo.toml"), "changed");
    // Downloads went through the partial dir, out of the cache tree.
    assert!(!listing(&cache).iter().any(|p| p.contains("partial")));
    assert!(!cache.partial_dir().exists());
}

#[test]
fn deletes_what_the_server_no_longer_lists() {
    let (_dir, cache) = new_cache();
    let fake = FakeServer::new(&[("games/a.toml", "a"), ("emulators/x/y.toml", "y")]);
    sync(&fake, &cache).unwrap();
    fs::create_dir_all(cache.dir().join("stray/deep")).unwrap();
    fs::write(cache.dir().join("stray/deep/f"), "f").unwrap();

    fake.set(&[("games/a.toml", "a")]);
    let report = sync(&fake, &cache).unwrap();
    assert_eq!((report.unchanged, report.removed), (1, 2));
    assert_eq!(listing(&cache), ["games/a.toml"]);
    assert!(!cache.dir().join("emulators").exists());
    assert!(!cache.dir().join("stray").exists());

    fake.set(&[]);
    assert_eq!(sync(&fake, &cache).unwrap().removed, 1);
    assert!(cache.dir().is_dir(), "the cache dir itself stays");
}

#[test]
fn index_paths_must_stay_under_the_config_roots() {
    for good in [
        "games/a.toml",
        "defaults/runners/windows.toml",
        "clients/x y.toml",
    ] {
        assert!(IndexPath::try_from(good).is_ok(), "{good}");
    }
    for bad in [
        "",
        "games",
        "/etc/passwd",
        "../x",
        "games/../../x",
        "games/./a.toml",
        "./games/a.toml",
        "games//a.toml",
        "games/a.toml/",
        "games\\a.toml",
        "other/a.toml",
        "examples/games/a.toml",
        "games/a\n.toml",
    ] {
        assert!(IndexPath::try_from(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_bad_index_leaves_the_cache_untouched() {
    let (_dir, cache) = new_cache();
    let fake = FakeServer::new(&[("games/a.toml", "a")]);
    sync(&fake, &cache).unwrap();
    fake.take_requests();

    let sha = sha256_hex(b"x");
    for (path, sha) in [
        ("../escape.toml", sha.as_str()),
        ("games/../../escape.toml", sha.as_str()),
        ("/tmp/escape.toml", sha.as_str()),
        ("games/b.toml", "NOT-A-SHA"),
    ] {
        let index = format!(
            r#"{{"files": [{{"path": "{path}", "sha256": "{sha}", "size": 1}}], "generation": 2}}"#
        );
        *fake.raw_index.lock().unwrap() = Some((200, index));
        assert!(sync(&fake, &cache).is_err(), "{path}");
        assert_eq!(listing(&cache), ["games/a.toml"], "{path}");
        assert_eq!(fake.take_requests(), ["/v1/config/index"], "{path}");
    }

    let conflict = format!(
        r#"{{"files": [
            {{"path": "games/a", "sha256": "{sha}", "size": 1}},
            {{"path": "games/a/b.toml", "sha256": "{sha}", "size": 1}}
        ]}}"#
    );
    *fake.raw_index.lock().unwrap() = Some((200, conflict));
    assert!(matches!(
        sync(&fake, &cache),
        Err(SyncError::BadIndex { .. })
    ));
    *fake.raw_index.lock().unwrap() = Some((200, "not json".to_owned()));
    assert!(matches!(sync(&fake, &cache), Err(SyncError::Index { .. })));
    assert_eq!(listing(&cache), ["games/a.toml"]);
}

#[test]
fn no_config_dir_or_no_server_keeps_the_cache() {
    let (_dir, cache) = new_cache();
    let fake = FakeServer::new(&[("games/a.toml", "a")]);
    sync(&fake, &cache).unwrap();

    *fake.raw_index.lock().unwrap() = Some((404, r#"{"error": "no config dir"}"#.to_owned()));
    assert!(matches!(
        sync(&fake, &cache),
        Err(SyncError::NoConfigDir(_))
    ));
    *fake.raw_index.lock().unwrap() = Some((404, String::new()));
    assert!(matches!(
        sync(&fake, &cache),
        Err(SyncError::Status { status: 404, .. })
    ));
    assert_eq!(listing(&cache), ["games/a.toml"]);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let dead = ServerUrl::try_from(format!("http://127.0.0.1:{port}").as_str()).unwrap();
    assert!(matches!(
        sync_configs_into(&dead, &cache, &agent()),
        Err(SyncError::Request { .. })
    ));
    assert_eq!(read(&cache, "games/a.toml"), "a");
}

#[test]
fn a_file_not_matching_the_index_is_not_written() {
    let (_dir, cache) = new_cache();
    let fake = FakeServer::new(&[("games/a.toml", "a")]);
    sync(&fake, &cache).unwrap();

    fake.set(&[("games/a.toml", "new")]);
    *fake.corrupt.lock().unwrap() = Some(b"evil".to_vec());
    assert!(matches!(
        sync(&fake, &cache),
        Err(SyncError::Mismatch { .. })
    ));
    assert_eq!(read(&cache, "games/a.toml"), "a");
}

#[cfg(unix)]
#[test]
fn symlinks_in_the_cache_are_replaced_never_followed() {
    use std::os::unix::fs::symlink;

    let (dir, cache) = new_cache();
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret"), "keep").unwrap();
    fs::create_dir_all(cache.dir().join("clients")).unwrap();
    // A dir symlink where the server wants a dir, a file symlink where it
    // wants a file, and one it does not list.
    symlink(&outside, cache.dir().join("games")).unwrap();
    symlink(
        outside.join("secret"),
        cache.dir().join("clients/steam.toml"),
    )
    .unwrap();
    symlink(
        outside.join("secret"),
        cache.dir().join("clients/gone.toml"),
    )
    .unwrap();

    let fake = FakeServer::new(&[("games/a.toml", "a"), ("clients/steam.toml", "steam")]);
    let report = sync(&fake, &cache).unwrap();
    assert_eq!((report.downloaded, report.removed), (2, 1));

    assert_eq!(fs::read_to_string(outside.join("secret")).unwrap(), "keep");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert!(
        !fs::symlink_metadata(cache.dir().join("games"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(read(&cache, "games/a.toml"), "a");
    assert_eq!(read(&cache, "clients/steam.toml"), "steam");
    assert!(!cache.dir().join("clients/gone.toml").exists());
}
