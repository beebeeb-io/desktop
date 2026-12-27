//! 0.9.7: two shares whose rows have one place, on a real sync root: the identities are read from placeholders, and the
//! follow pass and the placeholder pass bring every entry to its row's place.

use super::*;
use crate::engine_bridge::{folder_for_tests, share_folders};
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
    r.bridge.separate_shares(&[SECOND, FIRST], &share_folders(r.bridge.db())).unwrap();
    assert_eq!(r.path(SECOND), BUDGET, "an ordinary file is in it");
    assert!(ordinary.exists());

    std::fs::remove_file(&ordinary).unwrap();
    r.bridge.separate_shares(&[SECOND, FIRST], &share_folders(r.bridge.db())).unwrap();
    assert_eq!((r.path(FIRST).as_str(), r.path(SECOND).as_str()), (BUDGET, ITS_OWN));
    let mut memo = populate::PlacedMemo::default();
    for _ in 0..8 {
        populate_placeholders(r.bridge.db(), &r.root, &mut memo);
        r.bridge.db().test_execute("UPDATE moved_places SET retry_at = 0").unwrap();
        follow_places::follow_for(&r.bridge, &r.root);
    }
    assert!(!r.bridge.db().any_moved_place().unwrap());
    for id in [FIRST, SECOND, "file-1", "file-2", "old-1", "old-2", "deep-1", "deep-2"] {
        assert_eq!(entry_identity_at(&r.root.join(r.path(id))), EntryIdentity::Names(id.into()), "{id}");
    }
}
