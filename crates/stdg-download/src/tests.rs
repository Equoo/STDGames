use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use stdg_depot::{ChunkRef, Id};

use super::*;

fn noise(seed: &str, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    let mut state = Id::of(seed.as_bytes()).0;
    for block in out.chunks_mut(32) {
        state = Id::of(&state).0;
        block.copy_from_slice(&state[..block.len()]);
    }
    out
}

/// A game server in memory.
#[derive(Default)]
struct Mem {
    latest: Mutex<Option<Id>>,
    manifests: Mutex<HashMap<Id, Vec<u8>>>,
    chunks: Mutex<HashMap<Id, Vec<u8>>>,
    fetched: AtomicUsize,
    fail_after: Mutex<Option<usize>>,
}

impl Mem {
    fn publish(&self, dir: &Path, version: &str) -> Id {
        let m = stdg_depot::scan(dir, "demo", version, 2, &|c, raw| {
            self.chunks.lock().expect("lock").insert(c.id, raw.to_vec());
            Ok(())
        })
        .expect("scan");
        let id = m.id();
        self.manifests
            .lock()
            .expect("lock")
            .insert(id, m.to_bytes());
        *self.latest.lock().expect("lock") = Some(id);
        id
    }
}

impl Source for Mem {
    fn index(&self, _: &str) -> Result<GameIndex, Error> {
        let latest = self
            .latest
            .lock()
            .expect("lock")
            .ok_or(Error::NotFound("demo".into()))?;
        Ok(GameIndex {
            latest,
            versions: vec![],
        })
    }
    fn manifest(&self, id: &Id) -> Result<Vec<u8>, Error> {
        Ok(self.manifests.lock().expect("lock")[id].clone())
    }
    fn chunk(&self, chunk: &ChunkRef) -> Result<Vec<u8>, Error> {
        let n = self.fetched.fetch_add(1, Ordering::SeqCst);
        if self
            .fail_after
            .lock()
            .expect("lock")
            .is_some_and(|max| n >= max)
        {
            self.fetched.fetch_sub(1, Ordering::SeqCst);
            return Err(Error::Http("offline".into()));
        }
        Ok(self.chunks.lock().expect("lock")[&chunk.id].clone())
    }
}

fn game(root: &Path, save: &str) {
    std::fs::create_dir_all(root.join("data/empty")).expect("mkdir");
    std::fs::write(root.join("data/a.pak"), noise("a", 3 << 20)).expect("write");
    std::fs::write(root.join("data/b.pak"), noise("a", 3 << 20)).expect("write");
    std::fs::write(root.join("save.cfg"), save).expect("write");
    std::fs::write(root.join("run.sh"), "#!/bin/sh\n").expect("write");
    std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    let _ = std::fs::remove_file(root.join("link"));
    std::os::unix::fs::symlink("data/a.pak", root.join("link")).expect("link");
}

fn same(a: &Path, b: &Path) {
    for f in ["data/a.pak", "data/b.pak", "save.cfg", "run.sh"] {
        assert_eq!(
            std::fs::read(a.join(f)).expect("read"),
            std::fs::read(b.join(f)).expect("read"),
            "{f}"
        );
    }
    assert!(b.join("data/empty").is_dir());
    assert_eq!(
        std::fs::read_link(b.join("link")).expect("link"),
        Path::new("data/a.pak")
    );
    let mode = std::fs::metadata(b.join("run.sh"))
        .expect("meta")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn installs_then_updates_with_only_new_chunks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (src, dir) = (tmp.path().join("src"), tmp.path().join("games"));
    game(&src, "v1");
    let server = Mem::default();
    let v1 = server.publish(&src, "1");
    let unique = server.chunks.lock().expect("lock").len();

    let progress = Progress::default();
    let out = install(&dir, "demo", &server, 3, &progress).expect("install");
    assert!(matches!(out, Outcome::Installed { id, previous: None, .. } if id == v1));
    same(&src, &dir.join("demo/current"));
    // The two identical files are fetched once.
    assert_eq!(server.fetched.load(Ordering::SeqCst), unique);
    assert_eq!(progress.done(), progress.total.load(Ordering::Relaxed));
    assert_eq!(
        install(&dir, "demo", &server, 3, &progress).expect("again"),
        Outcome::UpToDate(v1)
    );

    // A launch holds v1 while v2 installs: v1 stays until it is released.
    let (held, guard) = InUse::hold(&dir, "demo").expect("hold").expect("installed");
    assert_eq!(held.id, v1);
    game(&src, "v2");
    let v2 = server.publish(&src, "2");
    server.fetched.store(0, Ordering::SeqCst);
    let progress = Progress::default();
    install(&dir, "demo", &server, 3, &progress).expect("update");
    assert_eq!(
        server.fetched.load(Ordering::SeqCst),
        1,
        "only save.cfg changed"
    );
    assert!(progress.copied.load(Ordering::Relaxed) > 0);
    same(&src, &dir.join("demo/current"));
    assert_eq!(
        installed(&dir, "demo")
            .expect("installed")
            .expect("some")
            .id,
        v2
    );
    assert!(dir.join(format!("demo/{v1}")).is_dir());
    assert!(uninstall(&dir, "demo").is_err(), "in use");
    drop(guard);
    install(&dir, "demo", &server, 3, &progress).expect("cleanup");
    assert!(!dir.join(format!("demo/{v1}")).exists());
    assert!(uninstall(&dir, "demo").expect("uninstall"));
    assert!(installed(&dir, "demo").expect("none").is_none());
}

#[test]
fn an_interrupted_install_resumes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (src, dir) = (tmp.path().join("src"), tmp.path().join("games"));
    game(&src, "v1");
    let server = Mem::default();
    server.publish(&src, "1");
    let needed = server.chunks.lock().expect("lock").len();
    *server.fail_after.lock().expect("lock") = Some(2);
    assert!(install(&dir, "demo", &server, 1, &Progress::default()).is_err());
    assert!(installed(&dir, "demo").expect("read").is_none());

    *server.fail_after.lock().expect("lock") = None;
    let progress = Progress::default();
    install(&dir, "demo", &server, 1, &progress).expect("resume");
    assert_eq!(
        server.fetched.load(Ordering::SeqCst),
        needed,
        "nothing fetched twice"
    );
    assert!(progress.resumed.load(Ordering::Relaxed) > 0);
    same(&src, &dir.join("demo/current"));
}

/// Sets `cancel` once `after` chunks were fetched, or when the version is chosen.
struct Canceller<'a> {
    server: &'a Mem,
    cancel: &'a AtomicBool,
    after: Option<usize>,
    seen: AtomicUsize,
}

impl Source for Canceller<'_> {
    fn index(&self, game: &str) -> Result<GameIndex, Error> {
        self.server.index(game)
    }
    fn manifest(&self, id: &Id) -> Result<Vec<u8>, Error> {
        self.server.manifest(id)
    }
    fn chunk(&self, chunk: &ChunkRef) -> Result<Vec<u8>, Error> {
        let n = self.seen.fetch_add(1, Ordering::SeqCst) + 1;
        if self.after.is_some_and(|after| n >= after) {
            self.cancel.store(true, Ordering::SeqCst);
        }
        self.server.chunk(chunk)
    }
    fn want(&self, _: &Id) {
        if self.after.is_none() {
            self.cancel.store(true, Ordering::SeqCst);
        }
    }
}

#[test]
fn a_cancelled_install_resumes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (src, dir) = (tmp.path().join("src"), tmp.path().join("games"));
    game(&src, "v1");
    let server = Mem::default();
    server.publish(&src, "1");
    let needed = server.chunks.lock().expect("lock").len();
    let cancel = AtomicBool::new(false);
    let canceller = Canceller {
        server: &server,
        cancel: &cancel,
        after: Some(2),
        seen: AtomicUsize::new(0),
    };
    let out = install_cancellable(
        &dir,
        ("demo", Kind::Game),
        &canceller,
        1,
        &Progress::default(),
        &cancel,
    );
    assert!(matches!(out, Err(Error::Cancelled)), "{out:?}");
    assert!(installed(&dir, "demo").expect("read").is_none());
    assert_eq!(server.fetched.load(Ordering::SeqCst), 2, "stopped at once");

    let progress = Progress::default();
    install(&dir, "demo", &server, 1, &progress).expect("resume");
    assert_eq!(
        server.fetched.load(Ordering::SeqCst),
        needed,
        "nothing fetched twice"
    );
    let resumed = progress.resumed.load(Ordering::Relaxed);
    assert!(
        resumed > 0 && resumed < progress.total.load(Ordering::Relaxed),
        "the two chunks written"
    );
    same(&src, &dir.join("demo/current"));
}

#[test]
fn a_cancelled_update_keeps_the_installed_version() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (src, dir) = (tmp.path().join("src"), tmp.path().join("games"));
    game(&src, "v1");
    let server = Mem::default();
    let v1 = server.publish(&src, "1");
    install(&dir, "demo", &server, 2, &Progress::default()).expect("install");
    game(&src, "v2");
    let v2 = server.publish(&src, "2");

    // Cancelled while copying the unchanged chunks from v1.
    let cancel = AtomicBool::new(false);
    let canceller = Canceller {
        server: &server,
        cancel: &cancel,
        after: None,
        seen: AtomicUsize::new(0),
    };
    let out = install_cancellable(
        &dir,
        ("demo", Kind::Game),
        &canceller,
        2,
        &Progress::default(),
        &cancel,
    );
    assert!(matches!(out, Err(Error::Cancelled)), "{out:?}");
    assert_eq!(installed(&dir, "demo").expect("read").expect("some").id, v1);

    // Already cancelled: nothing is asked of the server.
    let out = install_cancellable(
        &dir,
        ("demo", Kind::Game),
        &canceller,
        2,
        &Progress::default(),
        &cancel,
    );
    assert!(matches!(out, Err(Error::Cancelled)), "{out:?}");

    install(&dir, "demo", &server, 2, &Progress::default()).expect("resume");
    assert_eq!(installed(&dir, "demo").expect("read").expect("some").id, v2);
    same(&src, &dir.join("demo/current"));
}

#[test]
fn a_second_machine_installs_from_the_first_over_the_lan() {
    use crate::lan::{Lan, LanConfig, LanSource, Shares};
    let tmp = tempfile::tempdir().expect("tempdir");
    let (src, a, b) = (
        tmp.path().join("src"),
        tmp.path().join("a"),
        tmp.path().join("b"),
    );
    game(&src, "v1");
    let server = Mem::default();
    server.publish(&src, "1");
    install(&a, "demo", &server, 2, &Progress::default()).expect("install a");
    let unique = server.fetched.swap(0, Ordering::SeqCst);

    let shares = Shares::default();
    shares.sync_installed(&a).expect("shares");
    let seeder = Lan::start(
        &LanConfig {
            port: 0,
            peers: vec![],
        },
        shares,
        true,
    )
    .expect("lan a");
    let port = seeder.serving_port().expect("serving");

    // A dead peer first: skipped, then the seeder gives everything.
    let config = LanConfig {
        port: 0,
        peers: vec!["127.0.0.1:1".into(), format!("127.0.0.1:{port}")],
    };
    let lan = Lan::start(&config, Shares::default(), false).expect("lan b");
    let source = LanSource::new(&lan, &server);
    install(&b, "demo", &source, 2, &Progress::default()).expect("install b");
    same(&src, &b.join("demo/current"));
    assert_eq!(
        server.fetched.load(Ordering::SeqCst),
        0,
        "nothing from the server"
    );
    assert!(source.from_lan.load(Ordering::Relaxed) > 0);
    assert!(unique > 0);

    // No peer has it: the game server is used.
    let c = tmp.path().join("c");
    let alone = Lan::start(
        &LanConfig {
            port: 0,
            peers: vec![],
        },
        Shares::default(),
        false,
    )
    .expect("lan c");
    let source = LanSource::new(&alone, &server);
    install(&c, "demo", &source, 2, &Progress::default()).expect("install c");
    assert_eq!(server.fetched.load(Ordering::SeqCst), unique);
}

/// Answers one request with `response`; returns the server's URL and, once
/// asked, the request.
fn answer_once(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
    use std::io::{BufRead as _, BufReader, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let request = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let head: Vec<String> = BufReader::new(&stream)
            .lines()
            .map(|line| line.expect("line"))
            .take_while(|line| !line.is_empty())
            .collect();
        stream.write_all(response.as_bytes()).expect("answer");
        head.join("\n")
    });
    (url, request)
}

#[test]
fn games_are_asked_without_a_token() {
    let (url, request) = answer_once("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]");
    let games = crate::Remote::new(&url).games().expect("games");
    assert_eq!(games.len(), 0);
    let request = request.join().expect("request").to_ascii_lowercase();
    assert!(request.starts_with("get /v1/games "), "{request}");
    assert!(!request.contains("authorization"), "{request}");
}

#[test]
fn a_refused_address_is_named() {
    let (url, _) = answer_once("HTTP/1.1 403 Forbidden\r\nContent-Length: 11\r\n\r\n203.0.113.7");
    let err = crate::Remote::new(&url).games().expect_err("refused");
    assert_eq!(
        err.to_string(),
        "the game server does not allow this IP address (203.0.113.7); ask its admin to add it"
    );
    // A proxy's own page names no address.
    let (url, _) = answer_once("HTTP/1.1 403 Forbidden\r\nContent-Length: 4\r\n\r\nnope");
    let err = crate::Remote::new(&url).games().expect_err("refused");
    assert!(matches!(err, crate::Error::Forbidden(None)), "{err}");
}

/// A server with several packages, sharing chunks.
#[derive(Default)]
struct Depot {
    mem: Mem,
    latest: Mutex<HashMap<String, Id>>,
}

impl Depot {
    fn publish(&self, id: &str, dir: &Path) {
        let manifest = self.mem.publish(dir, id);
        self.latest
            .lock()
            .expect("lock")
            .insert(id.into(), manifest);
    }
}

impl Source for Depot {
    fn index(&self, game: &str) -> Result<GameIndex, Error> {
        let latest = self.latest.lock().expect("lock").get(game).copied();
        Ok(GameIndex {
            latest: latest.ok_or(Error::NotFound(game.into()))?,
            versions: vec![],
        })
    }
    fn manifest(&self, id: &Id) -> Result<Vec<u8>, Error> {
        self.mem.manifest(id)
    }
    fn chunk(&self, chunk: &ChunkRef) -> Result<Vec<u8>, Error> {
        self.mem.chunk(chunk)
    }
}

fn add(dir: &Path, depot: &Depot, id: &str, kind: Kind) -> Progress {
    let progress = Progress::default();
    let never = AtomicBool::new(false);
    install_cancellable(dir, (id, kind), depot, 2, &progress, &never).expect(id);
    progress
}

fn inode(path: &Path) -> u64 {
    std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(path).expect("meta"))
}

#[test]
fn packages_share_files_and_games_only_copy() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (src, dir) = (tmp.path().join("src"), tmp.path().join("games"));
    let depot = Depot::default();
    game(&src, "one");
    for id in ["proton-1", "proton-3", "game"] {
        depot.publish(id, &src);
    }
    let two = tmp.path().join("two");
    game(&two, "two");
    depot.publish("proton-2", &two);

    add(&dir, &depot, "proton-1", Kind::Package);
    let before = depot.mem.fetched.load(Ordering::SeqCst);
    let progress = add(&dir, &depot, "proton-2", Kind::Package);
    let fetched = depot.mem.fetched.load(Ordering::SeqCst) - before;
    assert_eq!(fetched, 1, "only save.cfg differs");
    assert_eq!(progress.done(), progress.total.load(Ordering::Relaxed));
    same(&two, &dir.join("proton-2/current"));
    let file = |id: &str, f: &str| dir.join(id).join("current").join(f);
    assert_eq!(
        inode(&file("proton-1", "data/a.pak")),
        inode(&file("proton-2", "data/a.pak"))
    );
    assert_ne!(
        inode(&file("proton-1", "save.cfg")),
        inode(&file("proton-2", "save.cfg"))
    );

    // A game takes the data but never shares the files: it may write them.
    let progress = add(&dir, &depot, "game", Kind::Game);
    assert_eq!(progress.downloaded.load(Ordering::Relaxed), 0);
    same(&src, &dir.join("game/current"));
    assert_ne!(
        inode(&file("proton-1", "data/a.pak")),
        inode(&file("game", "data/a.pak"))
    );

    // A changed file is not linked, and a removed package breaks no other.
    let damaged = file("proton-1", "data/a.pak");
    std::fs::write(&damaged, noise("bad", 3 << 20)).expect("write");
    std::fs::write(file("proton-1", "data/b.pak"), b"short").expect("write");
    add(&dir, &depot, "proton-3", Kind::Package);
    same(&src, &dir.join("proton-3/current"));
    for id in ["proton-1", "proton-2"] {
        assert!(uninstall(&dir, id).expect("uninstall"));
    }
    same(&src, &dir.join("proton-3/current"));
}

#[test]
fn an_interrupted_package_resumes_without_writing_shared_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (src, two) = (tmp.path().join("src"), tmp.path().join("two"));
    let dir = tmp.path().join("games");
    let depot = Depot::default();
    game(&src, "one");
    game(&two, "two");
    std::fs::write(two.join("extra.bin"), noise("extra", 9 << 20)).expect("write");
    depot.publish("proton-1", &src);
    depot.publish("proton-2", &two);
    add(&dir, &depot, "proton-1", Kind::Package);

    let shared = dir.join("proton-1/current/data/a.pak");
    let written = std::fs::metadata(&shared)
        .and_then(|m| m.modified())
        .expect("mtime");
    let sent = depot.mem.fetched.load(Ordering::SeqCst);
    *depot.mem.fail_after.lock().expect("lock") = Some(sent + 1);
    let never = AtomicBool::new(false);
    let out = install_cancellable(
        &dir,
        ("proton-2", Kind::Package),
        &depot,
        1,
        &Progress::default(),
        &never,
    );
    assert!(out.is_err());
    *depot.mem.fail_after.lock().expect("lock") = None;
    add(&dir, &depot, "proton-2", Kind::Package);
    same(&two, &dir.join("proton-2/current"));
    assert_eq!(
        inode(&shared),
        inode(&dir.join("proton-2/current/data/a.pak"))
    );
    let after = std::fs::metadata(&shared)
        .and_then(|m| m.modified())
        .expect("mtime");
    assert_eq!(after, written);
}
