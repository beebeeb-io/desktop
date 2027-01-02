//! 0.9.7: two shares whose rows have one place, on a real sync root: the identities are read from placeholders, and the
//! follow pass and the placeholder pass bring every entry to its row's place.

use super::*;
use crate::engine_bridge::{SharesIn, folder_for_tests, share_folders, shares_in};
use crate::state_db::{FileEntry, FileStatus, ItemKind, Namespace, StateDb};
use crate::unknown_check::{EntryIdentity, entry_identity_at};

const FIRST: &str = "4a823d35-3ae2-4fc7-8266-76209640a001";
const SECOND: &str = "4a823d35-3ae2-4fc7-8266-76209640a002";
const BUDGET: &str = "Shared with me/Budget";
const ITS_OWN: &str = "Shared with me/Budget (a002)";

struct Root {
    root: std::path::PathBuf,
    bridge: EngineBridge,
    _temp: tempfile::TempDir,
}

impl Root {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir_all(root.join("Shared with me")).unwrap();
        crate::windows_cf::register_test_sync_root(&root).unwrap();
        folder_for_tests::set(&root);
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        db.set_sync_cursor(1).unwrap();
        db.full_walk_ended(true).unwrap();
        let api = Arc::new(crate::api_client::ApiClient::new("http://127.0.0.1:9".into(), "token".into(), [17u8; 32]));
        let bridge = EngineBridge::new(&crate::identity::TEST, db, api);
        Self { root, bridge, _temp: temp }
    }

    fn row(&self, id: &str, path: &str, parent: Option<&str>, share: &str, kind: ItemKind) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: if kind == ItemKind::File { 1234 } else { 0 },
            modified_at: 1_700_000_000,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind.clone(),
        };
        self.bridge
            .db()
            .upsert_file_with_contract(&entry, |contract| {
                contract.namespace = Namespace::SharedWithMe;
                contract.parent_id = parent.map(str::to_string);
                contract.shared_root_id = Some(share.into());
                contract.item_kind = kind;
                contract.current_version = 1;
                contract.permission_bits = i64::MAX;
            })
            .unwrap();
    }

    fn entry(&self, folder: &str, name: &str, id: &str, is_dir: bool) {
        let size = if is_dir { 0 } else { 1234 };
        assert!(placeholders::create_placeholder(&self.root.join(folder), id, name, size, 1_700_000_000, is_dir).unwrap());
    }

    fn path(&self, id: &str) -> String {
        self.bridge.db().get_file(id).unwrap().unwrap().path
    }

    /// The folder "Budget" is the first share's. `shares` have their rows there, and each has the file `<n>.txt` in it.
    fn in_one_folder(&self, shares: &[(&str, i32)]) {
        self.entry("Shared with me", "Budget", FIRST, true);
        for (share, n) in shares {
            self.row(share, BUDGET, None, share, ItemKind::Folder);
            self.row(&format!("file-{n}"), &format!("{BUDGET}/{n}.txt"), Some(share), share, ItemKind::File);
            self.entry(BUDGET, &format!("{n}.txt"), &format!("file-{n}"), false);
        }
    }

    /// What a refresh does with the folders: `list` are the shares in it, each with its owner's name for it.
    fn look(&self, list: &[(&str, &str)]) {
        let folders = share_folders(self.bridge.db());
        let known = self.bridge.note_shares_together(&folders).unwrap();
        let ids: Vec<&str> = list.iter().map(|(id, _)| *id).collect();
        let listed: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        self.bridge.separate_shares(&ids, &listed, &folders).unwrap();
        let names = list.iter().map(|(id, name)| (id.to_string(), Some(name.to_string()))).collect();
        self.bridge.settle_shares_together(&folders, &names, known).unwrap();
    }

    /// The placeholder pass and the follow pass, until each entry had its turn.
    fn follow(&self) {
        let mut memo = populate::PlacedMemo::default();
        for _ in 0..8 {
            populate_placeholders(self.bridge.db(), &self.root, &mut memo);
            self.bridge.db().test_execute("UPDATE moved_places SET retry_at = 0").unwrap();
            follow_places::follow_for(&self.bridge, &self.root);
        }
        assert!(!self.bridge.db().any_moved_place().unwrap());
    }

    fn is_at_its_place(&self, id: &str) {
        assert_eq!(entry_identity_at(&self.root.join(self.path(id))), EntryIdentity::Names(id.into()), "{id}");
    }

    fn put(&self, rel: &str) -> std::path::PathBuf {
        let path = self.root.join(rel);
        std::fs::write(&path, b"new").unwrap();
        path
    }

    fn is_sent(&self, path: &std::path::Path) -> bool {
        self.bridge.classify_local_path(&self.root, path).is_some()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        crate::windows_cf::unregister_any_sync_root(&self.root).unwrap();
    }
}

#[test]
fn the_entries_of_two_shares_with_one_name_come_to_a_place_each() {
    let r = Root::new();
    for (share, n) in [(FIRST, 1), (SECOND, 2)] {
        r.row(share, BUDGET, None, share, ItemKind::Folder);
        r.row(&format!("file-{n}"), &format!("{BUDGET}/{n}.txt"), Some(share), share, ItemKind::File);
        r.row(&format!("old-{n}"), &format!("{BUDGET}/Old"), Some(share), share, ItemKind::Folder);
        let old = format!("old-{n}");
        r.row(&format!("deep-{n}"), &format!("{BUDGET}/Old/{n}.txt"), Some(&old), share, ItemKind::File);
    }
    r.entry("Shared with me", "Budget", FIRST, true);
    r.entry(BUDGET, "Old", "old-2", true);
    for n in [1, 2] {
        r.entry(BUDGET, &format!("{n}.txt"), &format!("file-{n}"), false);
        r.entry(&format!("{BUDGET}/Old"), &format!("{n}.txt"), &format!("deep-{n}"), false);
    }

    let ordinary = r.root.join(BUDGET).join("new.txt");
    std::fs::write(&ordinary, b"new").unwrap();
    r.look(&[(SECOND, "Budget"), (FIRST, "Budget")]);
    assert_eq!(r.path(SECOND), BUDGET, "an ordinary file is in it");
    assert!(ordinary.exists());

    std::fs::remove_file(&ordinary).unwrap();
    r.look(&[(SECOND, "Budget"), (FIRST, "Budget")]);
    assert_eq!((r.path(FIRST).as_str(), r.path(SECOND).as_str()), (BUDGET, ITS_OWN));
    r.follow();
    for id in [FIRST, SECOND, "file-1", "file-2", "old-1", "old-2", "deep-1", "deep-2"] {
        r.is_at_its_place(id);
    }
}

#[test]
fn a_share_leaves_the_folder_of_an_ended_one_and_a_new_file_stays() {
    let r = Root::new();
    r.in_one_folder(&[(SECOND, 2)]);
    let ordinary = r.put(&format!("{BUDGET}/new.txt"));
    r.look(&[(SECOND, "Budget")]);
    assert_eq!(r.path(SECOND), ITS_OWN);
    r.follow();
    r.is_at_its_place(SECOND);
    r.is_at_its_place("file-2");
    assert!(ordinary.exists());
    assert!(!r.is_sent(&ordinary));

    // The ended share is back: the file is still sent to nobody, until it was taken out.
    r.row(FIRST, BUDGET, None, FIRST, ItemKind::Folder);
    r.look(&[(SECOND, "Budget"), (FIRST, "Budget")]);
    assert_eq!(shares_in(r.bridge.db(), &r.root, BUDGET).unwrap(), SharesIn::Several);
    assert!(!r.is_sent(&ordinary));
    std::fs::remove_file(&ordinary).unwrap();
    r.look(&[(SECOND, "Budget"), (FIRST, "Budget")]);
    assert_eq!(shares_in(r.bridge.db(), &r.root, BUDGET).unwrap(), SharesIn::One);
    assert!(r.is_sent(&r.put(&format!("{BUDGET}/new.txt"))));
}

#[test]
fn a_new_file_in_the_folder_of_two_shares_stays_unsent_when_an_owner_renames_one() {
    let r = Root::new();
    r.in_one_folder(&[(FIRST, 1), (SECOND, 2)]);
    r.put(&format!("{BUDGET}/new.txt"));
    r.look(&[(FIRST, "Budget"), (SECOND, "Budget")]);
    assert_eq!(r.path(SECOND), BUDGET);

    r.row(FIRST, "Shared with me/Plan", None, FIRST, ItemKind::Folder);
    r.row("file-1", "Shared with me/Plan/1.txt", Some(FIRST), FIRST, ItemKind::File);
    follow_places::follow_for(&r.bridge, &r.root);
    r.is_at_its_place(FIRST);
    let ordinary = r.root.join("Shared with me/Plan/new.txt");
    assert!(ordinary.exists(), "it is still in the folder it was put in");
    r.look(&[(FIRST, "Plan"), (SECOND, "Budget")]);
    assert!(!r.is_sent(&ordinary));

    std::fs::remove_file(&ordinary).unwrap();
    r.look(&[(FIRST, "Plan"), (SECOND, "Budget")]);
    assert!(r.is_sent(&r.put("Shared with me/Plan/new.txt")));
}

#[test]
fn in_a_new_database_a_new_file_in_a_folder_with_the_name_of_two_shares_is_not_sent() {
    let r = Root::new();
    r.bridge.db().test_execute("DELETE FROM sync_state WHERE key = 'places_known'").unwrap();
    r.entry("Shared with me", "Budget", FIRST, true);
    let ordinary = r.put(&format!("{BUDGET}/new.txt"));
    let folders = share_folders(r.bridge.db());
    let known = r.bridge.note_shares_together(&folders).unwrap();
    // The rows of the list, as a refresh writes them.
    r.row(FIRST, BUDGET, None, FIRST, ItemKind::Folder);
    r.row(SECOND, ITS_OWN, None, SECOND, ItemKind::Folder);
    assert!(!r.is_sent(&ordinary));
    let names = [FIRST, SECOND].map(|id| (id.to_string(), Some("Budget".to_string()))).into();
    r.bridge.settle_shares_together(&folders, &names, known).unwrap();
    assert_eq!(shares_in(r.bridge.db(), &r.root, BUDGET).unwrap(), SharesIn::Several);
    assert!(!r.is_sent(&ordinary));

    std::fs::remove_file(&ordinary).unwrap();
    r.look(&[(FIRST, "Budget"), (SECOND, "Budget")]);
    assert!(r.is_sent(&r.put(&format!("{BUDGET}/new.txt"))));
}
