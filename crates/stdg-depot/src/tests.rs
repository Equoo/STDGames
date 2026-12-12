use std::collections::HashSet;

use super::*;

fn noise(seed: &str, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    blake3::Hasher::new()
        .update(seed.as_bytes())
        .finalize_xof()
        .fill(&mut out);
    out
}

fn chunks(data: &[u8]) -> Vec<ChunkRef> {
    chunk_reader(data, |_, _| Ok(())).expect("chunk").1
}

#[test]
fn an_insert_only_changes_the_chunks_around_it() {
    let before = noise("a", 8 << 20);
    let mut after = before.clone();
    after.splice(3 << 20..3 << 20, b"patched in".iter().copied());
    let (old, new) = (chunks(&before), chunks(&after));
    assert!(old.len() > 3);
    let old_ids: HashSet<Id> = old.iter().map(|c| c.id).collect();
    let fresh = new.iter().filter(|c| !old_ids.contains(&c.id)).count();
    assert!(fresh <= 2, "{fresh} new chunks");
    assert_eq!(
        new.iter().map(|c| u64::from(c.size)).sum::<u64>(),
        after.len() as u64
    );
}

#[test]
fn packed_chunks_are_checked() {
    let raw = noise("b", 1000);
    let chunk = ChunkRef {
        id: Id::of(&raw),
        size: 1000,
    };
    assert_eq!(
        unpack(&pack(&raw).expect("pack"), &chunk).expect("unpack"),
        raw
    );
    let other = ChunkRef {
        id: Id::of(b"x"),
        size: 1000,
    };
    assert!(unpack(&pack(&raw).expect("pack"), &other).is_err());
}

#[test]
fn ids_round_trip_as_hex() {
    let id = Id::of(b"hello");
    assert_eq!(id.to_string().parse::<Id>().expect("parse"), id);
    assert!("zz".parse::<Id>().is_err());
}

#[test]
fn scan_lists_files_links_and_empty_dirs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join("data/empty")).expect("mkdir");
    std::fs::write(root.join("data/big.pak"), noise("c", 3 << 20)).expect("write");
    std::fs::write(root.join("game"), b"#!/bin/sh\n").expect("write");
    std::fs::write(root.join("copy.pak"), noise("c", 3 << 20)).expect("write");
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(root.join("game"), mode).expect("chmod");
    std::os::unix::fs::symlink("data/big.pak", root.join("link")).expect("symlink");

    let seen = std::sync::Mutex::new(Vec::new());
    let m = scan(root, "g", "1", 3, &|c, raw| {
        verify(c, raw)?;
        seen.lock().expect("lock").push(c.id);
        Ok(())
    })
    .expect("scan");
    let paths: Vec<&str> = m.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["copy.pak", "data/big.pak", "game"]);
    assert!(m.files[2].executable && !m.files[0].executable);
    assert_eq!(
        m.links,
        [Link {
            path: "link".into(),
            target: "data/big.pak".into()
        }]
    );
    assert_eq!(m.dirs, ["data/empty"]);
    // The two identical files share their chunks.
    assert_eq!(m.unique_chunks().len(), m.files[0].chunks.len() + 1);
    assert_eq!(
        seen.lock().expect("lock").len(),
        m.files.iter().map(|f| f.chunks.len()).sum::<usize>()
    );

    let bytes = m.to_bytes();
    assert_eq!(Manifest::from_bytes(&bytes, &m.id()).expect("parse"), m);
    assert!(Manifest::from_bytes(&bytes, &Id::of(b"other")).is_err());
}

#[test]
fn unsafe_manifests_are_refused() {
    for path in ["", "/etc/passwd", "a/../b", "a//b", "./a", "a\\b"] {
        assert!(check_path(path).is_err(), "{path:?}");
    }
    let m = Manifest {
        game: "g".into(),
        version: "1".into(),
        files: vec![FileEntry {
            path: "lib/x".into(),
            size: 0,
            executable: false,
            chunks: vec![],
        }],
        links: vec![Link {
            path: "lib".into(),
            target: "/etc".into(),
        }],
        dirs: vec![],
    };
    assert!(m.validate().is_err());
}
