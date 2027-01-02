//! mac-261: a Finder listing reads its container through the parent index, in one read of the state. Part 1: the
//! set and every field are what the scan-every-row listing gave (the test keeps that listing as its reference);
//! Finder drops any item a listing leaves out. Part 2: the time on 300,000 rows.

use super::*;
use crate::state_db::FileContractState;

/// The listing as it was before mac-261: every row, the contract's parent per row, the rules per container.
fn reference_listing(db: &StateDb, container_id: &str) -> Vec<FileProviderItemPayload> {
    let backups = crate::backup_protect::BackupsTree::read(db);
    if is_trash_container(container_id) {
        return db
            .list_files()
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.status == FileStatus::Trashing && !parent_row_is_trashing(db, entry))
            .filter(|entry| !backups.is_hidden(&entry.path))
            .map(|entry| file_entry_payload_for_db(db, &entry, FP_TRASH_APPLE))
            .collect();
    }
    if is_file_provider_root(container_id) {
        return db
            .list_files()
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.status != FileStatus::Trashing)
            .filter(|entry| {
                let contract = db.get_file_contract_state(&entry.file_id).ok().flatten();
                let parent = match &contract {
                    Some(contract) => contract.parent_id.clone(),
                    None => entry.parent_id.clone(),
                };
                parent.is_none()
                    && !entry.path.trim_matches('/').is_empty()
                    && contract
                        .map(|contract| contract.namespace == Namespace::MyFiles)
                        .unwrap_or(true)
            })
            .map(|entry| file_entry_payload_for_db(db, &entry, FP_ROOT_APPLE))
            .collect();
    }
    let container_is_trashed = db
        .get_file(container_id)
        .ok()
        .flatten()
        .map(|entry| entry.status == FileStatus::Trashing)
        .unwrap_or(false);
    db.list_files()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            db.get_file_contract_state(&entry.file_id)
                .ok()
                .flatten()
                .and_then(|contract| contract.parent_id)
                .as_deref()
                == Some(container_id)
        })
        .filter(move |entry| container_is_trashed || entry.status != FileStatus::Trashing)
        .filter(|entry| !backups.is_hidden(&entry.path))
        .map(|entry| file_entry_payload_for_db(db, &entry, container_id))
        .collect()
}

fn seed(db: &StateDb, id: &str, path: &str, parent: Option<&str>, kind: ItemKind, status: FileStatus) {
    db.upsert_file(&FileEntry {
        file_id: id.into(),
        path: path.into(),
        status,
        size_bytes: 7,
        modified_at: 5,
        content_hash: None,
        remote_updated_at: 5,
        parent_id: parent.map(str::to_string),
        item_kind: kind.clone(),
    })
    .unwrap();
    let mut contract: FileContractState = db.get_file_contract_state(id).unwrap().unwrap();
    contract.item_kind = kind;
    contract.parent_id = parent.map(str::to_string);
    db.set_file_contract_state(&contract).unwrap();
}

fn as_sorted_json(mut items: Vec<FileProviderItemPayload>) -> Vec<serde_json::Value> {
    items.sort_by(|a, b| a.identifier.cmp(&b.identifier));
    items.iter().map(|item| serde_json::to_value(item).unwrap()).collect()
}

#[test]
fn listing_by_parent_equals_the_scan_listing_field_by_field() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let (file, folder, local, trashing) = (
        ItemKind::File,
        ItemKind::Folder,
        FileStatus::Local,
        FileStatus::Trashing,
    );
    seed(&db, "a", "/a.txt", None, file.clone(), local.clone());
    seed(&db, "docs", "/Docs", None, folder.clone(), local.clone());
    seed(&db, "sub", "/Docs/sub", Some("docs"), folder.clone(), local.clone());
    seed(
        &db,
        "x",
        "/Docs/sub/x.txt",
        Some("sub"),
        file.clone(),
        FileStatus::CloudOnly,
    );
    seed(&db, "n", "/Docs/n.txt", Some("docs"), file.clone(), local.clone());
    seed(&db, "empty", "/Empty", None, folder.clone(), local.clone());
    // A trashed folder with children, and rows at the top of trash.
    seed(&db, "old", "/Old", None, folder.clone(), trashing.clone());
    seed(&db, "oldc", "/Old/c.txt", Some("old"), file.clone(), trashing.clone());
    seed(&db, "oldd", "/Old/d", Some("old"), folder.clone(), trashing.clone());
    seed(
        &db,
        "gone",
        "/Docs/gone.txt",
        Some("docs"),
        file.clone(),
        trashing.clone(),
    );
    seed(&db, "gone-root", "/gone2.txt", None, file.clone(), trashing.clone());
    // Backups with a device manifest.
    seed(&db, "bk", "Backups", None, folder.clone(), local.clone());
    assert!(db
        .set_system_role("bk", Some(beebeeb_types::backup::SystemRole::BackupsRoot))
        .unwrap());
    seed(&db, "dev", "Backups/TestPC", Some("bk"), folder.clone(), local.clone());
    seed(
        &db,
        "man",
        "Backups/TestPC/.device.json",
        Some("dev"),
        file.clone(),
        local.clone(),
    );
    seed(
        &db,
        "pics",
        "Backups/TestPC/Pictures",
        Some("dev"),
        folder.clone(),
        local.clone(),
    );
    seed(
        &db,
        "man-gone",
        "Backups/TestPC/.device.json",
        Some("dev"),
        file.clone(),
        trashing.clone(),
    );
    // A shared item (listed nowhere here: the folder "Shared with me" is not in Finder), a row with no
    // name, a row whose parent row is missing.
    seed(
        &db,
        "shared",
        "Shared with me/Team",
        None,
        folder.clone(),
        local.clone(),
    );
    let mut contract = db.get_file_contract_state("shared").unwrap().unwrap();
    contract.namespace = Namespace::SharedWithMe;
    db.set_file_contract_state(&contract).unwrap();
    seed(&db, "noname", "/", None, file.clone(), local.clone());
    seed(&db, "orphan", "/orph.txt", Some("missing"), file.clone(), local.clone());
    seed(
        &db,
        "orphan-trash",
        "/orph2.txt",
        Some("missing"),
        file.clone(),
        trashing.clone(),
    );

    for container in [
        FP_ROOT_APPLE,
        FP_ROOT,
        FP_TRASH_APPLE,
        "docs",
        "sub",
        "old",
        "bk",
        "dev",
        "missing",
        "empty",
    ] {
        let expected = as_sorted_json(reference_listing(&db, container));
        let got = as_sorted_json(list_file_provider_items(&db, container));
        assert_eq!(got, expected, "container {container}");
    }
    // The sets are not empty by accident.
    let ids = |c: &str| -> Vec<String> {
        let mut v: Vec<String> = list_file_provider_items(&db, c)
            .into_iter()
            .map(|i| i.identifier)
            .collect();
        v.sort();
        v
    };
    assert_eq!(ids(FP_ROOT_APPLE), ["a", "bk", "docs", "empty"]);
    assert_eq!(ids(FP_TRASH_APPLE), ["gone", "gone-root", "old", "orphan-trash"]);
    assert_eq!(ids("docs"), ["n", "sub"]);
    assert_eq!(ids("old"), ["oldc", "oldd"]);
    assert_eq!(ids("dev"), ["pics"]);
    assert_eq!(ids("missing"), ["orphan"]);
    assert!(ids("namespace:shared_with_me").is_empty());
}

/// 300,000 seeded rows: the root and a 4,500-row folder list in time. An unoptimised build prints and holds nothing.
#[test]
fn listing_by_parent_on_300k_rows_is_fast() {
    const TOTAL: usize = 300_000;
    const BIG: usize = 4_500;
    let dir = tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    {
        let mut conn = rusqlite::Connection::open(&path).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO files (file_id, path, status, size_bytes, modified_at, remote_updated_at, parent_id, item_kind)
                     VALUES (?1, ?2, 'local', 10, 1, 1, ?3, ?4)",
                )
                .unwrap();
            insert
                .execute(rusqlite::params!["big", "/Big", Option::<String>::None, "folder"])
                .unwrap();
            for i in 0..BIG {
                insert
                    .execute(rusqlite::params![
                        format!("big-{i}"),
                        format!("/Big/f{i}.bin"),
                        "big",
                        "file"
                    ])
                    .unwrap();
            }
            // 200 top-level folders holding the rest.
            for d in 0..200 {
                insert
                    .execute(rusqlite::params![
                        format!("d{d}"),
                        format!("/D{d}"),
                        Option::<String>::None,
                        "folder"
                    ])
                    .unwrap();
            }
            for i in 0..(TOTAL - BIG - 201) {
                let d = i % 200;
                insert
                    .execute(rusqlite::params![
                        format!("r{i}"),
                        format!("/D{d}/r{i}.bin"),
                        format!("d{d}"),
                        "file"
                    ])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
    }
    assert_eq!(db.list_files().unwrap().len(), TOTAL);
    let time = |container: &str| {
        let start = std::time::Instant::now();
        let items = list_file_provider_items(&db, container);
        (items.len(), start.elapsed().as_secs_f64() * 1000.0)
    };
    let (root_n, root_ms) = time(FP_ROOT_APPLE);
    let (big_n, big_ms) = time("big");
    println!(
        "mac-261 listing root: {root_n} rows in {root_ms:.1} ms; 4,500-row folder: {big_n} rows in {big_ms:.1} ms"
    );
    assert_eq!(root_n, 201);
    assert_eq!(big_n, BIG);
    // The optimised build only: the plain suite's debug build measures and prints.
    // `BEEBEEB_OPT_LEVEL` comes from the crate's build.rs: set whatever `debug-assertions` is.
    let optimised = option_env!("BEEBEEB_OPT_LEVEL").is_some_and(|level| level != "0");
    println!("mac-261 budget asserted: {optimised}");
    if optimised {
        assert!(root_ms <= 50.0, "root {root_ms} ms");
        assert!(big_ms <= 50.0, "folder {big_ms} ms");
    }
}
