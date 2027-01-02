//! `walk` tests: which entries the enumeration walk visits, skips and refuses
//! to follow.

use super::*;

/// Collect every regular file the enumeration scan's [`walk_dir`] visits,
/// as paths relative to `root` with '/'-separators, so assertions read
/// naturally regardless of platform separator.
fn walked_rel(root: &std::path::Path) -> HashSet<String> {
    let mut found: HashSet<String> = HashSet::new();
    walk_dir(root, root, 0, &mut |_dir, _stamp| {}, &mut |p, _meta| {
        let rel = p.strip_prefix(root).unwrap();
        let joined = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        found.insert(joined);
    });
    found
}

#[test]
fn walk_visits_nested_files_and_skips_engine_internals() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // User files: one at the root, one nested two levels deep.
    fs::write(root.join("top.txt"), b"hello").unwrap();
    fs::create_dir_all(root.join("docs").join("sub")).unwrap();
    fs::write(root.join("docs").join("a.txt"), b"a").unwrap();
    fs::write(root.join("docs").join("sub").join("b.txt"), b"b").unwrap();

    // Engine-internal: the state dir + lock file must NOT be visited.
    fs::create_dir_all(root.join(".beebeeb")).unwrap();
    fs::write(root.join(".beebeeb").join("state.db"), b"db").unwrap();
    fs::write(root.join(".beebeeb-sync.lock"), b"lock").unwrap();

    let found = walked_rel(root);

    assert!(found.contains("top.txt"), "root-level file should be visited");
    assert!(found.contains("docs/a.txt"), "nested file should be visited");
    assert!(found.contains("docs/sub/b.txt"), "deeply-nested file should be visited");
    assert!(
        !found.iter().any(|p| p.contains(".beebeeb")),
        "no .beebeeb/* path may be visited, got: {found:?}"
    );
    assert!(
        !found.contains(".beebeeb-sync.lock"),
        "the lock file must never be visited"
    );
    assert_eq!(found.len(), 3, "exactly the three user files, got: {found:?}");
}

#[test]
fn walk_skips_empty_root() {
    let dir = tempfile::tempdir().unwrap();
    let found = walked_rel(dir.path());
    assert!(found.is_empty(), "an empty root yields no files");
}

#[cfg(unix)]
#[test]
fn walk_does_not_follow_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // A real file, plus a symlink pointing at an OUTSIDE directory. The walk
    // must not follow the link (no upload-through-link, no cycle risk).
    fs::write(root.join("real.txt"), b"x").unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), b"s").unwrap();
    symlink(outside.path(), root.join("link")).unwrap();

    let found = walked_rel(root);
    assert!(found.contains("real.txt"));
    assert!(
        !found.iter().any(|p| p.contains("secret") || p.starts_with("link")),
        "must not descend through a symlink, got: {found:?}"
    );
}

/// A sync folder on a new database, with the account's list in: a folder in the container when `share`.
fn on_a_new_database(share: bool) -> (tempfile::TempDir, std::path::PathBuf, EngineBridge) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir_all(root.join("Shared with me")).unwrap();
    if share {
        fs::create_dir(root.join("Shared with me/Budget")).unwrap();
        crate::unknown_check::identity_for_tests::names(&root.join("Shared with me/Budget"), "share");
    }
    let api = Arc::new(ApiClient::new("http://127.0.0.1:9".into(), "token".into(), [17u8; 32]));
    let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
    db.set_sync_cursor(1).unwrap();
    let bridge = EngineBridge::new(&crate::identity::TEST, db, api);
    (temp, root, bridge)
}

#[test]
fn a_walk_without_the_list_of_shares_ends_but_knows_no_places() {
    let (_temp, root, bridge) = on_a_new_database(true);
    let mut memo = ScanMemo::default();
    for _ in 0..UNREAD_WALKS_AGAIN {
        scan_tick(&bridge, &root, &mut memo, &mut NoFeed);
        assert!(memo.owe_full, "made again");
    }
    scan_tick(&bridge, &root, &mut memo, &mut NoFeed);
    assert!(!memo.owe_full, "not without end");
    assert!(memo.owe_shares && !bridge.db().places_known().unwrap());

    // Once the list is in, one more walk knows them. A folder it cannot read has as many walks as it has without the wait.
    bridge.db().note_shares_listed().unwrap();
    let folder = root.join("Shared with me");
    crate::unknown_check::identity_for_tests::unreadable(&folder);
    scan_tick(&bridge, &root, &mut memo, &mut NoFeed);
    assert!(memo.owe_full && !bridge.db().places_known().unwrap());
    crate::unknown_check::identity_for_tests::names(&folder, "no item here");
    scan_tick(&bridge, &root, &mut memo, &mut NoFeed);
    assert!(!memo.owe_shares && !memo.owe_full && bridge.db().places_known().unwrap());
}

#[test]
fn a_walk_that_saw_no_share_or_knew_the_places_waits_for_no_list() {
    let (_temp, root, bridge) = on_a_new_database(false);
    let mut memo = ScanMemo::default();
    scan_tick(&bridge, &root, &mut memo, &mut NoFeed);
    assert!(!memo.owe_full && !memo.owe_shares && bridge.db().places_known().unwrap());

    let (_temp, root, bridge) = on_a_new_database(true);
    bridge.db().full_walk_ended(true).unwrap();
    scan_tick(&bridge, &root, &mut memo, &mut NoFeed);
    assert!(!memo.owe_full && !memo.owe_shares);
}
