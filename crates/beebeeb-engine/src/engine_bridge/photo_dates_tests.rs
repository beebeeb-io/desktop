//! fa2-photos: the dates of a photo's row.
//!
//! The server's `created_at` is kept from every list that carries it, and of the operations only `file_dates` moves it.
//! The day in the photo's encrypted record goes before it. A thumbnail the server
//! stored (it sends `{id, has_thumbnail}`, names no version and bumps no time of the row) leaves the row's own times
//! alone, in the live tick's real path (`prepare_owned_sync_op`, then `apply_sync_op`); a new version still takes this
//! PC's clock, as before. The lane's run 2 (2026-12-14) showed a photo taken on 2026-11-08 under "Today 21:25" after its
//! thumbnails were replaced: the op's enrichment made it look like a version op, and the apply stamped the clock.

use super::*;
use crate::api_client::SyncOp;

const KEY: [u8; 32] = [37u8; 32];
const PHOTO: &str = "0e000000-0000-4000-8000-0000000000f2";
/// 2019-02-09 12:00:00 UTC: when the phone says the photo was taken, as the server sent it.
const TAKEN: i64 = 1_549_713_600;
const TAKEN_TEXT: &str = "2019-02-09T12:00:00+00:00";
/// 2026-11-08 09:30:00 UTC: when the upload ended on the server (`updated_at`).
const LISTED: i64 = 1_794_130_200;
const NOW: i64 = 1_797_000_000;

fn bridge_in(dir: &Path) -> (Arc<StateDb>, EngineBridge) {
    let db = Arc::new(StateDb::open(dir.join("state.db")).unwrap());
    let api = Arc::new(ApiClient::new("http://127.0.0.1:9".into(), "token".into(), KEY));
    let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
    (db, bridge)
}

#[allow(deprecated)]
fn name() -> String {
    beebeeb_core::encrypt::encrypt_name(
        &beebeeb_core::kdf::MasterKey::from_bytes(KEY),
        PHOTO,
        "IMG_0001.heic",
        Some("image/heic"),
    )
    .unwrap()
}

/// The photo as a snapshot lists it.
fn node() -> serde_json::Value {
    serde_json::json!({
        "id": PHOTO, "parent_id": serde_json::Value::Null, "name_encrypted": name(), "size_bytes": 1_200_000,
        "is_folder": false, "version_number": 1, "is_trashed": false,
        "created_at": TAKEN_TEXT, "updated_at": LISTED,
    })
}

fn list(bridge: &EngineBridge) {
    process_metadata_row(bridge, &node(), "", NOW, RowSource::Snapshot, &mut Vec::new()).unwrap();
}

fn local(db: &StateDb) {
    let mut row = db.get_file(PHOTO).unwrap().unwrap();
    row.status = FileStatus::Local;
    db.upsert_file(&row).unwrap();
}

/// What `sync_tick` does with one op: the enrichment, then the apply.
async fn tick(bridge: &EngineBridge, dir: &Path, op: SyncOp) {
    let op = crate::engine_bridge::syncflow::prepare_owned_sync_op(bridge, &op)
        .await
        .expect("the op is prepared")
        .expect("the op is carried through");
    crate::engine_bridge::syncflow::apply_sync_op(bridge, dir, &op, NOW, &mut Vec::new()).expect("the op is applied");
}

fn thumbnail_ops() -> Vec<SyncOp> {
    vec![
        SyncOp {
            seq_id: 11,
            op_type: "file_update".into(),
            payload: serde_json::json!({ "id": PHOTO, "has_thumbnail": true }),
        },
        SyncOp {
            seq_id: 12,
            op_type: "file_update".into(),
            payload: serde_json::json!({ "id": PHOTO, "has_large_thumbnail": true }),
        },
    ]
}

#[tokio::test]
async fn a_listed_row_keeps_the_servers_creation_time_and_an_op_leaves_it() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    assert_eq!(db.server_created_at(PHOTO).unwrap(), None);
    list(&bridge);
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
    assert_eq!(db.get_file(PHOTO).unwrap().unwrap().modified_at, LISTED);
    // An op names no creation time: the stored one stays, whatever the op is.
    for op in thumbnail_ops() {
        tick(&bridge, dir.path(), op).await;
    }
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
    // A list again (the row is skipped as unchanged) still says it.
    local(&db);
    list(&bridge);
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
}

#[tokio::test]
async fn a_thumbnail_the_server_stored_does_not_move_a_photo_not_on_this_mac() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    for op in thumbnail_ops() {
        tick(&bridge, dir.path(), op).await;
    }
    let row = db.get_file(PHOTO).unwrap().unwrap();
    assert_eq!(
        (row.modified_at, row.remote_updated_at),
        (LISTED, LISTED),
        "a thumbnail op stamped this PC's clock on the row"
    );
}

#[tokio::test]
async fn a_thumbnail_the_server_stored_does_not_move_a_downloaded_photo() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    local(&db);
    for op in thumbnail_ops() {
        tick(&bridge, dir.path(), op).await;
    }
    let row = db.get_file(PHOTO).unwrap().unwrap();
    assert_eq!(
        (row.modified_at, row.remote_updated_at),
        (LISTED, LISTED),
        "a thumbnail op stamped this PC's clock on the row"
    );
}

/// The guard the other way: an op that names a version is a new version, and takes this PC's clock as it always did.
#[tokio::test]
async fn a_new_version_still_takes_this_pcs_clock() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    let op = SyncOp {
        seq_id: 13,
        op_type: "file_update".into(),
        payload: serde_json::json!({
            "id": PHOTO, "name_encrypted": name(), "size_bytes": 1_300_000, "version_number": 2,
            "current_object_version_id": "ov-2",
        }),
    };
    tick(&bridge, dir.path(), op).await;
    let row = db.get_file(PHOTO).unwrap().unwrap();
    assert!(
        row.modified_at > LISTED,
        "a new version is a change as of now: {}",
        row.modified_at
    );
    assert_eq!(row.size_bytes, 1_300_000);
    // And still the same capture time.
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
}

/// 2015-06-15 09:34:56 UTC, in the record of the photo.
const DAY: i64 = 1_434_360_896;
const UPLOADED_TEXT: &str = "2026-11-08T09:30:00+00:00";

/// The photo's sealed name with `day` in its record, under the key of `master`.
fn sealed_with(master: [u8; 32], name: &str, day: Option<i64>) -> String {
    crate::content_record::ContentRecord {
        taken_ms: day.map(|secs| secs * 1_000),
        ..crate::content_record::ContentRecord::UNRECORDED
    }
    .seal_name(&file_key_for(&master, PHOTO), name, Some("image/heic"))
    .unwrap()
}

fn list_named(bridge: &EngineBridge, sealed: &str, created_at: &str) {
    let mut row = node();
    row["name_encrypted"] = serde_json::json!(sealed);
    row["created_at"] = serde_json::json!(created_at);
    process_metadata_row(bridge, &row, "", NOW, RowSource::Snapshot, &mut Vec::new()).unwrap();
}

fn dates_op(sealed: &str) -> SyncOp {
    SyncOp {
        seq_id: 14,
        op_type: "file_dates".into(),
        payload: serde_json::json!({ "id": PHOTO, "name_encrypted": sealed, "created_at": UPLOADED_TEXT }),
    }
}

/// The date Photos shows the photo by.
fn shown(db: &StateDb) -> i64 {
    let rows = crate::drive_v2::model::live_rows_dated(db).unwrap();
    let (row, _, taken) = rows.iter().find(|(row, _, _)| row.file_id == PHOTO).unwrap();
    crate::drive_v2::model::photo_date(row.modified_at, *taken)
}

#[test]
fn the_day_of_the_record_goes_before_the_servers_date_and_a_list_without_a_day_leaves_it() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    assert_eq!((db.photo_taken_at(PHOTO).unwrap(), shown(&db)), (None, TAKEN));
    list_named(&bridge, &sealed_with(KEY, "IMG_0001.heic", Some(DAY)), UPLOADED_TEXT);
    assert_eq!(db.photo_taken_at(PHOTO).unwrap(), Some(DAY));
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(LISTED));
    assert_eq!(shown(&db), DAY);
    // Renamed by an app that writes no day: the day stays.
    list_named(&bridge, &sealed_with(KEY, "Harbour.heic", None), UPLOADED_TEXT);
    assert_eq!(db.photo_taken_at(PHOTO).unwrap(), Some(DAY));
    assert_eq!(shown(&db), DAY);
    // A day before 1970 is a day like any other.
    list_named(&bridge, &sealed_with(KEY, "Harbour.heic", Some(-86_400)), UPLOADED_TEXT);
    assert_eq!(shown(&db), -86_400);
}

#[tokio::test]
async fn a_dates_op_changes_the_dates_and_nothing_else_of_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    // An id that is not here makes no row.
    let sealed = sealed_with(KEY, "Another name.heic", Some(DAY));
    tick(&bridge, dir.path(), dates_op(&sealed)).await;
    assert!(db.get_file(PHOTO).unwrap().is_none());

    list(&bridge);
    let before = db.get_file(PHOTO).unwrap().unwrap();
    let applied = crate::engine_bridge::syncflow::apply_sync_op(
        &bridge,
        dir.path(),
        &dates_op(&sealed),
        NOW,
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(applied, [PHOTO]);
    assert_eq!(db.photo_taken_at(PHOTO).unwrap(), Some(DAY));
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(LISTED));
    let after = db.get_file(PHOTO).unwrap().unwrap();
    assert_eq!(
        (after.path, after.modified_at, after.remote_updated_at, after.size_bytes),
        (before.path, before.modified_at, before.remote_updated_at, before.size_bytes)
    );
}

#[tokio::test]
async fn a_dates_op_without_a_day_or_that_does_not_open_leaves_the_photo_where_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    for sealed in [
        sealed_with(KEY, "IMG_0001.heic", None),
        sealed_with([38u8; 32], "IMG_0001.heic", Some(DAY)),
    ] {
        tick(&bridge, dir.path(), dates_op(&sealed)).await;
        assert_eq!(db.photo_taken_at(PHOTO).unwrap(), None);
        assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
    }
    // With a day known here the server's date may move: the photo is shown by its day.
    tick(&bridge, dir.path(), dates_op(&sealed_with(KEY, "IMG_0001.heic", Some(DAY)))).await;
    db.set_server_created_at(PHOTO, TAKEN).unwrap();
    tick(&bridge, dir.path(), dates_op(&sealed_with(KEY, "IMG_0001.heic", None))).await;
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(LISTED));
    assert_eq!(shown(&db), DAY);
}

#[test]
fn an_item_listed_in_a_shared_folder_gets_its_day_and_keeps_it_without_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    let entry = db.get_file(PHOTO).unwrap().unwrap();
    let key = file_key_for(&KEY, PHOTO);
    let listed = |day: i64, created_at: &str| {
        serde_json::json!({
            "id": PHOTO, "name_encrypted": sealed_with(KEY, "IMG_0001.heic", Some(day)), "created_at": created_at,
        })
    };
    let note = crate::engine_bridge::shared_roots::note_days_of_a_shared_item;
    note(&db, &listed(DAY, UPLOADED_TEXT), &entry, Some(&key)).unwrap();
    assert_eq!(db.photo_taken_at(PHOTO).unwrap(), Some(DAY));
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(LISTED));
    // The record does not open without a key: the day stays, the server's date is in the open.
    note(&db, &listed(DAY + 86_400, TAKEN_TEXT), &entry, None).unwrap();
    assert_eq!(db.photo_taken_at(PHOTO).unwrap(), Some(DAY));
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
}
