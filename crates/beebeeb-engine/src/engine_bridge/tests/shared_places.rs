//! 0.9.7: two shares with one name on a PC where the container is on disk: which share has which folder, by what the
//! folders say of themselves (`engine_bridge/share_places.rs`, `state_db/share_places.rs`).

use super::*;
use crate::follow_places::{Disk, Renamed, Seen};
use crate::unknown_check::identity_for_tests;
use std::cell::RefCell;
use std::collections::BTreeMap;

const FIRST: &str = "4a823d35-3ae2-4fc7-8266-76209640a001";
const SECOND: &str = "4a823d35-3ae2-4fc7-8266-76209640a002";
const BUDGET: &str = "Shared with me/Budget";
const ITS_OWN: &str = "Shared with me/Budget (a002)";

struct Pc {
    server: VersionedServerMock,
    bridge: EngineBridge,
    root: PathBuf,
    temp: tempfile::TempDir,
}

impl Pc {
    /// A PC whose sync folder was walked once.
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir_all(root.join("Shared with me")).unwrap();
        crate::engine_bridge::share_places::folder_for_tests::set(&root);
        let server = VersionedServerMock::start();
        let bridge = test_bridge_with_api(&temp.path().join("state.db"), server.base_url.clone(), [111u8; 32]);
        bridge.db.set_sync_cursor(1).unwrap();
        bridge.db.full_walk_ended(true).unwrap();
        Self { server, bridge, root, temp }
    }

    /// The list of shares has these folders.
    fn shared(&self, ids: &[&str]) {
        let invites: Vec<_> = ids
            .iter()
            .map(|id| serde_json::json!({ "status": "approved", "id": format!("invite-{id}"), "file_id": id, "is_folder_share": true, "can_write": true }))
            .collect();
        self.server.state.lock().unwrap().incoming_invites = Some(serde_json::json!({ "invites": invites }));
    }

    async fn refresh(&self) {
        self.bridge.refresh_shared_roots().await.unwrap();
    }

    fn row(&self, id: &str, path: &str, parent: Option<&str>, share: &str, kind: ItemKind, status: FileStatus) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status,
            size_bytes: 5,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind.clone(),
        };
        let change = |contract: &mut FileContractState| {
            contract.namespace = Namespace::SharedWithMe;
            contract.parent_id = parent.map(str::to_string);
            contract.shared_root_id = Some(share.into());
            contract.permission_bits = i64::MAX;
            contract.item_kind = kind;
            contract.current_version = 1;
        };
        self.bridge.db.upsert_file_with_contract(&entry, change).unwrap();
    }

    fn folder(&self, id: &str, path: &str, parent: Option<&str>, share: &str) {
        self.row(id, path, parent, share, ItemKind::Folder, FileStatus::Local);
    }

    fn file(&self, id: &str, path: &str, parent: &str, share: &str, status: FileStatus) {
        self.row(id, path, Some(parent), share, ItemKind::File, status);
    }

    /// The folder at `rel` names `id`.
    fn dir(&self, rel: &str, id: &str) {
        std::fs::create_dir_all(self.root.join(rel)).unwrap();
        identity_for_tests::names(&self.root.join(rel), id);
    }

    /// The file at `rel` names `id`, or is an ordinary one.
    fn put(&self, rel: &str, id: Option<&str>) -> PathBuf {
        let path = self.root.join(rel);
        std::fs::write(&path, b"hello").unwrap();
        if let Some(id) = id {
            identity_for_tests::names(&path, id);
        }
        path
    }

    /// Two shares called "Budget" with one folder here, which is the first one's. Each has a file and a folder "Old"; the
    /// folder "Old" on disk is the second one's, and has a file of each in it.
    fn two_in_one_place(&self) {
        for (share, n) in [(FIRST, 1), (SECOND, 2)] {
            self.folder(share, BUDGET, None, share);
            self.file(&format!("file-{n}"), &format!("{BUDGET}/{n}.txt"), share, share, FileStatus::Local);
            self.folder(&format!("old-{n}"), &format!("{BUDGET}/Old"), Some(share), share);
            let old = format!("old-{n}");
            self.file(&format!("deep-{n}"), &format!("{BUDGET}/Old/{n}.txt"), &old, share, FileStatus::Local);
        }
        self.file("online", &format!("{BUDGET}/online.txt"), SECOND, SECOND, FileStatus::CloudOnly);
        self.dir(BUDGET, FIRST);
        self.dir(&format!("{BUDGET}/Old"), "old-2");
        for n in [1, 2] {
            self.put(&format!("{BUDGET}/{n}.txt"), Some(&format!("file-{n}")));
            self.put(&format!("{BUDGET}/Old/{n}.txt"), Some(&format!("deep-{n}")));
        }
        self.shared(&[SECOND, FIRST]);
    }

    fn path(&self, id: &str) -> String {
        self.bridge.db.get_file(id).unwrap().unwrap().path
    }

    /// Where the entry of `id` is.
    fn at(&self, id: &str) -> String {
        self.bridge.db.disk_path_of(id, &self.path(id)).unwrap()
    }

    fn together(&self) -> bool {
        self.path(FIRST) == self.path(SECOND)
    }

    fn why(&self, path: &Path) -> Option<NotSentHere> {
        assert!(self.bridge.classify_local_path(&self.root, path).is_none(), "it is not sent");
        not_sent_here::listed_why(path)
    }

    fn queue(&self, op_id: &str, file_id: &str) {
        let op = PendingOperation {
            op_id: op_id.into(),
            kind: OperationKind::UploadVersion,
            file_id: Some(file_id.into()),
            parent_id: None,
            target_path: None,
            metadata_json: None,
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 8,
            next_retry_at: i64::MAX,
            last_error: None,
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        };
        self.bridge.db.enqueue_operation(&op).unwrap();
    }
}

/// The sync folder as the follow pass sees it: the item each entry names, by its path.
struct Entries(RefCell<BTreeMap<String, String>>);

impl Disk for Entries {
    fn seen(&self, rel: &str) -> Seen {
        self.0.borrow().get(rel).map_or(Seen::Nothing, |id| Seen::Names(id.clone()))
    }
    fn spelled(&self, rel: &str) -> bool {
        self.0.borrow().contains_key(rel)
    }
    fn rename(&self, from: &str, to: &str, is_it: &dyn Fn(&Seen) -> bool) -> Renamed {
        if !is_it(&self.seen(from)) {
            return Renamed::Gone;
        }
        let folder = to.rsplit_once('/').map_or("", |(folder, _)| folder);
        if folder != "Shared with me" && !self.spelled(folder) {
            return Renamed::NoFolder;
        }
        if self.spelled(to) {
            return Renamed::Taken;
        }
        let mut entries = self.0.borrow_mut();
        let all = std::mem::take(&mut *entries);
        *entries = all
            .into_iter()
            .map(|(rel, id)| match rel.strip_prefix(from) {
                Some(below) if below.is_empty() || below.starts_with('/') => (format!("{to}{below}"), id),
                _ => (rel, id),
            })
            .collect();
        Renamed::Done
    }
    fn let_go(&self, _row: &FileEntry) -> bool {
        true
    }
}

#[tokio::test]
async fn two_shares_at_one_place_get_a_place_each_and_their_files_follow() {
    let pc = Pc::new();
    pc.two_in_one_place();
    pc.refresh().await;

    assert_eq!(pc.path(FIRST), BUDGET, "the folder on disk names it");
    assert_eq!(pc.path(SECOND), ITS_OWN);
    assert_eq!(pc.path("deep-2"), format!("{ITS_OWN}/Old/2.txt"));
    // Its folder is made anew, and until they are moved its files are where they were.
    assert_eq!(pc.at(SECOND), ITS_OWN);
    assert_eq!(pc.bridge.db.get_file(SECOND).unwrap().unwrap().status, FileStatus::CloudOnly);
    assert_eq!(pc.at("file-2"), format!("{BUDGET}/2.txt"));
    assert_eq!(pc.at("deep-2"), format!("{BUDGET}/Old/2.txt"));
    assert_eq!(pc.at("deep-1"), format!("{BUDGET}/Old/1.txt"));
    assert_eq!(pc.at("online"), format!("{ITS_OWN}/online.txt"), "it only gets an entry there");
    assert!(pc.bridge.db.moved_place("file-1").unwrap().is_none());

    // After a stop: the rows and the lines are on disk together.
    let db = StateDb::open(pc.temp.path().join("state.db")).unwrap();
    let mut here = BTreeMap::from([(BUDGET.to_string(), FIRST.to_string())]);
    for id in ["file-1", "file-2", "old-2", "deep-1", "deep-2"] {
        here.insert(pc.at(id), id.to_string());
    }
    let disk = Entries(RefCell::new(here));
    for now in 0..8 {
        crate::follow_places::follow(&db, &disk, now * 1_000, &|| false).unwrap();
        // The placeholder pass: folders that are only online and have no entry, where nothing is in the way.
        for id in [SECOND, "old-1"] {
            let row = db.get_file(id).unwrap().unwrap();
            if db.moved_place(id).unwrap().is_none() && !disk.spelled(&row.path) {
                disk.0.borrow_mut().insert(row.path, id.to_string());
            }
        }
    }
    assert!(!db.any_moved_place().unwrap(), "every entry is at its row's place");
    for id in [FIRST, SECOND, "file-1", "file-2", "old-1", "old-2", "deep-1", "deep-2"] {
        assert_eq!(disk.seen(&db.get_file(id).unwrap().unwrap().path), Seen::Names(id.into()), "{id}");
    }

    // And it stays so.
    pc.refresh().await;
    assert_eq!((pc.path(FIRST).as_str(), pc.path(SECOND).as_str()), (BUDGET, ITS_OWN));
    drop(pc.server.finish());
}

#[tokio::test]
async fn an_ordinary_file_keeps_two_shares_together_and_is_not_sent() {
    let pc = Pc::new();
    pc.two_in_one_place();
    let new = pc.put(&format!("{BUDGET}/Old/new.txt"), None);
    // A change of a file that is there goes on: its identity says whose it is. (Before the refresh: this list
    // has no keys, and a share whose keys do not open holds its changes.)
    let edited = pc.root.join(BUDGET).join("2.txt");
    let hash = "0".repeat(64);
    let mut contract = pc.bridge.db.get_file_contract_state("file-2").unwrap().unwrap();
    contract.local_hash = Some(hash.clone());
    pc.bridge.db.set_file_contract_state(&contract).unwrap();
    pc.bridge.db.record_local_baseline("file-2", 1, &hash).unwrap();
    let edit = pc.bridge.classify_local_path(&pc.root, &edited).expect("an edit");
    assert_eq!(edit.file_id.as_deref(), Some("file-2"));

    std::fs::create_dir(pc.root.join(BUDGET).join("New folder")).unwrap();
    pc.refresh().await;
    assert!(pc.together());
    assert!(!pc.bridge.db.any_moved_place().unwrap(), "nothing is moved by a guess");
    assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
    assert_eq!(pc.bridge.ensure_local_folder(&pc.root, &pc.root.join(BUDGET).join("New folder")), None);

    // The next refresh finds one of the two still there, and the one after it none.
    std::fs::remove_file(&new).unwrap();
    pc.refresh().await;
    assert!(pc.together());
    std::fs::remove_dir(pc.root.join(BUDGET).join("New folder")).unwrap();
    std::fs::write(pc.root.join(BUDGET).join("desktop.ini"), b"").unwrap();
    pc.refresh().await;
    assert!(!pc.together());
    // From now on the folder is the first one's alone.
    let new = pc.put(&format!("{BUDGET}/new.txt"), None);
    let sent = pc.bridge.classify_local_path(&pc.root, &new).expect("a new file");
    assert_eq!(sent.parent_id.as_deref(), Some(FIRST));
    drop(pc.server.finish());
}

#[tokio::test]
async fn two_shares_wait_for_what_is_queued() {
    let pc = Pc::new();
    pc.two_in_one_place();
    pc.queue("edit", "deep-1");
    pc.refresh().await;
    assert!(pc.together());
    pc.bridge.db.test_execute("DELETE FROM operation_queue").unwrap();
    pc.bridge.db.test_execute("UPDATE files SET status = 'uploading' WHERE file_id = 'file-2'").unwrap();
    pc.refresh().await;
    assert!(pc.together());
    pc.bridge.db.test_execute("UPDATE files SET status = 'local' WHERE file_id = 'file-2'").unwrap();
    pc.refresh().await;
    assert!(!pc.together());
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_folder_that_names_neither_share_separates_nothing() {
    for folder in [Some("ended"), None] {
        let pc = Pc::new();
        pc.two_in_one_place();
        match folder {
            Some(id) => identity_for_tests::names(&pc.root.join(BUDGET), id),
            None => identity_for_tests::unreadable(&pc.root.join(BUDGET)),
        }
        pc.refresh().await;
        assert!(pc.together());
        assert!(!pc.bridge.db.any_moved_place().unwrap());
        let new = pc.put(&format!("{BUDGET}/new.txt"), None);
        assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
        drop(pc.server.finish());
    }
}

/// A write that fails half way leaves the rows and the lines as they were.
#[tokio::test]
async fn a_separation_that_stops_changes_nothing() {
    let pc = Pc::new();
    pc.two_in_one_place();
    pc.bridge
        .db
        .test_execute(
            "CREATE TRIGGER full BEFORE INSERT ON moved_places WHEN NEW.file_id = 'deep-1'
             BEGIN SELECT RAISE(ABORT, 'full'); END",
        )
        .unwrap();
    assert!(pc.bridge.refresh_shared_roots().await.is_err());
    assert!(pc.together());
    assert_eq!(pc.path("deep-2"), format!("{BUDGET}/Old/2.txt"));
    assert!(!pc.bridge.db.any_moved_place().unwrap());
    pc.bridge.db.test_execute("DROP TRIGGER full").unwrap();
    pc.refresh().await;
    assert!(!pc.together());
    drop(pc.server.finish());
}

/// The folder of a share that ended stays while a file in it was not sent. Whatever has its place by the rows, nothing in
/// it is that one's.
#[tokio::test]
async fn what_is_in_the_folder_of_another_item_is_not_sent() {
    let pc = Pc::new();
    pc.dir(BUDGET, FIRST);
    pc.dir(&format!("{BUDGET}/Old"), "old-1");
    let new = pc.put(&format!("{BUDGET}/new.txt"), None);
    let deep = pc.put(&format!("{BUDGET}/Old/new.txt"), None);
    let same = pc.put(&format!("{BUDGET}/online.txt"), None);
    pc.folder(SECOND, BUDGET, None, SECOND);
    pc.folder("old-2", &format!("{BUDGET}/Old"), Some(SECOND), SECOND);
    pc.file("online", &format!("{BUDGET}/online.txt"), SECOND, SECOND, FileStatus::CloudOnly);
    for path in [&new, &deep, &same] {
        assert_eq!(pc.why(path), Some(NotSentHere::NoFolder));
        assert!(path.exists());
    }
    for dir in [BUDGET.to_string(), format!("{BUDGET}/Old")] {
        assert!(matches!(folder_at(&pc.bridge.db, &pc.root, &pc.root.join(dir)), ParentFolder::Unknown));
    }
    // The share's own folder is its place.
    pc.dir(BUDGET, SECOND);
    assert!(matches!(folder_at(&pc.bridge.db, &pc.root, &pc.root.join(BUDGET)), ParentFolder::Live(id) if id == SECOND));
    drop(pc.server.finish());
}

/// Without its keys a new share is called "Encrypted folder" with the end of its id.
const NEW: &str = "Shared with me/Encrypted folder (a002)";

#[tokio::test]
async fn a_new_share_gets_no_place_that_another_folder_has() {
    for item in [Some("ended"), None] {
        let pc = Pc::new();
        std::fs::create_dir(pc.root.join(NEW)).unwrap();
        if let Some(item) = item {
            identity_for_tests::names(&pc.root.join(NEW), item);
        }
        pc.shared(&[SECOND]);
        pc.refresh().await;
        assert_eq!(pc.path(SECOND), format!("{NEW} (a002)"));
        pc.refresh().await;
        assert_eq!(pc.path(SECOND), format!("{NEW} (a002)"), "it keeps it");
        drop(pc.server.finish());
    }
}

#[tokio::test]
async fn a_share_without_a_row_is_where_its_folder_is() {
    let pc = Pc::new();
    // The one that has the plain name's place, and one whose folder has another name than its row gets.
    pc.dir(NEW, SECOND);
    pc.dir(BUDGET, FIRST);
    pc.shared(&[SECOND, FIRST]);
    pc.refresh().await;
    assert_eq!(pc.path(SECOND), NEW);
    assert!(pc.bridge.db.moved_place(SECOND).unwrap().is_none());
    assert_eq!(pc.path(FIRST), "Shared with me/Encrypted folder (a001)");
    assert_eq!(pc.at(FIRST), BUDGET, "its folder follows, and its name here is not sent");
    let found = entry_found(
        &pc.bridge.db,
        &pc.root,
        &pc.root.join(BUDGET),
        &crate::unknown_check::EntryIdentity::Names(FIRST.into()),
    );
    assert!(matches!(found, Ok(EntryFound::InPlace(_))));
    drop(pc.server.finish());
}

#[tokio::test]
async fn no_new_share_is_placed_while_the_sync_folder_cannot_be_read() {
    let pc = Pc::new();
    pc.folder(FIRST, BUDGET, None, FIRST);
    pc.shared(&[SECOND, FIRST]);
    std::fs::remove_dir_all(&pc.root).unwrap();
    pc.refresh().await;
    assert!(pc.bridge.db.get_file(SECOND).unwrap().is_none());
    assert_eq!(pc.path(FIRST), BUDGET);
    assert!(!pc.bridge.db.shares_were_listed().unwrap());

    std::fs::create_dir_all(&pc.root).unwrap();
    pc.refresh().await;
    assert_eq!(pc.path(SECOND), NEW);
    assert!(pc.bridge.db.shares_were_listed().unwrap());
    drop(pc.server.finish());
}

#[tokio::test]
async fn what_is_in_a_share_with_a_folder_elsewhere_stays_as_it_is() {
    let pc = Pc::new();
    for share in [FIRST, SECOND] {
        pc.folder(share, BUDGET, None, share);
    }
    pc.dir(BUDGET, FIRST);
    pc.shared(&[SECOND, FIRST]);
    // The second one has its own folder under another name, with a file that is on this PC.
    let elsewhere = "Shared with me/Old name";
    pc.bridge.db.set_moved_place(SECOND, None, elsewhere).unwrap();
    pc.dir(elsewhere, SECOND);
    pc.file("there", &format!("{BUDGET}/there.txt"), SECOND, SECOND, FileStatus::Local);
    pc.put(&format!("{elsewhere}/there.txt"), Some("there"));
    // And the first one a file here that has no entry.
    pc.file("gone", &format!("{BUDGET}/gone.txt"), FIRST, FIRST, FileStatus::Local);
    pc.refresh().await;

    assert_eq!((pc.path(FIRST).as_str(), pc.path(SECOND).as_str()), (BUDGET, ITS_OWN));
    assert_eq!(pc.at("there"), format!("{elsewhere}/there.txt"));
    let status = |id: &str| pc.bridge.db.get_file(id).unwrap().unwrap().status;
    assert_eq!(status("there"), FileStatus::Local, "its folder was not read");
    assert_eq!(status("gone"), FileStatus::CloudOnly);
    drop(pc.server.finish());
}

#[tokio::test]
async fn the_list_of_shares_is_in_once_what_is_in_them_was_asked_for() {
    // The keys of `tests/shared.rs`. This server has no answer about the folder.
    let share = "0bb0f451-986d-43e0-bbef-f1e8acb27a01";
    for folder_here in [true, false] {
        let mut pc = Pc::new();
        pc.bridge = test_bridge_with_api(&pc.temp.path().join("other.db"), pc.server.base_url.clone(), [0x22u8; 32]);
        if folder_here {
            pc.dir(BUDGET, share);
        }
        pc.server.state.lock().unwrap().incoming_invites = Some(serde_json::json!({ "invites": [{
            "status": "approved", "id": "invite", "file_id": share, "is_folder_share": true,
            "sender_public_key": "zr4yc0fCIWlQgKPrOGWQG25jB3Kbm13rDDezBBz61Uc=",
            "encrypted_folder_key":
                "PVZ8a7JfzaV/m2p53h33xsIHsXtwaFmfcttbly6GoKnRVlnh8V5LbXiwCGFLbZhNLskOuwJX0NJQ3UzJ",
        }]}));
        pc.refresh().await;
        assert!(pc.bridge.db.get_file(share).unwrap().is_some());
        assert_eq!(pc.bridge.db.shares_were_listed().unwrap(), !folder_here);
        drop(pc.server.finish());
    }
}
