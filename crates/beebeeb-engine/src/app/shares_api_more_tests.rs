//! `Engine::share_change`'s answer to a 403 (ported from the Tauri shell's
//! `share_v2/reads_tests.rs::a_403_on_set_access_is_not_a_signed_out_session`): a 403 is Beebeeb refusing this
//! account the change (a frozen account, sharing paused), never a session that ended. Against the fake API on
//! loopback, every share route answering the status under test; the session is put in memory as a sign-in and an
//! unlock leave it. Then the question about the person's own items in a shared folder: what was found there.
//! Every id is invented.

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use serde_json::json;

use super::super::{Engine, EngineConfig};
use super::*;
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::{FileEntry, OperationKind, PendingOperation};
use crate::test_api::{FakeApi, Reply, Request};

const INVITE: &str = "b0000000-0000-4000-8000-000000000501";
const REQUEST: &str = "b0000000-0000-4000-8000-000000000502";
const OWNER_ID: &str = "d0000000-0000-4000-8000-000000000501";
const OWNER_EMAIL: &str = "owner@example.eu";
const MASTER: [u8; 32] = [5; 32];
const TRIP: &str = "a0000000-0000-4000-8000-000000000511";
const MADE: &str = "a0000000-0000-4000-8000-000000000512";
const LEFT: &str = "a0000000-0000-4000-8000-000000000513";
const FOUND: &str = "a0000000-0000-4000-8000-000000000514";
const ADDED: &str = "a0000000-0000-4000-8000-000000000515";
const OTHER: &str = "a0000000-0000-4000-8000-000000000516";

fn engine_at(base: &str, slot: &str) -> Engine<MemoryCredentials> {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: slot.into(),
        state_dir: crate::state_paths::init_for_test(),
        api_base: base.to_string(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens");
    let _writes = engine.writes.write().unwrap();
    engine
        .acct
        .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
    *engine.acct.session.lock().unwrap() = Some(Session {
        token: "an-invented-session-token".into(),
        master_key: MASTER,
        email: Some(OWNER_EMAIL.into()),
    });
    drop(_writes);
    engine.remember_session_user_id(Some(OWNER_ID.into()));
    engine.set_auth_present(true);
    engine
}

#[test]
fn a_403_on_set_access_is_not_a_signed_out_session() {
    let status = Arc::new(AtomicU16::new(200));
    let code = status.clone();
    let api = FakeApi::start(Arc::new(move |_req: &Request| {
        match code.load(Ordering::SeqCst) {
            200 => Reply::ok(json!({})),
            // The body an account-frozen refusal carries.
            403 => Reply::json(403, json!({ "error": "account_frozen" })),
            other => Reply::json(other, json!({ "error": "a server body" })),
        }
    }));
    let engine = engine_at(&api.base, "an-invented-shares-403-slot");
    let session = engine.session_turn();
    let changes = [
        ShareChange::SetAccess {
            invite_id: INVITE.into(),
            can_edit: true,
        },
        ShareChange::RemoveMember {
            invite_id: INVITE.into(),
        },
        ShareChange::Accept {
            invite_id: INVITE.into(),
        },
        ShareChange::CloseRequest {
            request_id: REQUEST.into(),
        },
    ];
    let mut checked = 0;
    for (answer, want) in [
        (200, Ok(())),
        (403, Err(ShareChangeError::Refused)),
        (401, Err(ShareChangeError::SessionEnded)),
        (500, Err(ShareChangeError::Refused)),
    ] {
        status.store(answer, Ordering::SeqCst);
        for change in &changes {
            let sent_before = api.routes().len();
            let got = engine.share_change(session, change);
            assert_eq!(got, want, "{change:?} answered {answer}");
            assert_eq!(api.routes().len(), sent_before + 1, "one request for {change:?}");
            checked += 1;
        }
    }
    assert_eq!(checked, 16);
    // The case the Tauri test named, once more by itself: a frozen account is not a signed-out session.
    status.store(403, Ordering::SeqCst);
    let set_access = engine.share_change(session, &changes[0]);
    assert_ne!(set_access, Err(ShareChangeError::SessionEnded));
    assert_eq!(set_access, Err(ShareChangeError::Refused));
    assert!(
        api.routes()
            .iter()
            .any(|route| route == &format!("PATCH /api/v1/shares/invites/{INVITE}")),
        "set access is the PATCH of the invite"
    );
}

/// The server's side of one folder shared with one person, that holds no key of an item yet.
fn trip_api() -> FakeApi {
    let folder_key = FileKey::from_bytes([9; 32]);
    let custody = keys::wrap_folder_custody(&MasterKey::from_bytes(MASTER), TRIP, &folder_key).unwrap();
    let custody = base64::engine::general_purpose::STANDARD.encode(custody);
    FakeApi::start(Arc::new(move |req: &Request| {
        let route = req.route();
        if route == format!("GET {SENT}") {
            Reply::ok(json!({ "invites": [{
                "id": INVITE, "file_id": TRIP, "is_folder_share": true, "status": "approved",
                "recipient_email": "jonas@example.eu", "permission": "read",
            }] }))
        } else if route == format!("GET {MINE}") {
            Reply::ok(json!({ "shares": [] }))
        } else if route == format!("GET {FOLDER_LINKS}") {
            Reply::ok(json!({ "links": [] }))
        } else if route == format!("GET {SHARED_FOLDERS}/{TRIP}") {
            Reply::ok(json!({ "owner_wrapped_folder_key": custody, "key_version": 1 }))
        } else if route == format!("GET {SHARED_FOLDERS}/{TRIP}/keys") {
            Reply::ok(json!({ "keys": [], "next_cursor": null }))
        } else if route == format!("POST {SHARED_FOLDERS}/{TRIP}/keys") {
            Reply::ok(json!({}))
        } else {
            Reply::error(404, "not_found")
        }
    }))
}

/// Writes one row of the list as the server's answer leaves it.
fn put_row(db: &StateDb, id: &str, path: &str, kind: ItemKind, parent: Option<&str>, status: FileStatus) {
    let entry = FileEntry {
        file_id: id.into(),
        path: path.into(),
        status,
        size_bytes: 10,
        modified_at: 1_794_000_000,
        content_hash: None,
        remote_updated_at: 1_794_000_000,
        parent_id: parent.map(str::to_string),
        item_kind: kind,
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.item_kind = entry.item_kind.clone();
        contract.parent_id = entry.parent_id.clone();
    })
    .unwrap();
}

/// The local state of that folder: two files made on this computer, and one that was found there, whose name does not
/// open here.
fn trip_state(engine: &Engine<MemoryCredentials>) -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    for (id, path, kind) in [
        (TRIP, "/Trip", ItemKind::Folder),
        (MADE, "/Trip/plan.pdf", ItemKind::File),
        (LEFT, "/Trip/budget.xlsx", ItemKind::File),
        (FOUND, "/Trip/ferry.pdf", ItemKind::File),
    ] {
        put_row(&db, id, path, kind, (id != TRIP).then_some(TRIP), FileStatus::CloudOnly);
    }
    db.set_owner(&Identity::new(Some(OWNER_ID), Some(OWNER_EMAIL))).unwrap();
    let revision = db.account_revision();
    db.owe_share_key(TRIP, MADE, true, revision).unwrap();
    db.owe_share_key(TRIP, LEFT, true, revision).unwrap();
    db.owe_left_out_share_keys(TRIP, [FOUND], revision).unwrap();
    engine.use_local_state_for_test(path);
    (dir, db)
}

fn listed<'a>(folder: &'a OnlyYours, id: &str) -> &'a OnlyYoursItem {
    folder.items.iter().find(|item| item.id == id).expect("the item is listed")
}

#[test]
fn an_item_found_there_is_listed_without_a_day() {
    let api = trip_api();
    let engine = engine_at(&api.base, "an-invented-found-there-slot");
    let _state = trip_state(&engine);
    let asked = engine.files_only_yours(engine.session_turn()).unwrap();
    assert_eq!(asked.len(), 1);

    let found = listed(&asked[0], FOUND);
    assert!(found.found && !found.moved);
    assert_eq!(found.added_at, None, "when it was noted is not when it came in");
    let made = listed(&asked[0], MADE);
    assert!(!made.found && !made.moved);
    assert!(made.added_at.is_some());
}

#[test]
fn an_item_that_could_not_be_shared_is_asked_about_later() {
    let api = trip_api();
    let engine = engine_at(&api.base, "an-invented-asked-later-slot");
    let (_dir, db) = trip_state(&engine);
    let session = engine.session_turn();
    let asked = engine.files_only_yours(session).unwrap();
    assert_eq!(listed(&asked[0], LEFT).can_share, Ok(()));
    assert_eq!(listed(&asked[0], FOUND).can_share, Err(WhyNot::NameUnreadable));

    let shared = engine.share_these(session, TRIP, &[MADE.to_string()], &asked[0]).unwrap();
    assert_eq!(shared.shared, [MADE]);
    assert!(!shared.incomplete);
    let owed = db.owed_share_keys_to_ask(TRIP).unwrap();
    let not_now = |id: &str| owed.iter().find(|owed| owed.item == id).map(|owed| owed.not_now);
    assert_eq!(not_now(MADE), None, "it is shared");
    assert_eq!(not_now(LEFT), Some(true), "it could be shared and was left out");
    assert_eq!(not_now(FOUND), Some(false), "it was no choice");
}

#[test]
fn the_number_of_what_was_noted_moves_with_every_note_and_answer_and_asks_beebeeb_nothing() {
    let api = trip_api();
    let engine = engine_at(&api.base, "an-invented-only-yours-notes-slot");
    let (_dir, db) = trip_state(&engine);
    let session = engine.session_turn();
    let noted = || engine.only_yours_notes(session).expect("the local state is this session's");
    let asked_before = api.routes().len();

    let first = noted();
    assert_eq!(noted(), first, "nothing came and nothing was answered");

    db.owe_share_key(TRIP, ADDED, true, db.account_revision()).unwrap();
    let one_more = noted();
    assert_ne!(one_more, first, "one more item waits");

    assert_eq!(db.waive_owed_share_keys(TRIP, [MADE], 1_794_000_000).unwrap(), 1);
    let answered = noted();
    assert_ne!(answered, one_more, "one was answered \"Not now\"");

    db.enqueue_operation(&PendingOperation {
        op_id: "op-left".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some(LEFT.into()),
        parent_id: None,
        target_path: Some("x".into()),
        metadata_json: None,
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 5,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 1,
        updated_at: 1,
    })
    .unwrap();
    assert_ne!(noted(), answered, "a change of one waits in the queue");
    assert_eq!(api.routes().len(), asked_before, "no request");

    engine.lock();
    assert_eq!(engine.only_yours_notes(session), None);
}

#[test]
fn the_number_moves_when_an_item_can_be_shared_and_not_when_it_is_opened() {
    let api = trip_api();
    let engine = engine_at(&api.base, "an-invented-can-be-shared-slot");
    let (_dir, db) = trip_state(&engine);
    let session = engine.session_turn();
    let noted = || engine.only_yours_notes(session).expect("the local state is this session's");
    let asked_before = api.routes().len();

    let first = noted();
    db.set_status(LEFT, FileStatus::Uploading).unwrap();
    assert_ne!(noted(), first, "it is being sent");
    db.set_status(LEFT, FileStatus::Local).unwrap();
    assert_eq!(noted(), first, "it was sent");

    db.set_status(LEFT, FileStatus::CloudOnly).unwrap();
    assert_eq!(noted(), first, "it was made online only");
    db.set_status(LEFT, FileStatus::Local).unwrap();
    assert_eq!(noted(), first, "it was opened");

    put_row(&db, ADDED, "/Trip/New", ItemKind::Folder, Some(TRIP), FileStatus::Uploading);
    put_row(&db, LEFT, "/Trip/New/budget.xlsx", ItemKind::File, Some(ADDED), FileStatus::Local);
    let in_new_folder = noted();
    assert_ne!(in_new_folder, first, "it moved into a folder that is being sent");
    db.set_status(ADDED, FileStatus::Local).unwrap();
    let folder_sent = noted();
    assert_ne!(folder_sent, in_new_folder, "the folder it is in was sent");

    db.enqueue_operation(&PendingOperation {
        op_id: "op-added".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some(ADDED.into()),
        parent_id: None,
        target_path: Some("x".into()),
        metadata_json: None,
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 5,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 1,
        updated_at: 1,
    })
    .unwrap();
    assert_ne!(noted(), folder_sent, "a change of the folder it is in waits in the queue");
    db.remove_operation("op-added").unwrap();
    assert_eq!(noted(), folder_sent, "that change is done");

    db.put_owned_key_record(&crate::owner_keys::OwnedKeyRecord {
        file_id: LEFT.into(),
        name_encrypted: "{}".into(),
        ..Default::default()
    })
    .unwrap();
    let with_record = noted();
    assert_ne!(with_record, folder_sent, "its key record came");

    put_row(&db, OTHER, "/Other.txt", ItemKind::File, None, FileStatus::Local);
    assert_eq!(noted(), with_record, "a file in no shared folder");
    assert_eq!(api.routes().len(), asked_before, "no request");
}
