//! A folder shared without a custody record gets it in one write, or nothing is sent.
//!
//! Owns: which copy of the folder key counts, the all-or-nothing write of every row, and the answers that end the try.
//! Also: what a look at the shared folders notes of what they hold no key of (`publish`).
//! Tests: the whole file is the test module.

use super::*;
use beebeeb_core::kdf::{FileKey, MasterKey};

const ROOT: &str = "10000000-0000-4000-8000-0000000000d1";
const FILE: &str = "20000000-0000-4000-8000-0000000000d2";
const SUBFOLDER: &str = "20000000-0000-4000-8000-0000000000d3";
const ADDED: &str = "20000000-0000-4000-8000-0000000000d4";

fn master() -> MasterKey {
    MasterKey::from_bytes([7; 32])
}

fn shared_key() -> FileKey {
    FileKey::from_bytes([0x9d; 32])
}

fn item_key(id: &str) -> FileKey {
    beebeeb_core::kdf::derive_file_key(&master(), id.as_bytes())
}

/// A row as the service has it for a folder without a record, sealed with `folder`.
fn row(folder: &FileKey, id: &str, is_folder: bool) -> Value {
    let wrap = beebeeb_core::encrypt::encrypt_chunk_raw(folder, item_key(id).as_bytes()).unwrap();
    json!({"file_id": id, "encrypted_file_key": STANDARD.encode(wrap), "is_folder": is_folder})
}

fn invite(id: &str, status: &str, created_at: &str, copy: String) -> Value {
    json!({"id": id, "file_id": ROOT, "is_folder_share": true, "status": status,
           "created_at": created_at, "encrypted_owner_folder_key": copy})
}

fn approved() -> Value {
    let copy = purpose_bound_copy(&master(), ROOT, &shared_key());
    json!({"invites": [invite("inv-1", "approved", "2026-10-28T00:00:00Z", copy)]})
}

struct World {
    bridge: crate::engine_bridge::EngineBridge,
    seen: Arc<Mutex<Vec<String>>>,
    puts: Arc<Mutex<Vec<Value>>>,
    _temp: tempfile::TempDir,
    _fixture: Fixture,
}

impl World {
    /// `reads` and `writes` are the answers in their order; the last one stays. The record can be read back once a
    /// write was answered 200.
    fn new(reads: Vec<(u16, Value)>, writes: Vec<(u16, Value)>) -> Self {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let puts = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (log, bodies) = (seen.clone(), puts.clone());
        let (mut read, mut record) = (0, None::<Value>);
        let fixture = Fixture::wire(move |req| {
            log.lock().unwrap().push(format!("{} {}", req.method, req.path));
            let (status, body) = if req.path == format!("/api/v1/shared-folders/{ROOT}/legacy-keys") {
                let answer = reads[read.min(reads.len() - 1)].clone();
                read += 1;
                answer
            } else if req.path == format!("/api/v1/shared-folders/{ROOT}/key") && req.method == "PUT" {
                let mut bodies = bodies.lock().unwrap();
                let answer = writes[bodies.len().min(writes.len() - 1)].clone();
                bodies.push(req.body.clone());
                if answer.0 == 200 {
                    record = Some(req.body["owner_wrapped_folder_key"].clone());
                }
                answer
            } else if req.path == format!("/api/v1/shared-folders/{ROOT}") {
                match &record {
                    Some(wrap) => (200, json!({"owner_wrapped_folder_key": wrap, "key_version": 1})),
                    None => (404, json!({})),
                }
            } else {
                (404, json!({}))
            };
            Some((status, serde_json::to_vec(&body).unwrap()))
        });
        let temp = tempfile::tempdir().unwrap();
        let bridge = crate::engine_bridge::EngineBridge::new(
            &crate::identity::TEST,
            Arc::new(StateDb::open(temp.path().join("db")).unwrap()),
            Arc::new(fixture.api()),
        );
        Self {
            bridge,
            seen,
            puts,
            _temp: temp,
            _fixture: fixture,
        }
    }

    fn give(&self, invites: &Value) -> anyhow::Result<bool> {
        let scope = self.bridge.owner_key_scope();
        run(self.bridge.give_folder_its_record(&scope, ROOT, invites))
    }

    fn reads(&self) -> usize {
        exact(&self.seen, &format!("GET /api/v1/shared-folders/{ROOT}/legacy-keys"))
    }

    fn puts(&self) -> Vec<Value> {
        self.puts.lock().unwrap().clone()
    }

    fn remembered(&self) -> bool {
        self.bridge.db().has_seen_folder_custody(ROOT).unwrap()
    }
}

fn sent_ids(put: &Value) -> Vec<&str> {
    put["rewrap"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["file_id"].as_str().unwrap())
        .collect()
}

#[test]
fn a_folder_shared_earlier_gets_its_record_with_every_row() {
    let rows = json!({"keys": [row(&shared_key(), FILE, false), row(&shared_key(), SUBFOLDER, true)]});
    let world = World::new(vec![(200, rows)], vec![(200, json!({"created": true}))]);
    assert!(world.give(&approved()).unwrap());

    let puts = world.puts();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["format"], "l7");
    assert_eq!(puts[0]["key_version"], 1);
    assert_eq!(sent_ids(&puts[0]), [FILE, SUBFOLDER]);
    for (sent, (id, kind)) in puts[0]["rewrap"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .zip([(FILE, 1), (SUBFOLDER, 2)])
    {
        let wrap = STANDARD.decode(sent["encrypted_file_key"].as_str().unwrap()).unwrap();
        let opened = keys::unwrap_child_key(&shared_key(), ROOT, id, kind, &wrap).unwrap();
        assert_eq!(opened.as_bytes(), item_key(id).as_bytes(), "the item keeps its key");
    }
    let wrap = STANDARD
        .decode(puts[0]["owner_wrapped_folder_key"].as_str().unwrap())
        .unwrap();
    let folder = keys::unwrap_folder_custody(&master(), ROOT, &wrap).unwrap();
    assert_eq!(folder.as_bytes(), shared_key().as_bytes(), "the folder keeps its key");
    assert!(world.remembered());
}

#[test]
fn one_row_that_does_not_open_sends_nothing() {
    let other = FileKey::from_bytes([0xd1; 32]);
    let rows = json!({"keys": [row(&shared_key(), FILE, false), row(&other, SUBFOLDER, true)]});
    let world = World::new(vec![(200, rows)], vec![(200, json!({}))]);
    assert!(!world.give(&approved()).unwrap());
    assert!(world.puts().is_empty());
    assert!(!world.remembered());
}

#[test]
fn a_row_without_its_kind_sends_nothing() {
    let mut unnamed = row(&shared_key(), SUBFOLDER, true);
    unnamed.as_object_mut().unwrap().remove("is_folder");
    let rows = json!({"keys": [row(&shared_key(), FILE, false), unnamed]});
    let world = World::new(vec![(200, rows)], vec![(200, json!({}))]);
    assert!(!world.give(&approved()).unwrap());
    assert!(world.puts().is_empty());
}

#[test]
fn a_row_added_in_between_is_read_again_once() {
    let first = json!({"keys": [row(&shared_key(), FILE, false)]});
    let second = json!({"keys": [row(&shared_key(), FILE, false), row(&shared_key(), ADDED, false)]});
    let incomplete = (409, json!({"error": "rewrap_incomplete"}));
    let world = World::new(
        vec![(200, first.clone()), (200, second)],
        vec![incomplete.clone(), (200, json!({"created": true}))],
    );
    assert!(world.give(&approved()).unwrap());
    assert_eq!(world.reads(), 2);
    let puts = world.puts();
    assert_eq!(puts.len(), 2);
    assert_eq!(sent_ids(&puts[1]), [FILE, ADDED]);
    assert!(world.remembered());

    // Again others the second time: it ends there, until the next look.
    let world = World::new(vec![(200, first)], vec![incomplete]);
    assert!(!world.give(&approved()).unwrap());
    assert_eq!((world.reads(), world.puts().len()), (2, 2));
    assert!(!world.remembered());
}

#[test]
fn the_copy_of_an_invite_that_ended_is_used() {
    let rows = json!({"keys": [row(&shared_key(), FILE, false)]});
    let world = World::new(vec![(200, rows)], vec![(200, json!({"created": true}))]);
    let invites = json!({"invites": [
        invite("inv-new", "approved", "2026-10-28T00:00:00Z", STANDARD.encode([0u8; 60])),
        invite("inv-old", "denied", "2026-10-20T00:00:00Z", legacy_copy(&master(), ROOT, &shared_key())),
    ]});
    assert!(world.give(&invites).unwrap());
    assert_eq!(world.puts().len(), 1);
    assert!(world.remembered());
}

#[test]
fn an_account_without_it_is_left_alone() {
    let world = World::new(
        vec![(501, json!({"error": "shared_folders_v1"}))],
        vec![(200, json!({}))],
    );
    assert!(!world.give(&approved()).unwrap());
    assert!(world.puts().is_empty());
    assert!(!world.remembered());
}

/// An own item of the account as a listing left it: a folder is one by its contract.
fn listed(db: &StateDb, id: &str, path: &str, parent: Option<&str>, kind: ItemKind, updated_at: i64) {
    let entry = FileEntry {
        file_id: id.into(),
        path: path.into(),
        status: FileStatus::CloudOnly,
        size_bytes: 10,
        modified_at: updated_at,
        content_hash: None,
        remote_updated_at: updated_at,
        parent_id: parent.map(str::to_string),
        item_kind: kind,
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.item_kind = entry.item_kind.clone();
        contract.parent_id = entry.parent_id.clone();
    })
    .unwrap();
}

/// The time of the looks below, and a time long before it.
const NOW: i64 = 1_798_000_000;
const EARLIER: i64 = NOW - 86_400;

/// Between two looks, and between two comparisons of one folder.
const LOOK_EVERY: i64 = 10 * 60;
const COMPARE_EVERY: i64 = 60 * 60;

/// A bridge whose shared folder [`ROOT`] has its record and holds the key of [`FILE`] only; `seen`: the requests.
fn compared_world() -> (
    crate::engine_bridge::EngineBridge,
    Arc<Mutex<Vec<String>>>,
    tempfile::TempDir,
    Fixture,
) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let fixture = Fixture::wire(move |req| {
        let path = req.path.split('?').next().unwrap().to_string();
        log.lock().unwrap().push(format!("{} {path}", req.method));
        let (status, body) = if path == "/api/v1/shares/invites/sent" {
            (200, approved())
        } else if path == "/api/v1/shares/folder-links" {
            (200, json!({"links": []}))
        } else if path == format!("/api/v1/shared-folders/{ROOT}/keys") {
            (200, json!({"keys": [{"file_id": FILE}], "next_cursor": null}))
        } else {
            (404, json!({}))
        };
        Some((status, serde_json::to_vec(&body).unwrap()))
    });
    let temp = tempfile::tempdir().unwrap();
    let db = StateDb::open(temp.path().join("db")).unwrap();
    listed(&db, ROOT, "/Trip", None, ItemKind::Folder, EARLIER);
    listed(&db, FILE, "/Trip/plan.pdf", Some(ROOT), ItemKind::File, EARLIER);
    db.remember_folder_custody(ROOT).unwrap();
    let bridge =
        crate::engine_bridge::EngineBridge::new(&crate::identity::TEST, Arc::new(db), Arc::new(fixture.api()));
    bridge.member_keys.lock().unwrap().in_this_test = true;
    (bridge, seen, temp, fixture)
}

fn comparisons(seen: &Arc<Mutex<Vec<String>>>) -> usize {
    exact(seen, &format!("GET /api/v1/shared-folders/{ROOT}/keys"))
}

#[test]
fn what_the_folder_does_not_hold_is_noted_once() {
    let (bridge, seen, _temp, _fixture) = compared_world();
    listed(bridge.db(), ADDED, "/Trip/ferry.pdf", Some(ROOT), ItemKind::File, EARLIER);

    run(bridge.look_for_own_shared_folders(NOW));
    assert_eq!(comparisons(&seen), 1);
    let noted = bridge.db().owed_share_keys_to_ask(ROOT).unwrap();
    assert_eq!(noted.len(), 1, "what the folder holds is not noted");
    assert_eq!(noted[0].item, ADDED);
    assert!(noted[0].found && !noted[0].made_here && !noted[0].not_now);

    bridge.db().waive_owed_share_keys(ROOT, [ADDED], NOW).unwrap();
    // The next look within the hour does not compare again.
    run(bridge.look_for_own_shared_folders(NOW + LOOK_EVERY));
    assert_eq!(comparisons(&seen), 1);
    run(bridge.look_for_own_shared_folders(NOW + COMPARE_EVERY));
    assert_eq!(comparisons(&seen), 2);
    let noted = bridge.db().owed_share_keys_to_ask(ROOT).unwrap();
    assert_eq!(noted.len(), 1);
    assert!(noted[0].found && noted[0].not_now, "the answer stays");

    // The person moves it in on this device now: the note is the one of that change, and it is asked about again.
    let revision = bridge.db().account_revision();
    bridge.db().owe_share_key(ROOT, ADDED, false, revision).unwrap();
    let noted = bridge.db().owed_share_keys_to_ask(ROOT).unwrap();
    assert!(!noted[0].found && !noted[0].made_here && !noted[0].not_now);
}

#[test]
fn what_changed_a_moment_ago_waits() {
    let (bridge, seen, _temp, _fixture) = compared_world();
    listed(bridge.db(), ADDED, "/Trip/ferry.pdf", Some(ROOT), ItemKind::File, NOW);

    run(bridge.look_for_own_shared_folders(NOW));
    assert_eq!(comparisons(&seen), 1);
    assert!(bridge.db().owed_share_keys_to_ask(ROOT).unwrap().is_empty());
    assert!(!bridge.take_noted_for_members());

    // The next look is not there yet; the one after what came in has settled compares again.
    run(bridge.look_for_own_shared_folders(NOW + 300));
    assert_eq!(comparisons(&seen), 1);
    run(bridge.look_for_own_shared_folders(NOW + LOOK_EVERY + 1));
    assert_eq!(comparisons(&seen), 2);
    let noted = bridge.db().owed_share_keys_to_ask(ROOT).unwrap();
    assert_eq!(noted.len(), 1);
    assert_eq!(noted[0].item, ADDED);
    // The windows are told once.
    assert!(bridge.take_noted_for_members());
    assert!(!bridge.take_noted_for_members());
    // Everything was compared: the folder has its hour again.
    run(bridge.look_for_own_shared_folders(NOW + 2 * LOOK_EVERY + 2));
    assert_eq!(comparisons(&seen), 2);
}

#[test]
fn what_the_pull_brings_is_compared_once_it_settled() {
    let (bridge, seen, _temp, _fixture) = compared_world();
    run(bridge.look_for_own_shared_folders(NOW));
    assert_eq!(comparisons(&seen), 1);

    // Moved in on another device: its own time is old.
    listed(bridge.db(), ADDED, "/Trip/ferry.pdf", Some(ROOT), ItemKind::File, EARLIER);
    bridge.note_pulled_for_members(&[ADDED.to_string()], NOW + 60);
    run(bridge.look_for_own_shared_folders(NOW + LOOK_EVERY));
    assert_eq!(comparisons(&seen), 1);
    run(bridge.look_for_own_shared_folders(NOW + 60 + LOOK_EVERY + 1));
    assert_eq!(comparisons(&seen), 2);
    let noted = bridge.db().owed_share_keys_to_ask(ROOT).unwrap();
    assert_eq!(noted.len(), 1);
    assert_eq!(noted[0].item, ADDED);
}

#[test]
fn what_is_in_no_shared_folder_asks_for_no_look() {
    const ELSE: &str = "20000000-0000-4000-8000-0000000000d5";
    let (bridge, seen, _temp, _fixture) = compared_world();
    run(bridge.look_for_own_shared_folders(NOW));
    assert_eq!(comparisons(&seen), 1);

    listed(bridge.db(), ELSE, "/Else.pdf", None, ItemKind::File, EARLIER);
    bridge.note_pulled_for_members(&[ELSE.to_string()], NOW + 60);
    run(bridge.look_for_own_shared_folders(NOW + 60 + LOOK_EVERY + 1));
    assert_eq!(comparisons(&seen), 1);
}

/// Beside a step the shared folders are looked at, and a search index that has to be made anew stays for the tick.
#[test]
fn a_look_beside_a_step_leaves_the_search_index_to_the_tick() {
    let (bridge, seen, _temp, _fixture) = compared_world();
    listed(bridge.db(), ADDED, "/Trip/ferry.pdf", Some(ROOT), ItemKind::File, EARLIER);
    bridge.db().mark_shared_index_dirty(ROOT).unwrap();

    assert!(run(bridge.maintain_members_after_a_pull_beside(NOW)), "what the folder does not hold is asked about");

    assert_eq!(comparisons(&seen), 1);
    assert_eq!(count(&seen, "/search-index/"), 0, "{seen:?}");
    assert_eq!(bridge.db().dirty_shared_index_roots().unwrap(), vec![ROOT.to_string()]);
}
