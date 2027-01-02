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

    /// The file with the folders of several shares, beside the database.
    fn beside(&self) -> PathBuf {
        self.temp.path().join("state.db.shares-together")
    }

    /// The first share's folder is written down as one that two shares had.
    fn noted(&self) {
        self.bridge.db.change_shares_together(|together| {
            together.insert(FIRST.into(), true);
        }).unwrap();
        assert_eq!(std::fs::read_to_string(self.beside()).unwrap(), format!("{{\"{FIRST}\":true}}"));
    }

    /// A new `state.db` in the same folder, with the account's list in and no walk yet.
    fn new_database(&mut self) {
        let open = |name: &str| test_bridge_with_api(&self.temp.path().join(name), self.server.base_url.clone(), [111u8; 32]);
        // The old one is closed first: Windows removes no open file.
        let other = open("other.db");
        drop(std::mem::replace(&mut self.bridge, other));
        for name in ["state.db", "state.db-wal", "state.db-shm"] {
            let _ = std::fs::remove_file(self.temp.path().join(name));
        }
        assert!(!self.temp.path().join("state.db").exists());
        let new = open("state.db");
        self.bridge = new;
        self.bridge.db.set_sync_cursor(1).unwrap();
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
#[cfg_attr(target_os = "macos", ignore = "on a Mac a refresh gives each of the two its own place at once")]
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
#[cfg_attr(target_os = "macos", ignore = "on a Mac a refresh gives each of the two its own place at once")]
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
#[cfg_attr(target_os = "macos", ignore = "on a Mac a refresh gives each of the two its own place at once")]
async fn a_folder_that_cannot_be_read_separates_nothing() {
    let pc = Pc::new();
    pc.two_in_one_place();
    identity_for_tests::unreadable(&pc.root.join(BUDGET));
    pc.refresh().await;
    assert!(pc.together());
    assert!(!pc.bridge.db.any_moved_place().unwrap());
    let new = pc.put(&format!("{BUDGET}/new.txt"), None);
    assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
    drop(pc.server.finish());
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

fn several(pc: &Pc) -> SharesIn {
    shares_in(&pc.bridge.db, &pc.root, BUDGET).unwrap()
}

/// Whatever becomes of the rows of the two, a file that was put in their folder is sent to nobody while it is there.
#[tokio::test]
async fn a_file_in_the_folder_of_two_shares_stays_unsent_when_one_row_is_left() {
    for asked_first in [true, false] {
        let pc = Pc::new();
        pc.two_in_one_place();
        let new = pc.put(&format!("{BUDGET}/new.txt"), None);
        if asked_first {
            assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
        } else {
            pc.refresh().await;
        }
        // The other share ends.
        pc.shared(&[FIRST]);
        pc.refresh().await;
        assert!(pc.bridge.db.get_file(SECOND).unwrap().is_none());
        assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
        // After a start too.
        let again = StateDb::open(pc.temp.path().join("state.db")).unwrap();
        assert_eq!(shares_in(&again, &pc.root, BUDGET).unwrap(), SharesIn::Several);

        // Out of the folder it can be added again.
        std::fs::remove_file(&new).unwrap();
        pc.refresh().await;
        let new = pc.put(&format!("{BUDGET}/new.txt"), None);
        let sent = pc.bridge.classify_local_path(&pc.root, &new).expect("a new file");
        assert_eq!(sent.parent_id.as_deref(), Some(FIRST));
        drop(pc.server.finish());
    }
}

#[tokio::test]
async fn a_folder_of_two_shares_stays_one_under_another_name() {
    let pc = Pc::new();
    pc.two_in_one_place();
    pc.put(&format!("{BUDGET}/new.txt"), None);
    pc.refresh().await;
    // Its owner calls the first one otherwise, and its folder follows.
    let plan = "Shared with me/Plan";
    pc.folder(FIRST, plan, None, FIRST);
    pc.bridge.db.forget_moved_place(FIRST).unwrap();
    std::fs::rename(pc.root.join(BUDGET), pc.root.join(plan)).unwrap();
    identity_for_tests::names(&pc.root.join(plan), FIRST);
    pc.dir(BUDGET, SECOND);
    let new = pc.root.join(plan).join("new.txt");
    assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
    pc.refresh().await;
    assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
    // The other one's own folder is its alone.
    let other = pc.put(&format!("{BUDGET}/other.txt"), None);
    let sent = pc.bridge.classify_local_path(&pc.root, &other).expect("a new file");
    assert_eq!(sent.parent_id.as_deref(), Some(SECOND));
    drop(pc.server.finish());
}

/// A new database has no rows to say that two shares had a folder: the list and the folders do.
#[tokio::test]
async fn in_a_new_database_a_folder_with_the_name_of_two_shares_is_looked_through_first() {
    for (other, together) in [(Some(Some("budget")), true), (Some(Some("Plan")), false), (Some(None), true), (None, false)] {
        let pc = Pc::new();
        pc.bridge.db.test_execute("DELETE FROM sync_state WHERE key = 'places_known'").unwrap();
        pc.dir(BUDGET, FIRST);
        let new = pc.put(&format!("{BUDGET}/new.txt"), None);
        let folders = share_places::share_folders(&pc.bridge.db);
        let known = pc.bridge.note_shares_together(&folders).unwrap();
        assert!(!known, "neither the database nor a file beside it has the list");
        pc.folder(FIRST, BUDGET, None, FIRST);
        // Before the names are in nothing is said of it.
        assert_eq!(several(&pc), SharesIn::NotKnown);
        assert_eq!(pc.why(&new), None);

        let mut names = HashMap::from([(FIRST.to_string(), Some("Budget".to_string()))]);
        if let Some(name) = other {
            names.insert(SECOND.to_string(), name.map(str::to_string));
        }
        pc.bridge.settle_shares_together(&folders, &names, known).unwrap();
        if together {
            assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
            std::fs::remove_file(&new).unwrap();
            pc.bridge.settle_shares_together(&folders, &names, known).unwrap();
        }
        assert_eq!(several(&pc), SharesIn::One);
        drop(pc.server.finish());
    }
}

/// What the other share of the folder is by the time of the new database.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Other {
    Ended,
    CalledOtherwise,
    KeysDoNotOpen,
}

/// The file beside the database says it, whatever the list of shares says by then.
#[tokio::test]
async fn a_new_database_knows_the_folder_two_shares_had() {
    for (other, with_file) in [
        (Other::Ended, true),
        (Other::CalledOtherwise, true),
        (Other::KeysDoNotOpen, true),
        // Without the file a share whose name is not known may have the same one.
        (Other::KeysDoNotOpen, false),
    ] {
        let mut pc = Pc::new();
        pc.dir(BUDGET, FIRST);
        let new = pc.put(&format!("{BUDGET}/new.txt"), None);
        pc.noted();
        if !with_file {
            std::fs::remove_file(pc.beside()).unwrap();
        }
        pc.new_database();
        assert!(pc.bridge.classify_local_path(&pc.root, &new).is_none(), "its share has no row yet");
        // The keys of neither open in this list; a name this PC has a row for is known all the same.
        pc.shared(if other == Other::Ended { &[FIRST] } else { &[FIRST, SECOND] });
        if other == Other::CalledOtherwise {
            pc.folder(SECOND, "Shared with me/Plan", None, SECOND);
        }
        pc.refresh().await;
        assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares), "{other:?}, {with_file}");
        assert_eq!(several(&pc), SharesIn::Several);

        std::fs::remove_file(&new).unwrap();
        pc.refresh().await;
        assert_eq!(several(&pc), SharesIn::One, "{other:?}, {with_file}");
        assert_eq!(std::fs::read_to_string(pc.beside()).unwrap(), "{}");
        drop(pc.server.finish());
    }
}

#[tokio::test]
async fn a_share_that_stands_alone_takes_new_files_after_a_new_database() {
    let mut pc = Pc::new();
    pc.dir(BUDGET, FIRST);
    pc.folder(FIRST, BUDGET, None, FIRST);
    pc.shared(&[FIRST]);
    pc.refresh().await;
    assert_eq!(std::fs::read_to_string(pc.beside()).unwrap(), "{}", "no folder has several, and that is known");

    pc.new_database();
    // One more share, without a folder here, whose keys do not open.
    pc.shared(&[FIRST, SECOND]);
    pc.refresh().await;
    let new = pc.put(&format!("{BUDGET}/new.txt"), None);
    let sent = pc.bridge.classify_local_path(&pc.root, &new).expect("a new file");
    assert_eq!(sent.parent_id.as_deref(), Some(FIRST));
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_list_that_became_empty_does_not_come_back_from_the_file() {
    let pc = Pc::new();
    pc.noted();
    let old = std::fs::read_to_string(pc.beside()).unwrap();
    pc.bridge.db.change_shares_together(|together| together.clear()).unwrap();
    std::fs::write(pc.beside(), old).unwrap();
    pc.shared(&[]);
    pc.refresh().await;
    assert_eq!(std::fs::read_to_string(pc.beside()).unwrap(), "{}");
    assert!(pc.bridge.db.shares_together().unwrap().is_empty());
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_sign_out_takes_the_file_beside_the_database_along() {
    for windows in [true, false] {
        let mut pc = Pc::new();
        pc.noted();
        pc.bridge.db.change_shares_together(|together| {
            together.insert("shared with me/plan".into(), true);
        }).unwrap();
        let tmp = pc.temp.path().join("state.db.shares-together.tmp");
        std::fs::write(&tmp, "{").unwrap();
        if windows {
            pc.bridge.db.finish_windows_signout().unwrap();
        } else {
            pc.bridge.db.clear_account_data(false).unwrap();
        }
        assert!(!pc.beside().exists() && !tmp.exists());

        pc.new_database();
        pc.shared(&[]);
        pc.refresh().await;
        assert!(pc.bridge.db.shares_together().unwrap().is_empty());
        drop(pc.server.finish());
    }
}

/// The second share stands in the folder of one that ended, with a file of the person's and what is left of that share.
fn in_the_folder_of_an_ended_one(pc: &Pc) -> PathBuf {
    pc.dir(BUDGET, FIRST);
    pc.dir(&format!("{BUDGET}/Old"), "old-1");
    pc.folder(SECOND, BUDGET, None, SECOND);
    pc.folder("old-2", &format!("{BUDGET}/Old"), Some(SECOND), SECOND);
    pc.file("file-2", &format!("{BUDGET}/2.txt"), SECOND, SECOND, FileStatus::Local);
    pc.file("deep-2", &format!("{BUDGET}/Old/2.txt"), "old-2", SECOND, FileStatus::Local);
    pc.file("same", &format!("{BUDGET}/new.txt"), SECOND, SECOND, FileStatus::CloudOnly);
    pc.put(&format!("{BUDGET}/2.txt"), Some("file-2"));
    pc.put(&format!("{BUDGET}/Old/2.txt"), Some("deep-2"));
    pc.put(&format!("{BUDGET}/Old/1.txt"), Some("deep-1"));
    pc.shared(&[SECOND]);
    pc.put(&format!("{BUDGET}/new.txt"), None)
}

#[tokio::test]
async fn a_share_in_the_folder_of_an_ended_one_gets_its_own_and_the_rest_stays() {
    let pc = Pc::new();
    let new = in_the_folder_of_an_ended_one(&pc);
    pc.refresh().await;
    assert_eq!(pc.path(SECOND), ITS_OWN);
    assert_eq!(pc.at(SECOND), ITS_OWN);
    assert_eq!(pc.path("deep-2"), format!("{ITS_OWN}/Old/2.txt"));
    // Its own entries follow, each by its whole path: no folder there is its own.
    assert_eq!(pc.at("file-2"), format!("{BUDGET}/2.txt"));
    assert_eq!(pc.at("deep-2"), format!("{BUDGET}/Old/2.txt"));
    assert_eq!(pc.at("same"), format!("{ITS_OWN}/new.txt"));
    assert_eq!(pc.bridge.db.get_file("old-2").unwrap().unwrap().status, FileStatus::CloudOnly);
    // The person's file stays where it is and is sent to nobody, also when the ended share is back.
    assert!(new.exists());
    assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
    pc.shared(&[FIRST, SECOND]);
    pc.refresh().await;
    assert_eq!((pc.at(FIRST).as_str(), pc.path(SECOND).as_str()), (BUDGET, ITS_OWN));
    assert_eq!(pc.why(&new), Some(NotSentHere::TwoShares));
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_share_waits_in_the_folder_of_an_ended_one_for_what_is_not_certain() {
    // A save of its own file that is not sent, and a new file in a folder of its own, which would go along.
    for own_folder in [false, true] {
        let pc = Pc::new();
        in_the_folder_of_an_ended_one(&pc);
        let in_the_way = if own_folder {
            pc.dir(&format!("{BUDGET}/Old"), "old-2");
            // What is left of the ended share in it was not changed.
            std::fs::remove_file(pc.root.join(BUDGET).join("Old/1.txt")).unwrap();
            pc.put(&format!("{BUDGET}/Old/new.txt"), None)
        } else {
            pc.bridge.db.record_local_baseline("file-2", 1, &"0".repeat(64)).unwrap();
            identity_for_tests::ordinary(&pc.root.join(BUDGET).join("2.txt"))
        };
        pc.refresh().await;
        assert_eq!(pc.path(SECOND), BUDGET);
        assert!(!pc.bridge.db.any_moved_place().unwrap());
        std::fs::remove_file(&in_the_way).unwrap();
        pc.refresh().await;
        assert_eq!(pc.path(SECOND), ITS_OWN);
        drop(pc.server.finish());
    }
}

/// The delete, move or rename of an entry that names no live item says nothing of the row that has its name, where the
/// folder is not that row's share's.
#[tokio::test]
async fn an_entry_in_the_folder_of_another_share_is_never_an_item_by_its_name() {
    use crate::watcher::{ProtectionCheck, handle_delete_with, handle_rename_with};
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Folder {
        Ended,
        Several,
        Gone,
        ItsOwn,
    }
    for folder in [Folder::Ended, Folder::Several, Folder::Gone, Folder::ItsOwn] {
        for identity in [None, Some("gone")] {
            for moved in [false, true] {
                let pc = Pc::new();
                pc.dir(BUDGET, if folder == Folder::ItsOwn { SECOND } else { FIRST });
                pc.folder(SECOND, BUDGET, None, SECOND);
                if folder == Folder::Several {
                    pc.folder(FIRST, BUDGET, None, FIRST);
                }
                pc.file("same", &format!("{BUDGET}/new.txt"), SECOND, SECOND, FileStatus::Local);
                let path = pc.root.join(BUDGET).join("new.txt");
                if folder == Folder::Gone {
                    std::fs::remove_dir_all(pc.root.join(BUDGET)).unwrap();
                }
                if moved {
                    let to = pc.put("new.txt", identity);
                    handle_rename_with(&pc.bridge, &pc.root, &path, &to, identity, ProtectionCheck::Check).await;
                } else {
                    handle_delete_with(&pc.bridge, &pc.root, &path, identity, ProtectionCheck::Check);
                }
                let row = pc.bridge.db.get_file("same").unwrap().unwrap();
                let queued = pc.bridge.db.list_operations_for_file("same").unwrap().len();
                let what = format!("{folder:?} {identity:?} {moved}");
                assert_eq!(row.path, format!("{BUDGET}/new.txt"), "{what}");
                if folder == Folder::ItsOwn && !moved {
                    assert_eq!((row.status, queued), (FileStatus::Trashing, 1), "{what}");
                } else {
                    assert_eq!((row.status, queued), (FileStatus::Local, 0), "{what}");
                }
                drop(pc.server.finish());
            }
        }
    }
}

#[tokio::test]
async fn another_name_for_the_folder_of_an_ended_share_is_none_for_the_share_in_it() {
    use crate::watcher::{ProtectionCheck, handle_rename_with};
    let pc = Pc::new();
    pc.folder(SECOND, BUDGET, None, SECOND);
    pc.dir("Shared with me/Mine", FIRST);
    let (from, to) = (pc.root.join(BUDGET), pc.root.join("Shared with me/Mine"));
    handle_rename_with(&pc.bridge, &pc.root, &from, &to, Some(FIRST), ProtectionCheck::Check).await;
    assert_eq!(pc.path(SECOND), BUDGET);
    assert!(pc.bridge.db.list_operations_for_file(SECOND).unwrap().is_empty());
    drop(pc.server.finish());
}

/// Its owner deletes a file, and an ordinary file of the person's has its name in a folder that is not that share's.
#[tokio::test]
async fn a_file_of_the_person_stays_when_the_item_with_its_name_goes() {
    let pc = Pc::new();
    let new = in_the_folder_of_an_ended_one(&pc);
    let rows = pc.bridge.db.mark_subtree_trashing("same").unwrap();
    super::super::landing::remove_pruned_entries(&pc.bridge.db, &pc.root, &rows, &|_, _| LocalEntry::WhollyLocal);
    assert!(new.exists());
    assert_eq!(std::fs::read_dir(&pc.root).unwrap().count(), 1, "no copy of it was made");
    drop(pc.server.finish());
}

#[tokio::test]
async fn the_copy_of_an_entry_that_is_not_of_the_share_goes_to_the_top() {
    let pc = Pc::new();
    for (share, path) in [(FIRST, BUDGET), (SECOND, ITS_OWN)] {
        pc.folder(share, path, None, share);
        pc.dir(path, share);
    }
    pc.file("file-1", &format!("{BUDGET}/1.txt"), FIRST, FIRST, FileStatus::Local);
    pc.file("file-2", &format!("{ITS_OWN}/2.txt"), SECOND, SECOND, FileStatus::Local);
    for (name, item, beside) in [("1.txt", "file-1", true), ("2.txt", "file-2", false), ("3.txt", "gone", false)] {
        let place = pc.put(&format!("{BUDGET}/{name}"), Some(item));
        let (copy, _) = pc.bridge.copy_held_beside(&pc.root, &place, "PC", "10.00").expect("a copy");
        let dir = if beside { pc.root.join(BUDGET) } else { pc.root.clone() };
        assert_eq!(copy.parent(), Some(dir.as_path()), "{name}");
    }
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_share_leaves_the_folder_of_an_ended_one_that_still_has_a_row() {
    let pc = Pc::new();
    in_the_folder_of_an_ended_one(&pc);
    // It is not in the list any more, and has its row as this refresh begins; and a download of the other one's failed.
    pc.folder(FIRST, BUDGET, None, FIRST);
    pc.bridge.db.test_execute("UPDATE files SET status = 'error' WHERE file_id = 'file-2'").unwrap();
    pc.refresh().await;
    assert_eq!(pc.path(SECOND), ITS_OWN);
    assert_eq!(pc.at("file-2"), format!("{BUDGET}/2.txt"));
    drop(pc.server.finish());
}

/// A folder of the second share was not made here, as what is left of an older one has its name.
#[tokio::test]
async fn what_is_in_a_folder_that_still_names_a_gone_one_goes_along() {
    let pc = Pc::new();
    in_the_folder_of_an_ended_one(&pc);
    std::fs::remove_file(pc.root.join(BUDGET).join("Old/1.txt")).unwrap();
    pc.dir(&format!("{BUDGET}/Old"), "old-2");
    pc.dir(&format!("{BUDGET}/Old/In"), "gone");
    pc.folder("in-2", &format!("{BUDGET}/Old/In"), Some("old-2"), SECOND);
    pc.file("in-file", &format!("{BUDGET}/Old/In/2.txt"), "in-2", SECOND, FileStatus::Local);
    pc.put(&format!("{BUDGET}/Old/In/2.txt"), Some("in-file"));
    pc.refresh().await;
    assert_eq!(pc.path(SECOND), ITS_OWN);
    assert_eq!(pc.at("old-2"), format!("{BUDGET}/Old"));
    assert_eq!(pc.at("in-file"), format!("{BUDGET}/Old/In/2.txt"));
    drop(pc.server.finish());
}

/// The item was here once and came back while a file of the person's had its name: that file is no change of it.
#[tokio::test]
async fn a_file_with_the_name_of_an_item_that_was_here_is_not_its_change() {
    let pc = Pc::new();
    pc.two_in_one_place();
    let hash = "0".repeat(64);
    let mut contract = pc.bridge.db.get_file_contract_state("file-2").unwrap().unwrap();
    contract.local_hash = Some(hash.clone());
    pc.bridge.db.set_file_contract_state(&contract).unwrap();
    pc.bridge.db.record_local_baseline("file-2", 1, &hash).unwrap();
    let path = pc.root.join(BUDGET).join("2.txt");
    identity_for_tests::ordinary(&path);
    let save = pc.bridge.classify_local_path(&pc.root, &path).expect("a save over its placeholder");
    assert_eq!(save.file_id.as_deref(), Some("file-2"));
    pc.bridge.db.placeholder_is_gone("file-2").unwrap();
    assert_eq!(pc.why(&path), Some(NotSentHere::TwoShares));
    // What keeps the shares together is on the list, whatever its name.
    let left = pc.put(&format!("{BUDGET}/notes.txt~"), None);
    assert_eq!(pc.why(&left), Some(NotSentHere::TwoShares));
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_share_keeps_its_name_while_it_stands_in_the_folder_of_another() {
    let pc = Pc::new();
    pc.two_in_one_place();
    pc.put(&format!("{BUDGET}/new.txt"), None);
    let folders = share_places::share_folders(&pc.bridge.db);
    assert!(folders.is_anothers("budget", SECOND));
    assert!(!folders.is_anothers("Budget", FIRST));
    assert!(!folders.is_anothers("Plan", SECOND));
    drop(pc.server.finish());
}

#[tokio::test]
async fn the_last_share_leaves_an_ordinary_folder_that_several_had() {
    let pc = Pc::new();
    std::fs::create_dir_all(pc.root.join(BUDGET)).unwrap();
    identity_for_tests::ordinary(&pc.root.join(BUDGET));
    pc.folder(FIRST, BUDGET, None, FIRST);
    pc.file("file-1", &format!("{BUDGET}/1.txt"), FIRST, FIRST, FileStatus::Local);
    pc.put(&format!("{BUDGET}/1.txt"), Some("file-1"));
    let new = pc.put(&format!("{BUDGET}/new.txt"), None);
    let place = BUDGET.to_lowercase();
    pc.bridge.db.change_shares_together(|together| {
            together.insert(place, true);
        }).unwrap();
    let (folders, together) = (share_places::share_folders(&pc.bridge.db), pc.bridge.db.shares_together().unwrap());
    assert!(folders.is_of_several("Budget", &together));
    assert!(!folders.is_of_several("Plan", &together));

    pc.shared(&[FIRST]);
    pc.refresh().await;
    assert_eq!(pc.path(FIRST), format!("{BUDGET} (a001)"));
    assert_eq!(pc.path("file-1"), format!("{BUDGET} (a001)/1.txt"));
    assert!(new.exists());
    assert_ne!(pc.why(&new), None, "it is listed, and not sent");
    drop(pc.server.finish());
}

/// An ordinary folder in the folder of another share is not renamed as the item that has its name.
#[test]
fn an_ordinary_folder_in_the_folder_of_an_ended_share_is_not_moved() {
    struct OneFolder;
    impl Disk for OneFolder {
        fn seen(&self, rel: &str) -> Seen {
            match rel {
                BUDGET => Seen::Names(FIRST.into()),
                "Shared with me/Budget/Offers" => Seen::PlainFolder,
                _ => Seen::Nothing,
            }
        }
        fn spelled(&self, rel: &str) -> bool {
            self.seen(rel) != Seen::Nothing
        }
        fn rename(&self, _from: &str, _to: &str, _is_it: &dyn Fn(&Seen) -> bool) -> Renamed {
            panic!("nothing is renamed");
        }
        fn let_go(&self, _row: &FileEntry) -> bool {
            true
        }
    }
    let pc = Pc::new();
    pc.folder(SECOND, BUDGET, None, SECOND);
    pc.folder("offers", &format!("{BUDGET}/Offers"), Some(SECOND), SECOND);
    pc.folder("offers", &format!("{BUDGET}/Archive"), Some(SECOND), SECOND);
    assert!(pc.bridge.db.moved_place("offers").unwrap().is_some());
    crate::follow_places::follow(&pc.bridge.db, &OneFolder, 1_000, &|| false).unwrap();
    drop(pc.server.finish());
}

/// A share ends while a change of a file in its folder waits: the file stays, also when its row names it as the copy.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_file_of_an_ended_share_with_a_change_stays_on_the_pc() {
    let pc = Pc::new();
    pc.folder(FIRST, BUDGET, None, FIRST);
    pc.file("file-1", &format!("{BUDGET}/1.txt"), FIRST, FIRST, FileStatus::Local);
    pc.dir(BUDGET, FIRST);
    let place = pc.put(&format!("{BUDGET}/1.txt"), Some("file-1"));
    pc.bridge.db.mark_cached("file-1", &place.to_string_lossy(), 5, 1).unwrap();
    pc.queue("edit", "file-1");

    pc.shared(&[]);
    pc.refresh().await;
    assert!(pc.bridge.db.get_file("file-1").unwrap().is_none());
    assert_eq!(std::fs::read(&place).unwrap(), b"hello");
    drop(pc.server.finish());
}

impl Pc {
    /// A share with the files `ids`, `1.txt` and so on.
    fn share_with(&self, ids: &[&str]) {
        self.folder(FIRST, BUDGET, None, FIRST);
        for (n, id) in ids.iter().enumerate() {
            self.file(id, &format!("{BUDGET}/{}.txt", n + 1), FIRST, FIRST, FileStatus::Local);
        }
    }

    /// The staged copy of the change `op_id`, with `words` in it.
    fn staged(&self, op_id: &str, words: &str) -> PathBuf {
        let copy = self.temp.path().join(format!("staged-{op_id}"));
        std::fs::write(&copy, words).unwrap();
        let path = copy.to_string_lossy().into_owned();
        self.bridge.db.track_staged_payload(&path, Some("viewer-edit"), false).unwrap();
        self.queue(op_id, &format!("file-of-{op_id}"));
        let set = format!("UPDATE operation_queue SET payload_path = '{path}' WHERE op_id = '{op_id}'");
        self.bridge.db.test_execute(&set).unwrap();
        copy
    }

    /// An edit of `file_id` made in the sync folder.
    fn edit(&self, op_id: &str, file_id: &str, words: &str) -> PathBuf {
        let copy = self.staged(op_id, words);
        let set = format!("UPDATE operation_queue SET file_id = '{file_id}' WHERE op_id = '{op_id}'");
        self.bridge.db.test_execute(&set).unwrap();
        copy
    }

    /// A save of `file_id` made in the app; its write id is `w-` and `op_id`. `after`: the write id it was made on.
    fn save(&self, op_id: &str, file_id: &str, words: &str, after: Option<&str>) -> PathBuf {
        let copy = self.edit(op_id, file_id, words);
        let after = after.map_or("NULL".to_string(), |write_id| format!("'{write_id}'"));
        let set = format!(
            "UPDATE operation_queue SET write_id = 'w-{op_id}', write_origin = 'minted', base_version = 1,
                                        after_write_id = {after} WHERE op_id = '{op_id}'"
        );
        self.bridge.db.test_execute(&set).unwrap();
        copy
    }

    /// The own files that wait to be sent, by name, each with the words in its staged copy.
    fn own_files(&self) -> BTreeMap<String, String> {
        let mut own = BTreeMap::new();
        for row in self.bridge.db.list_files().unwrap() {
            let contract = self.bridge.db.get_file_contract_state(&row.file_id).unwrap().unwrap();
            if contract.namespace != Namespace::MyFiles {
                continue;
            }
            assert_eq!(contract.parent_id, None);
            for op in self.bridge.db.list_operations_for_file(&row.file_id).unwrap() {
                let words = std::fs::read_to_string(op.payload_path.unwrap()).unwrap();
                assert!(own.insert(row.path.clone(), words).is_none(), "one create for each");
            }
        }
        own
    }

    fn is_gone(&self, op_id: &str) -> bool {
        self.bridge.db.get_operation(op_id).unwrap().is_none()
    }
}

fn words_of(own: &BTreeMap<String, String>) -> Vec<&str> {
    let mut words: Vec<&str> = own.values().map(String::as_str).collect();
    words.sort_unstable();
    words
}

/// A share ends while a change of a file in it, made in the app, waits: its bytes are in the staged copy only. They become
/// an own file at the top, and nothing of the share stays.
#[tokio::test]
async fn a_change_made_in_the_app_goes_to_the_own_files_when_its_share_ends() {
    let pc = Pc::new();
    pc.share_with(&["home-1", "home-2"]);
    let copy = pc.save("home-save", "home-1", "my words", None);
    // "Available offline" and a download come after the save.
    for kind in ["pin_tree", "hydrate_file"] {
        let later = format!("INSERT INTO operation_queue (op_id, kind, file_id) VALUES ('{kind}', '{kind}', 'home-1')");
        pc.bridge.db.test_execute(&later).unwrap();
    }

    pc.shared(&[]);
    // The second refresh changes nothing.
    let mut first = None;
    for _ in 0..2 {
        pc.refresh().await;
        assert!(pc.bridge.db.get_file("home-1").unwrap().is_none());
        assert!(pc.bridge.db.get_file("home-2").unwrap().is_none());
        assert_eq!(pc.own_files(), BTreeMap::from([("1.txt".to_string(), "my words".to_string())]));
        assert!(pc.is_gone("home-save") && !copy.exists());
        let new_id = crate::engine_bridge::went_home(crate::account::SessionGeneration::for_test(1),"home-1").expect("the file it became");
        assert_eq!(pc.path(&new_id), "1.txt");
        assert_eq!(beebeeb_core::item_id::item_class(&new_id).unwrap(), beebeeb_core::item_id::ItemClass::Owner);
        assert_eq!(first.get_or_insert_with(|| new_id.clone()), &new_id);
    }
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_change_of_an_ended_share_gets_the_name_of_a_copy_when_its_own_is_taken() {
    let pc = Pc::new();
    pc.share_with(&["taken-1"]);
    let own = FileEntry {
        file_id: "taken-own".into(),
        path: "1.txt".into(),
        status: FileStatus::Local,
        size_bytes: 5,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    };
    pc.bridge.db.upsert_file(&own).unwrap();
    pc.save("taken-save", "taken-1", "my words", None);

    pc.shared(&[]);
    pc.refresh().await;
    let files = pc.own_files();
    assert_eq!(words_of(&files), ["my words"]);
    let name = files.keys().next().unwrap();
    assert!(name.starts_with("1 (") && name.ends_with(").txt"), "{name}");
    assert_eq!(pc.path("taken-own"), "1.txt");
    drop(pc.server.finish());
}

#[tokio::test]
async fn two_saves_of_an_ended_share_are_one_file_only_when_the_second_names_the_first() {
    for named in [true, false] {
        let pc = Pc::new();
        let (file, one, two) = (format!("two-{named}"), format!("one-{named}"), format!("second-{named}"));
        pc.share_with(&[&file]);
        let first = pc.save(&one, &file, "first words", None);
        let after = format!("w-{one}");
        let second = pc.save(&two, &file, "second words", named.then_some(after.as_str()));

        pc.shared(&[]);
        pc.refresh().await;
        let files = pc.own_files();
        let want: &[&str] = if named { &["second words"] } else { &["first words", "second words"] };
        assert_eq!(words_of(&files), want);
        assert_eq!(files["1.txt"], "second words", "the newest has the name");
        assert!(pc.is_gone(&one) && pc.is_gone(&two));
        assert!(!first.exists() && !second.exists());
        assert!(pc.bridge.db.get_file(&file).unwrap().is_none());
        let went = crate::engine_bridge::went_home(crate::account::SessionGeneration::for_test(1),&file).unwrap();
        assert_eq!(pc.path(&went), "1.txt", "the file is the newest one's");
        drop(pc.server.finish());
    }
}

/// A save made in the app and a later edit in the sync folder know nothing of each other: both are kept.
#[tokio::test]
async fn a_save_and_a_later_edit_in_the_folder_become_a_file_each() {
    let pc = Pc::new();
    pc.share_with(&["both-1"]);
    pc.save("both-save", "both-1", "from the app", None);
    pc.edit("both-edit", "both-1", "from the folder");

    pc.shared(&[]);
    pc.refresh().await;
    assert_eq!(words_of(&pc.own_files()), ["from the app", "from the folder"]);
    assert!(pc.is_gone("both-save") && pc.is_gone("both-edit"));
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_change_of_an_ended_share_with_a_damaged_copy_rests_with_its_ways_out() {
    let pc = Pc::new();
    pc.share_with(&["damaged-1"]);
    let copy = pc.save("damaged-save", "damaged-1", "my words", None);
    pc.bridge.db.set_staged_payload_hash(&copy.to_string_lossy(), &sha256_hex(b"other words")).unwrap();

    pc.shared(&[]);
    pc.refresh().await;
    assert!(pc.own_files().is_empty());
    assert!(pc.bridge.db.get_file("damaged-1").unwrap().is_some());
    assert_eq!(
        pc.bridge.db.park_exits("damaged-save").unwrap(),
        [crate::state_db::ParkExit::KeepBoth, crate::state_db::ParkExit::KeepOther]
    );
    assert!(pc.bridge.db.engine_start_repair().unwrap().released_payloads.is_empty());
    assert_eq!(std::fs::read(&copy).unwrap(), b"my words");
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_change_of_an_ended_share_that_is_being_sent_is_left_alone() {
    let pc = Pc::new();
    pc.share_with(&["sent-1"]);
    let copy = pc.save("sent-save", "sent-1", "my words", None);
    pc.bridge.db.test_execute("UPDATE operation_queue SET claim_id = 'claimed'").unwrap();

    pc.shared(&[]);
    pc.refresh().await;
    assert!(pc.own_files().is_empty());
    assert!(pc.bridge.db.get_file("sent-1").unwrap().is_some());
    assert!(!pc.is_gone("sent-save") && copy.exists());
    drop(pc.server.finish());
}

/// The app's own copy outside the sync folder goes with the row.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_copy_of_an_ended_share_outside_the_folder_goes() {
    let pc = Pc::new();
    pc.folder(FIRST, BUDGET, None, FIRST);
    pc.file("file-1", &format!("{BUDGET}/1.txt"), FIRST, FIRST, FileStatus::Local);
    pc.dir(BUDGET, FIRST);
    pc.put(&format!("{BUDGET}/1.txt"), Some("file-1"));
    let copy = pc.temp.path().join("copy");
    std::fs::write(&copy, b"hello").unwrap();
    pc.bridge.db.mark_cached("file-1", &copy.to_string_lossy(), 5, 1).unwrap();

    pc.shared(&[]);
    pc.refresh().await;
    assert!(pc.bridge.db.get_file("file-1").unwrap().is_none());
    assert!(!copy.exists());
    drop(pc.server.finish());
}

impl Pc {
    /// A new item at `path`, not sent yet, with its create in the queue; a file with `words` in its staged copy. Its id.
    fn new_item(&self, op_id: &str, path: &str, parent: &str, words: Option<&str>) -> String {
        let master = beebeeb_core::kdf::MasterKey::from_bytes([111u8; 32]);
        let id = beebeeb_core::item_id::NewItemId::foreign(&master).unwrap().as_str().to_string();
        let kind = if words.is_some() { ItemKind::File } else { ItemKind::Folder };
        let entry = FileEntry {
            file_id: id.clone(),
            path: path.into(),
            status: if words.is_some() { FileStatus::Uploading } else { FileStatus::Local },
            size_bytes: words.map_or(0, |words| words.len() as i64),
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: kind.clone(),
        };
        let change = |contract: &mut FileContractState| {
            contract.namespace = Namespace::MyFiles;
            contract.parent_id = Some(parent.into());
            contract.permission_bits = PERMISSION_READ | PERMISSION_WRITE;
            contract.item_kind = kind;
            contract.current_version = 0;
        };
        self.bridge.db.upsert_file_with_contract(&entry, change).unwrap();
        let payload_path = words.map(|words| {
            let copy = self.temp.path().join(format!("staged-{op_id}"));
            std::fs::write(&copy, words).unwrap();
            let copy = copy.to_string_lossy().into_owned();
            self.bridge.db.track_staged_payload(&copy, Some("viewer-edit"), false).unwrap();
            copy
        });
        let metadata = serde_json::json!({
            "operation": if words.is_some() { "create_file" } else { "create_folder" },
            "name_encrypted": "x",
            "shared_root_id": FIRST,
            "share_id": format!("invite-{FIRST}"),
            "permission_bits": 3,
        });
        let op = PendingOperation {
            op_id: op_id.into(),
            kind: if words.is_some() { OperationKind::UploadVersion } else { OperationKind::CreateFolder },
            file_id: Some(id.clone()),
            parent_id: Some(parent.into()),
            target_path: Some(path.into()),
            metadata_json: Some(metadata.to_string()),
            payload_path,
            base_version: None,
            base_object_version_id: None,
            attempts: 3,
            max_attempts: 8,
            next_retry_at: i64::MAX,
            last_error: Some("permission_denied".into()),
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        };
        self.bridge.db.enqueue_operation(&op).unwrap();
        id
    }

    fn parent(&self, id: &str) -> Option<String> {
        self.bridge.db.get_file_contract_state(id).unwrap().unwrap().parent_id
    }

    /// The create `op_id` goes to `parent`, names no share and is due.
    fn is_an_own_create(&self, op_id: &str, parent: Option<&str>) -> PendingOperation {
        let op = self.bridge.db.get_operation(op_id).unwrap().expect("its create is in the queue");
        assert_eq!(op.parent_id.as_deref(), parent, "{op_id}");
        assert_eq!((op.attempts, op.last_error.as_deref()), (0, None), "{op_id}");
        assert!(op.next_retry_at <= now_secs(), "{op_id}");
        let metadata: serde_json::Value = serde_json::from_str(op.metadata_json.as_deref().unwrap()).unwrap();
        for field in ["shared_root_id", "share_id", "permission_bits"] {
            assert!(metadata.get(field).is_none(), "{op_id}: {field}");
        }
        op
    }
}

/// A share ends while a file made in it waits: the file is an own one at the top, and nothing of the share stays.
#[tokio::test]
async fn a_new_file_in_an_ended_share_goes_to_the_own_files() {
    let pc = Pc::new();
    pc.share_with(&["old-file"]);
    let new = pc.new_item("make", &format!("{BUDGET}/new.txt"), FIRST, Some("my words"));

    pc.shared(&[]);
    // The second refresh changes nothing.
    for _ in 0..2 {
        pc.refresh().await;
        assert_eq!((pc.path(&new).as_str(), pc.parent(&new)), ("new.txt", None));
        let op = pc.is_an_own_create("make", None);
        assert_eq!(op.target_path.as_deref(), Some("new.txt"));
        let metadata: serde_json::Value = serde_json::from_str(op.metadata_json.as_deref().unwrap()).unwrap();
        assert_ne!(metadata["name_encrypted"], "x", "its name is sealed again");
        assert_eq!(std::fs::read(op.payload_path.unwrap()).unwrap(), b"my words");
        let contract = pc.bridge.db.get_file_contract_state(&new).unwrap().unwrap();
        assert_eq!(contract.permission_bits, PERMISSION_READ | PERMISSION_WRITE | PERMISSION_OWNER);
        assert!(pc.bridge.db.get_file(FIRST).unwrap().is_none());
        assert!(pc.bridge.db.get_file("old-file").unwrap().is_none());
    }
    drop(pc.server.finish());
}

/// The list names a new file from the start of its upload. One that was cut off is still a new item here: it goes too.
#[tokio::test]
async fn a_new_file_whose_upload_was_cut_off_goes_to_the_own_files() {
    let pc = Pc::new();
    pc.share_with(&[]);
    let new = pc.new_item("make", &format!("{BUDGET}/new.txt"), FIRST, Some("my words"));
    let half = serde_json::json!({ "id": new, "is_folder": false, "is_uploading": true, "size_bytes": 8 });
    pc.server.state.lock().unwrap().in_the_share = Some(vec![half]);
    let invite = serde_json::json!({ "status": "approved", "id": "invite", "file_id": FIRST, "is_folder_share": true, "can_write": true });
    let root = shared_roots_from_invite_response(&serde_json::json!({ "invites": [invite] })).remove(0);
    let keys = serde_json::json!({ "keys": [] });
    let looked = pc.bridge.refresh_shared_folder_children(&root, BUDGET.into(), &[1; 32], &keys, 1, &mut 0).await.unwrap();
    assert!(looked.unwrap().0.contains(&new), "the list names it");
    let contract = pc.bridge.db.get_file_contract_state(&new).unwrap().unwrap();
    assert_eq!(contract.namespace, Namespace::MyFiles, "not an item of the share before it landed");

    pc.shared(&[]);
    pc.refresh().await;
    assert_eq!((pc.path(&new).as_str(), pc.parent(&new)), ("new.txt", None));
    let op = pc.is_an_own_create("make", None);
    assert_eq!(std::fs::read(op.payload_path.unwrap()).unwrap(), b"my words");
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_new_folder_in_an_ended_share_goes_with_what_is_in_it() {
    let pc = Pc::new();
    pc.share_with(&[]);
    let plans = pc.new_item("plans", &format!("{BUDGET}/Plans"), FIRST, None);
    let inner = pc.new_item("inner", &format!("{BUDGET}/Plans/Inner"), &plans, None);
    let file = pc.new_item("file", &format!("{BUDGET}/Plans/Inner/a.txt"), &inner, Some("my words"));

    pc.shared(&[]);
    pc.refresh().await;
    assert_eq!((pc.path(&plans).as_str(), pc.parent(&plans)), ("Plans", None));
    assert_eq!((pc.path(&inner).as_str(), pc.parent(&inner)), ("Plans/Inner", Some(plans.clone())));
    assert_eq!((pc.path(&file).as_str(), pc.parent(&file)), ("Plans/Inner/a.txt", Some(inner.clone())));
    pc.is_an_own_create("plans", None);
    pc.is_an_own_create("inner", Some(&plans));
    pc.is_an_own_create("file", Some(&inner));
    assert!(pc.bridge.db.get_file(FIRST).unwrap().is_none());
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_new_document_in_an_ended_share_goes_with_its_save() {
    let pc = Pc::new();
    pc.share_with(&[]);
    let new = pc.new_item("make", &format!("{BUDGET}/new.txt"), FIRST, Some("as made"));
    let saved = pc.save("new-save", &new, "my words", None);
    let set = format!("UPDATE operation_queue SET parent_id = '{FIRST}' WHERE op_id = 'new-save'");
    pc.bridge.db.test_execute(&set).unwrap();

    pc.shared(&[]);
    pc.refresh().await;
    assert_eq!(pc.path(&new), "new.txt");
    pc.is_an_own_create("make", None);
    let save = pc.bridge.db.get_operation("new-save").unwrap().expect("the save is in the queue");
    assert_eq!((save.file_id.as_deref(), save.parent_id), (Some(new.as_str()), None));
    assert_eq!(std::fs::read(&saved).unwrap(), b"my words");
    drop(pc.server.finish());
}

#[tokio::test]
async fn many_new_files_of_an_ended_share_go_into_one_new_folder() {
    for many in [12, 10] {
        let pc = Pc::new();
        pc.share_with(&[]);
        let new: Vec<String> = (0..many)
            .map(|n| pc.new_item(&format!("make-{n}"), &format!("{BUDGET}/{n}.jpg"), FIRST, Some("a photo")))
            .collect();

        pc.shared(&[]);
        pc.refresh().await;
        let rows = pc.bridge.db.list_files().unwrap();
        let folders: Vec<_> = rows.iter().filter(|row| row.item_kind == ItemKind::Folder).collect();
        if many == 10 {
            assert!(folders.is_empty());
        } else {
            assert_eq!(folders.len(), 1);
            assert_eq!((folders[0].path.as_str(), pc.parent(&folders[0].file_id)), ("Budget", None));
        }
        let parent = folders.first().map(|folder| folder.file_id.clone());
        for (n, id) in new.iter().enumerate() {
            let path = if parent.is_some() { format!("Budget/{n}.jpg") } else { format!("{n}.jpg") };
            assert_eq!((pc.path(id), pc.parent(id)), (path, parent.clone()));
            pc.is_an_own_create(&format!("make-{n}"), parent.as_deref());
        }
        drop(pc.server.finish());
    }
}

#[tokio::test]
async fn a_new_file_of_an_ended_share_gets_the_name_of_a_copy_when_its_own_is_taken() {
    let pc = Pc::new();
    pc.share_with(&[]);
    let own = FileEntry {
        file_id: "own-new".into(),
        path: "New.txt".into(),
        status: FileStatus::Local,
        size_bytes: 5,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    };
    pc.bridge.db.upsert_file(&own).unwrap();
    let new = pc.new_item("make", &format!("{BUDGET}/new.txt"), FIRST, Some("my words"));

    pc.shared(&[]);
    pc.refresh().await;
    let name = pc.path(&new);
    assert!(name.starts_with("new (") && name.ends_with(").txt"), "{name}");
    assert_eq!(pc.is_an_own_create("make", None).target_path, Some(name));
    assert_eq!(pc.path("own-new"), "New.txt");
    drop(pc.server.finish());
}

#[tokio::test]
async fn a_new_item_of_an_ended_share_that_is_being_sent_stays() {
    let pc = Pc::new();
    pc.share_with(&[]);
    let plans = pc.new_item("plans", &format!("{BUDGET}/Plans"), FIRST, None);
    let file = pc.new_item("file", &format!("{BUDGET}/Plans/a.txt"), &plans, Some("my words"));
    pc.bridge.db.test_execute("UPDATE operation_queue SET claim_id = 'claimed' WHERE op_id = 'file'").unwrap();

    pc.shared(&[]);
    pc.refresh().await;
    assert_eq!((pc.path(&plans), pc.parent(&plans).as_deref()), (format!("{BUDGET}/Plans"), Some(FIRST)));
    assert_eq!(pc.path(&file), format!("{BUDGET}/Plans/a.txt"));
    assert_eq!(pc.path(FIRST), BUDGET);

    // Not any more: the next refresh takes both.
    pc.bridge.db.test_execute("UPDATE operation_queue SET claim_id = NULL").unwrap();
    pc.refresh().await;
    assert_eq!((pc.path(&plans).as_str(), pc.path(&file).as_str()), ("Plans", "Plans/a.txt"));
    assert!(pc.bridge.db.get_file(FIRST).unwrap().is_none());
    drop(pc.server.finish());
}

impl Pc {
    /// The lines of Sync history for what went to the own files, the newest first: id, name and place.
    fn told_in_the_history(&self) -> Vec<(String, String, Option<String>)> {
        let events = self.bridge.db.list_recent_local_activity(50).unwrap();
        events
            .into_iter()
            .filter(|event| event.event_type == LocalActivityKind::TakenHome)
            .map(|event| (event.file_id.unwrap(), event.file_name, event.rel_path))
            .collect()
    }
}

/// A save of an ended share is told once, and Sync history has one line with the new file.
#[tokio::test]
async fn a_save_that_went_to_the_own_files_is_told_once_and_in_the_history() {
    let pc = Pc::new();
    pc.share_with(&["told-1"]);
    pc.save("told-save", "told-1", "my words", None);
    crate::engine_bridge::take_home_untold();

    pc.shared(&[]);
    pc.refresh().await;
    assert!(crate::engine_bridge::take_home_untold());
    assert!(!crate::engine_bridge::take_home_untold());
    let new_id = crate::engine_bridge::went_home(crate::account::SessionGeneration::for_test(1),"told-1").expect("the file it became");
    let line = (new_id, "1.txt".to_string(), Some("1.txt".to_string()));
    assert_eq!(pc.told_in_the_history(), std::slice::from_ref(&line));

    pc.refresh().await;
    assert!(!crate::engine_bridge::take_home_untold(), "nothing went now");
    assert_eq!(pc.told_in_the_history(), [line]);
    drop(pc.server.finish());
}

/// Many new files of one folder went into one new folder: one line, the folder's.
#[tokio::test]
async fn new_files_that_went_into_one_folder_are_one_line_in_the_history() {
    let pc = Pc::new();
    pc.share_with(&[]);
    let mut new = String::new();
    for n in 0..11 {
        new = pc.new_item(&format!("many-{n}"), &format!("{BUDGET}/new {n}.txt"), FIRST, Some("my words"));
    }
    crate::engine_bridge::take_home_untold();

    pc.shared(&[]);
    pc.refresh().await;
    assert!(crate::engine_bridge::take_home_untold());
    let folder = pc.parent(&new).expect("the new folder");
    assert_eq!(pc.told_in_the_history(), [(folder, "Budget".to_string(), Some("Budget".to_string()))]);
    drop(pc.server.finish());
}

/// No share ended, and then one ended with nothing in it that waited: nobody is told anything.
#[tokio::test]
async fn a_refresh_that_took_nothing_to_the_own_files_tells_nothing() {
    let pc = Pc::new();
    pc.share_with(&["quiet-1"]);
    crate::engine_bridge::take_home_untold();

    for shares in [&[FIRST][..], &[]] {
        pc.shared(shares);
        pc.refresh().await;
        assert!(!crate::engine_bridge::take_home_untold());
        assert!(pc.told_in_the_history().is_empty());
    }
    drop(pc.server.finish());
}

/// The newest save has no bytes here any more: the one before it goes to the account's own files.
#[tokio::test]
async fn an_older_save_goes_home_when_the_copy_of_the_newest_is_gone() {
    let pc = Pc::new();
    pc.share_with(&["older-1"]);
    pc.save("older-first", "older-1", "whole words", None);
    let gone = pc.save("older-second", "older-1", "lost words", Some("w-older-first"));
    std::fs::remove_file(gone).unwrap();

    pc.shared(&[]);
    pc.refresh().await;
    assert_eq!(pc.own_files().into_values().collect::<Vec<_>>(), ["whole words"]);
}

/// A folder that is shared on its own and lies in a folder whose share ended: what is in it is still shared.
#[tokio::test]
async fn what_is_in_a_folder_shared_on_its_own_has_not_ended() {
    let pc = Pc::new();
    pc.folder("outer", "Shared with me/Outer", None, "outer");
    pc.folder("inner", "Shared with me/Inner", None, "inner");
    pc.file("in-inner", "Shared with me/Inner/a.txt", "inner", "outer", FileStatus::Local);
    let active = ["inner".to_string()];
    pc.bridge.db.purge_ended_shares(&active, &[], 1).unwrap();
    assert!(pc.bridge.db.get_file("outer").unwrap().is_none());
    let item = pc.bridge.db.get_file_contract_state("in-inner").unwrap().expect("it is still shared");
    assert_eq!(item.shared_root_id.as_deref(), Some("inner"), "its own share's next list judges it");
}


// ---- A look through a shared folder asks only for the folders that changed ----

mod digest_look {
    use super::*;
    use crate::test_api::{FakeApi, Reply, Request};
    use beebeeb_core::folder_digest::{self as fd, ChildRecord, Digest};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    const INVITE_ID: &str = "invite-w295";
    const FOLDER_KEY_BYTES: [u8; 32] = [55; 32];
    const OWNER_SEED: [u8; 32] = [8; 32];
    const MEMBER_SEED: [u8; 32] = [7; 32];

    #[derive(Clone)]
    struct Item {
        id: String,
        parent: Option<String>,
        is_folder: bool,
        size_bytes: u64,
        version_number: u32,
    }

    struct State {
        /// The share's folder: another one for each test, as what a list leaves out is remembered by it.
        root: String,
        /// The folder's key as the share gives it: the same letters at every request, as Beebeeb keeps them.
        wrap: String,
        permission: &'static str,
        items: HashMap<String, Item>,
        folder_keys: Vec<serde_json::Value>,
        /// For each `GET /api/v1/files` of the share: the `parent_id` asked (None = the root).
        listings: Vec<Option<String>>,
    }

    impl State {
        fn children(&self, folder: &str) -> Vec<&Item> {
            let mut kids: Vec<&Item> = self
                .items
                .values()
                .filter(|item| item.parent.as_deref() == Some(folder))
                .collect();
            kids.sort_by_key(|item| Uuid::parse_str(&item.id).unwrap());
            kids
        }
    }

    struct Look {
        _api: FakeApi,
        state: Arc<Mutex<State>>,
        root: String,
        bridge: EngineBridge,
        _temp: tempfile::TempDir,
    }

    fn b64(bytes: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn owner_private_key() -> impl std::ops::Deref<Target = [u8; 32]> {
        beebeeb_core::opaque::derive_x25519_private(&beebeeb_core::kdf::MasterKey::from_bytes(OWNER_SEED))
    }

    fn owner_public_key() -> [u8; 32] {
        beebeeb_core::opaque::derive_x25519_public(&owner_private_key())
    }

    /// The key of the folder `root`, wrapped by its owner for the member.
    fn wrapped_for_member(root: &str) -> String {
        let member = beebeeb_core::kdf::MasterKey::from_bytes(MEMBER_SEED);
        let member_public =
            beebeeb_core::opaque::derive_x25519_public(&beebeeb_core::opaque::derive_x25519_private(&member));
        let secret = beebeeb_core::opaque::x25519_shared_secret(&owner_private_key(), &member_public).unwrap();
        let share = beebeeb_core::opaque::derive_share_key(&secret, root.as_bytes());
        let key = beebeeb_core::kdf::FileKey::from_bytes(*share);
        b64(&beebeeb_core::encrypt::encrypt_chunk_raw(&key, &FOLDER_KEY_BYTES).unwrap())
    }

    fn folder_id(n: usize) -> String {
        format!("bbbb0000-0000-4000-8000-{n:012x}")
    }

    fn file_id(n: usize) -> String {
        format!("cccc0000-0000-4000-8000-{n:012x}")
    }

    fn item(id: &str, parent: Option<&str>, is_folder: bool) -> Item {
        Item {
            id: id.to_string(),
            parent: parent.map(str::to_string),
            is_folder,
            size_bytes: 12,
            version_number: 1,
        }
    }

    fn digest_tree(state: &State, folder: &str, out: &mut HashMap<String, Digest>) -> Digest {
        if let Some(digest) = out.get(folder) {
            return *digest;
        }
        let kids = state.children(folder);
        let records: Vec<ChildRecord> = kids
            .iter()
            .map(|kid| {
                let id = Uuid::parse_str(&kid.id).unwrap();
                let name = fd::name_hash(&format!("sealed-{}", kid.id));
                if kid.is_folder {
                    ChildRecord::folder(id, name, digest_tree(state, &kid.id, out))
                } else {
                    ChildRecord::file(
                        id,
                        false,
                        false,
                        kid.size_bytes as i64,
                        i64::from(kid.version_number),
                        None,
                        name,
                    )
                }
            })
            .collect();
        let digest = fd::folder_digest(records);
        out.insert(folder.to_string(), digest);
        digest
    }

    fn reply(req: &Request, state: &Arc<Mutex<State>>) -> Reply {
        if req.bearer() != Some("token") {
            return Reply::error(401, "unauthorized");
        }
        let route = req.route();
        let (root, wrap, permission) = {
            let state = state.lock().unwrap();
            (state.root.clone(), state.wrap.clone(), state.permission)
        };
        if route == "GET /api/v1/shares/invites/incoming" {
            return Reply::ok(serde_json::json!({
                "invites": [{
                    "id": INVITE_ID,
                    "file_id": root,
                    "status": "approved",
                    "permission": permission,
                    "can_reshare": false,
                    "is_folder": true,
                    "is_folder_share": true,
                    "file_name_encrypted": null,
                    "sender_email": "owner@example.eu",
                    "sender_public_key": b64(&owner_public_key()),
                    "size_bytes": 0,
                    "encrypted_folder_key": wrap,
                }]
            }));
        }
        if route == format!("GET /api/v1/shared-folders/{root}") {
            return Reply::ok(serde_json::json!({
                "folder_id": root,
                "role": "member",
                "key_version": 1,
                "owner_wrapped_folder_key": null,
                "wrapped_folder_key": wrap,
            }));
        }
        if route == format!("GET /api/v1/shares/invites/{INVITE_ID}/folder-keys") {
            let keys = state.lock().unwrap().folder_keys.clone();
            return Reply::ok(serde_json::json!({ "keys": keys }));
        }
        if route == "GET /api/v1/files" && req.query("shared_folder_id") == Some(root.as_str()) {
            let folder = req.query("parent_id").unwrap_or(&root).to_string();
            let mut state = state.lock().unwrap();
            state.listings.push((folder != root).then(|| folder.clone()));
            let kids: Vec<serde_json::Value> = state
                .children(&folder)
                .into_iter()
                .map(|item| {
                    serde_json::json!({
                        "id": item.id,
                        "is_folder": item.is_folder,
                        "size_bytes": item.size_bytes,
                        "version_number": item.version_number,
                        "name_encrypted": format!("sealed-{}", item.id),
                        "updated_at": "2026-01-01T00:00:00Z",
                    })
                })
                .collect();
            return Reply::ok(serde_json::json!({ "files": kids, "next_cursor": null }));
        }
        if route == "GET /api/v1/folder-digests" {
            let limit = match req.query("limit") {
                None => 500usize,
                Some(raw) => match raw.parse::<usize>() {
                    Ok(limit) if limit <= 1000 => limit,
                    _ => return Reply::error(400, "bad_limit"),
                },
            };
            let state = state.lock().unwrap();
            let folder = match req.query("folder_id") {
                None => return Reply::error(400, "folder_required"),
                Some(raw) => raw.to_string(),
            };
            let found = folder == root || state.items.get(&folder).is_some_and(|item| item.is_folder);
            if !found {
                return Reply::error(404, "folder_not_found");
            }
            let mut digests = HashMap::new();
            let digest = digest_tree(&state, &folder, &mut digests);
            let kids = state.children(&folder);
            let child_count = kids.len();
            let children: Vec<serde_json::Value> = if limit == 0 {
                Vec::new()
            } else {
                kids.into_iter()
                    .take(limit)
                    .map(|kid| {
                        serde_json::json!({
                            "id": kid.id,
                            "is_folder": kid.is_folder,
                            "digest": kid.is_folder.then(|| fd::to_hex(&digest_tree(&state, &kid.id, &mut digests))),
                        })
                    })
                    .collect()
            };
            let folder_id = Uuid::parse_str(&folder).unwrap_or(Uuid::nil());
            return Reply::ok(serde_json::json!({
                "folder_id": folder_id,
                "algorithm": fd::ALGORITHM,
                "digest": fd::to_hex(&digest),
                "child_count": child_count,
                "children": children,
                "next_cursor": null,
            }));
        }
        Reply::error(404, "not_found")
    }

    /// The share of test `test`: `folders` folders under its root, each with one file of its own. All of it is listed, and
    /// the digest of each folder is known.
    async fn set_up(test: usize, folders: usize) -> Look {
        let root = format!("aaaa0000-0000-4000-8000-{test:012x}");
        let mut state = State {
            wrap: wrapped_for_member(&root),
            root: root.clone(),
            permission: "write",
            items: HashMap::new(),
            folder_keys: Vec::new(),
            listings: Vec::new(),
        };
        for n in 1..=folders {
            let folder = folder_id(n);
            state.items.insert(folder.clone(), item(&folder, Some(&root), true));
            let file = file_id(n);
            state.items.insert(file.clone(), item(&file, Some(&folder), false));
        }
        let state = Arc::new(Mutex::new(state));
        let handler_state = state.clone();
        let api = FakeApi::start(Arc::new(move |req: &Request| reply(req, &handler_state)));
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("root");
        std::fs::create_dir_all(folder.join("Shared with me")).unwrap();
        crate::engine_bridge::share_places::folder_for_tests::set(&folder);
        let bridge = test_bridge_with_api(&temp.path().join("state.db"), api.base.clone(), MEMBER_SEED);
        bridge.db.set_sync_cursor(1).unwrap();
        bridge.db.full_walk_ended(true).unwrap();
        let look = Look { _api: api, state, root, bridge, _temp: temp };
        // The first look of a run asks for no digests: the second one lists everything as well, and has them.
        look.bridge.refresh_shared_roots().await.unwrap();
        look.bridge.refresh_shared_roots().await.unwrap();
        look.state.lock().unwrap().listings.clear();
        look
    }

    impl Look {
        /// The folders one more refresh asks for (`None`: the share's own folder), in the order of their ids.
        async fn listed_by_a_refresh(&self) -> Vec<Option<String>> {
            self.state.lock().unwrap().listings.clear();
            self.bridge.refresh_shared_roots().await.unwrap();
            let mut listed = self.state.lock().unwrap().listings.clone();
            listed.sort();
            listed
        }

        fn row(&self, id: &str) -> Option<FileEntry> {
            self.bridge.db.get_file(id).unwrap()
        }
    }

    /// One file added in one of 30 folders asks Beebeeb for that folder's list and the share's own, also when the file
    /// brings its key.
    #[tokio::test]
    async fn one_file_added_in_one_folder_lists_that_folder_alone() {
        let look = set_up(1, 30).await;
        assert!(look.row(&folder_id(7)).is_some(), "the first look read it all");
        assert!(look.listed_by_a_refresh().await.is_empty(), "at rest nothing is listed");
        let added = file_id(900);
        {
            let mut state = look.state.lock().unwrap();
            state.items.insert(added.clone(), item(&added, Some(&folder_id(7)), false));
            state.folder_keys.push(serde_json::json!({ "file_id": added, "encrypted_file_key": b64(&[9u8; 16]) }));
        }

        assert_eq!(look.listed_by_a_refresh().await, [None, Some(folder_id(7))]);

        let row = look.row(&added).expect("the new file's row");
        assert_eq!(row.parent_id.as_deref(), Some(folder_id(7).as_str()));
        let folder_path = look.row(&folder_id(7)).expect("its folder's row").path;
        assert!(row.path.starts_with(&format!("{folder_path}/")), "under its folder: {}", row.path);
        for n in 1..=30 {
            assert!(look.row(&file_id(n)).is_some(), "file {n} is in a folder that was not listed, and stays");
        }
        // The next one works from the same digests.
        let second = file_id(902);
        look.state.lock().unwrap().items.insert(second.clone(), item(&second, Some(&folder_id(8)), false));
        assert_eq!(look.listed_by_a_refresh().await, [None, Some(folder_id(8))]);
        assert!(look.row(&second).is_some());
    }

    /// A folder that went is dropped after the wait, with what was in it.
    #[tokio::test]
    async fn a_folder_that_went_is_dropped_with_what_was_in_it() {
        let look = set_up(2, 30).await;
        let (gone, inside) = (folder_id(3), file_id(3));
        assert!(look.row(&gone).is_some() && look.row(&inside).is_some());
        {
            let mut state = look.state.lock().unwrap();
            state.items.remove(&inside);
            state.items.remove(&gone);
        }
        look.bridge.refresh_shared_roots().await.unwrap();
        assert!(look.row(&gone).is_some(), "the first look alone leaves it");
        crate::engine_bridge::shared_roots::left_out_before(&look.root, Instant::now() - Duration::from_secs(120));

        assert_eq!(look.listed_by_a_refresh().await.len(), 30, "what goes is decided by a list of everything");

        // Windows: a row goes with its entry in the sync folder, and these tests have none there.
        if cfg!(target_os = "windows") {
            assert!(look.row(&gone).is_some() && look.row(&inside).is_some(), "without the sync folder nothing goes");
            return;
        }
        assert!(look.row(&gone).is_none(), "the folder is gone");
        assert!(look.row(&inside).is_none(), "what was in it is gone too");
        for n in (1..=30).filter(|n| *n != 3) {
            assert!(look.row(&file_id(n)).is_some(), "file {n} stays");
        }
    }

    /// A file moved between two folders is in the second and not in the first.
    #[tokio::test]
    async fn a_file_moved_between_two_folders_is_in_the_second_and_not_in_the_first() {
        let look = set_up(3, 30).await;
        let moved = file_id(4);
        let (from, to) = (folder_id(4), folder_id(5));
        let before = look.row(&moved).expect("the file's row");
        assert_eq!(before.parent_id.as_deref(), Some(from.as_str()));
        look.state.lock().unwrap().items.get_mut(&moved).unwrap().parent = Some(to.clone());

        assert_eq!(look.listed_by_a_refresh().await, [None, Some(from), Some(to.clone())]);

        let row = look.row(&moved).expect("the file's row");
        assert_eq!(row.parent_id.as_deref(), Some(to.as_str()), "in the second folder");
        assert_ne!(row.path, before.path, "its path moved with it");
    }

    /// A folder moved into another one is listed too, though nothing in it changed: what is in it is at another path.
    #[tokio::test]
    async fn what_is_in_a_moved_folder_is_at_its_new_place() {
        let look = set_up(4, 30).await;
        let (moved, into) = (folder_id(6), folder_id(8));
        look.state.lock().unwrap().items.get_mut(&moved).unwrap().parent = Some(into.clone());

        assert_eq!(look.listed_by_a_refresh().await, [None, Some(moved.clone()), Some(into.clone())]);

        let folder = look.row(&moved).expect("the folder's row").path;
        let above = look.row(&into).expect("the row of the folder it is in").path;
        assert!(folder.starts_with(&format!("{above}/")), "{folder}");
        let inside = look.row(&file_id(6)).expect("the row of what is in it").path;
        assert!(inside.starts_with(&format!("{folder}/")), "{inside}");
    }

    /// Another key for an item that is here lists its folder; a change of the share itself lists everything.
    #[tokio::test]
    async fn a_new_key_lists_its_folder_and_a_changed_share_everything() {
        let look = set_up(5, 30).await;
        look.state.lock().unwrap().folder_keys.push(serde_json::json!({
            "file_id": file_id(9),
            "encrypted_file_key": b64(&[9u8; 16]),
        }));
        assert_eq!(look.listed_by_a_refresh().await, [None, Some(folder_id(9))]);

        look.state.lock().unwrap().permission = "read";
        let everything: Vec<Option<String>> = [None].into_iter().chain((1..=30).map(|n| Some(folder_id(n)))).collect();
        assert_eq!(look.listed_by_a_refresh().await, everything);
    }
}
