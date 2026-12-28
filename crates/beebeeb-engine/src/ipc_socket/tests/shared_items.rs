//! What others share, in Finder: without the mark nothing is there; with it the folder, its rows, and only looking.

use super::super::shared_items::{LOOK_ONLY, THIS_FOLDER};
use super::*;
use crate::state_db::{FileChange, FpChangeKind};

/// What is refused, and with which words.
mod writes;

const SHARED: Namespace = Namespace::SharedWithMe;
const OWN: Namespace = Namespace::MyFiles;
const EDIT: i64 = PERMISSION_READ | PERMISSION_WRITE;
/// Own items that are written to: only an id of the account's own form has a key.
const MINE: &str = "00000000-0000-0000-0000-00000000cccc";
const OTHER_OWN: &str = "00000000-0000-0000-0000-0000000077aa";

struct Row<'a> {
    id: &'a str,
    path: &'a str,
    parent: Option<&'a str>,
    namespace: Namespace,
    kind: ItemKind,
    status: FileStatus,
    rights: i64,
}

fn seed(db: &StateDb, row: Row<'_>) {
    let entry = FileEntry {
        file_id: row.id.into(),
        path: row.path.into(),
        status: row.status,
        size_bytes: 7,
        modified_at: 5,
        content_hash: None,
        remote_updated_at: 5,
        parent_id: row.parent.map(str::to_string),
        item_kind: row.kind.clone(),
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.item_kind = row.kind;
        contract.parent_id = row.parent.map(str::to_string);
        contract.namespace = row.namespace;
        contract.permission_bits = row.rights;
    })
    .unwrap();
}

fn item(db: &StateDb, id: &str, path: &str, parent: Option<&str>, namespace: Namespace, kind: ItemKind, rights: i64) {
    seed(
        db,
        Row {
            id,
            path,
            parent,
            namespace,
            kind,
            status: FileStatus::CloudOnly,
            rights,
        },
    );
}

/// A shared folder "Team" with a file and a folder in it, a shared file without rights, an own folder called like the
/// folder "Shared with me", and an own file.
fn state(shown: bool) -> (tempfile::TempDir, StateDb) {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    item(&db, "team", "Shared with me/Team", None, SHARED, ItemKind::Folder, EDIT);
    item(&db, "plan", "Shared with me/Team/plan.txt", Some("team"), SHARED, ItemKind::File, EDIT);
    item(&db, "deep", "Shared with me/Team/Deep", Some("team"), SHARED, ItemKind::Folder, PERMISSION_READ);
    item(&db, "loose", "Shared with me/loose.pdf", None, SHARED, ItemKind::File, 0);
    item(&db, "id-3f2a", "/shared with me", None, OWN, ItemKind::Folder, EDIT);
    item(&db, MINE, "/mine.txt", None, OWN, ItemKind::File, EDIT);
    if shown {
        assert!(db.settle_fp_shared(true).unwrap());
    }
    (dir, db)
}

fn ids(items: &[FileProviderItemPayload]) -> Vec<&str> {
    let mut ids: Vec<&str> = items.iter().map(|item| item.identifier.as_str()).collect();
    ids.sort_unstable();
    ids
}

fn named<'a>(items: &'a [FileProviderItemPayload], id: &str) -> &'a FileProviderItemPayload {
    items.iter().find(|item| item.identifier == id).unwrap()
}

fn feed(db: &StateDb, id: &str, kind: FpChangeKind) -> FileProviderChangePayload {
    let change = FileChange {
        seq: 1,
        file_id: id.into(),
        kind,
        old_parent_id: None,
        new_parent_id: None,
    };
    file_provider_change_payloads(db, vec![change]).remove(0)
}

fn single(db: &StateDb, id: &str) -> FileProviderItemPayload {
    file_entry_payload_for_db(db, &db.get_file(id).unwrap().unwrap(), FP_ROOT_APPLE)
}

fn assert_look_only(item: &FileProviderItemPayload) {
    let id = &item.identifier;
    assert_eq!(item.capabilities, CAP_READ, "{id}");
    assert!(item.protected && item.from_a_share && !item.added_by_someone_else, "{id}");
    for words in [
        &item.protected_reason,
        &item.protected_rename_reason,
        &item.protected_move_reason,
        &item.protected_write_reason,
    ] {
        assert_eq!(words.as_deref(), Some(LOOK_ONLY), "{id}");
    }
}

#[test]
fn without_the_mark_nothing_shared_is_there() {
    let (_dir, db) = state(false);
    let root = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert_eq!(ids(&root), [MINE, "id-3f2a"]);
    assert_eq!(named(&root, "id-3f2a").filename, "shared with me");
    assert!(list_file_provider_items(&db, NAMESPACE_SHARED_WITH_ME).is_empty());
    let line = feed(&db, "team", FpChangeKind::Modified);
    assert_eq!((line.kind.as_str(), line.item.is_none()), ("modified", true));
    let line = feed(&db, NAMESPACE_SHARED_WITH_ME, FpChangeKind::Modified);
    assert_eq!((line.kind.as_str(), line.item.is_none()), ("deleted", true));
    let find = |container: &str, name: &str| find_file_provider_child(&db, container, name, "folder").unwrap();
    assert_eq!(find(FP_ROOT_APPLE, "shared with me").unwrap().identifier, "id-3f2a");
    assert!(find(NAMESPACE_SHARED_WITH_ME, "Team").is_none());
}

#[test]
fn an_own_folder_is_found_by_the_name_finder_had_for_it() {
    for shown in [false, true] {
        let (_dir, db) = state(shown);
        let find = |name: &str, kind: &str| find_file_provider_child(&db, FP_ROOT_APPLE, name, kind).unwrap();
        let tip = db.fp_change_tip().unwrap();
        let found = find("shared with me (3f2a)", "folder").unwrap();
        assert_eq!((found.identifier.as_str(), found.filename.as_str()), ("id-3f2a", "shared with me (3f2a)"));
        assert!(found.metadata_version.as_deref().unwrap().ends_with(":beside"), "shown: {shown}");
        let anchor = tip.to_string();
        let page = db.list_file_changes(Some(anchor.as_bytes())).unwrap().unwrap();
        let lines: Vec<_> = page.0.iter().map(|line| (line.file_id.as_str(), line.kind)).collect();
        if shown {
            assert!(lines.is_empty(), "it has that name in Finder now");
        } else {
            assert_eq!(lines, [("id-3f2a", FpChangeKind::Modified)]);
            assert!(find("shared with me (ffff)", "folder").is_none());
            assert!(find("shared with me (3f2a)", "file").is_none());
        }
    }
}

#[test]
fn only_the_mark_of_an_item_makes_it_the_folders_name() {
    use crate::ipc_socket::shared_items::is_marked_container;
    for name in ["Shared with me (c0d2)", "shared with me (3f2a)"] {
        assert!(is_marked_container(name), "{name}");
    }
    for name in [
        "Shared with me",
        "Shared with me (2)",
        "Shared with me c0d2",
        "Team (c0d2)",
        "Shared with mé (c0d2)",
    ] {
        assert!(!is_marked_container(name), "{name}");
    }
}

#[test]
fn with_the_mark_the_folder_is_in_the_root_once_and_holds_what_is_shared() {
    let (_dir, db) = state(true);
    let root = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert_eq!(ids(&root), [MINE, "id-3f2a", NAMESPACE_SHARED_WITH_ME]);
    let folder = named(&root, NAMESPACE_SHARED_WITH_ME);
    assert_eq!((folder.filename.as_str(), folder.kind.as_str()), ("Shared with me", "folder"));
    assert_eq!(folder.parent_identifier, FP_ROOT_APPLE);
    assert_eq!((folder.capabilities, folder.child_item_count), (CAP_READ, Some(2)));
    assert_eq!(folder.protected_reason.as_deref(), Some(THIS_FOLDER));

    let top = list_file_provider_items(&db, NAMESPACE_SHARED_WITH_ME);
    assert_eq!(ids(&top), ["loose", "team"]);
    assert!(top.iter().all(|item| item.parent_identifier == NAMESPACE_SHARED_WITH_ME));
    let inside = list_file_provider_items(&db, "team");
    assert_eq!(ids(&inside), ["deep", "plan"]);
    assert!(inside.iter().all(|item| item.parent_identifier == "team"));

    let line = feed(&db, NAMESPACE_SHARED_WITH_ME, FpChangeKind::Created);
    assert_eq!(line.kind, "created");
    assert_eq!(line.item.unwrap().filename, "Shared with me");
}

/// Also with rights 0 and with the right to edit.
#[test]
fn a_shared_item_is_only_looked_at_and_the_same_on_every_way() {
    let (_dir, db) = state(true);
    for (container, id) in [
        (NAMESPACE_SHARED_WITH_ME, "team"),
        (NAMESPACE_SHARED_WITH_ME, "loose"),
        ("team", "plan"),
        ("team", "deep"),
    ] {
        let listing = list_file_provider_items(&db, container);
        let listed = named(&listing, id);
        assert_look_only(listed);
        let version = listed.metadata_version.as_deref().unwrap();
        assert!(version.ends_with(":shared-ro"), "{version}");
        let fed = feed(&db, id, FpChangeKind::Modified).item.unwrap();
        assert_look_only(&fed);
        assert_eq!(fed.metadata_version, listed.metadata_version, "{id}: the change feed");
        assert_eq!(single(&db, id).metadata_version, listed.metadata_version, "{id}: a single question");
        let found = find_file_provider_child(&db, container, &listed.filename, &listed.kind).unwrap().unwrap();
        assert_eq!(found.metadata_version, listed.metadata_version, "{id}: asked by its name");
    }
    let mine = single(&db, MINE);
    assert!(!mine.from_a_share && !mine.protected);
    assert_ne!(mine.capabilities & CAP_WRITE, 0, "an own item is as it was");
}

#[test]
fn an_own_item_called_like_the_folder_is_shown_beside_it() {
    let (_dir, db) = state(true);
    let root = list_file_provider_items(&db, FP_ROOT_APPLE);
    let own = named(&root, "id-3f2a");
    assert_eq!(own.filename, "shared with me (3f2a)");
    assert_eq!(own.metadata_version, single(&db, "id-3f2a").metadata_version);
    assert!(!own.from_a_share && !own.protected);
    assert_ne!(own.capabilities & CAP_WRITE, 0);
    assert_eq!(db.get_file("id-3f2a").unwrap().unwrap().path, "/shared with me", "its row keeps the name");
    let find = |name: &str| find_file_provider_child(&db, FP_ROOT_APPLE, name, "folder").unwrap().unwrap();
    assert_eq!(find("shared with me (3f2a)").identifier, "id-3f2a");
    assert_eq!(find("shared with me").identifier, NAMESPACE_SHARED_WITH_ME);
}

#[test]
fn a_shared_item_on_its_way_out_is_nowhere() {
    let (_dir, db) = state(true);
    for (id, path, parent, kind) in [
        ("loose", "Shared with me/loose.pdf", None, ItemKind::File),
        ("plan", "Shared with me/Team/plan.txt", Some("team"), ItemKind::File),
    ] {
        seed(
            &db,
            Row {
                id,
                path,
                parent,
                namespace: SHARED,
                kind,
                status: FileStatus::Trashing,
                rights: EDIT,
            },
        );
        let line = feed(&db, id, FpChangeKind::Modified);
        assert_eq!((line.kind.as_str(), line.item.is_none()), ("deleted", true), "{id}");
    }
    assert_eq!(ids(&list_file_provider_items(&db, NAMESPACE_SHARED_WITH_ME)), ["team"]);
    assert_eq!(ids(&list_file_provider_items(&db, "team")), ["deep"]);
    assert!(list_file_provider_items(&db, FP_TRASH_APPLE).is_empty());
}

/// Gone and shared again before Finder asked: what is there now counts.
#[test]
fn a_delete_of_an_item_that_is_back_is_a_change() {
    let (_dir, db) = state(true);
    for id in ["team", NAMESPACE_SHARED_WITH_ME] {
        let line = feed(&db, id, FpChangeKind::Deleted);
        assert_eq!(line.kind, "modified", "{id}");
        assert_eq!(line.item.unwrap().identifier, id);
    }
    db.delete_file("loose").unwrap();
    let line = feed(&db, "loose", FpChangeKind::Deleted);
    assert_eq!((line.kind.as_str(), line.item.is_none()), ("deleted", true));
}

/// It reads as an own row until the owner's list names it; so does a new folder it is in.
#[test]
fn a_new_item_in_a_shared_folder_is_only_looked_at() {
    let (_dir, db) = state(true);
    item(&db, "new", "Shared with me/Team/New", Some("team"), OWN, ItemKind::Folder, EDIT);
    item(&db, "newer", "Shared with me/Team/New/a.txt", Some("new"), OWN, ItemKind::File, EDIT);
    for (container, id) in [("team", "new"), ("new", "newer")] {
        let listing = list_file_provider_items(&db, container);
        let listed = named(&listing, id);
        assert_look_only(listed);
        assert_eq!(single(&db, id).metadata_version, listed.metadata_version, "{id}");
    }
}

/// The parts of a listing, each asked after the one before.
fn parts(db: &StateDb, container: &str, limit: u32) -> Vec<Vec<FileProviderItemPayload>> {
    let mut parts = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let (items, next) = read_container_items(db, container, after.as_deref(), Some(limit)).unwrap();
        parts.push(items);
        assert!(parts.len() < 100, "the listing ends");
        match next {
            Some(next) => after = Some(next),
            None => return parts,
        }
    }
}

fn sizes(parts: &[Vec<FileProviderItemPayload>]) -> Vec<usize> {
    parts.iter().map(Vec::len).collect()
}

/// An own folder "big" with 25 files in it.
fn big_folder(db: &StateDb) {
    item(db, "big", "/Big", None, OWN, ItemKind::Folder, EDIT);
    for n in 0..25 {
        let (id, path) = (format!("big-{n:02}"), format!("/Big/{n}.txt"));
        item(db, &id, &path, Some("big"), OWN, ItemKind::File, EDIT);
    }
}

#[test]
fn a_folder_in_parts_is_the_whole_listing_with_each_item_once() {
    let (_dir, db) = state(false);
    big_folder(&db);
    let whole = list_file_provider_items(&db, "big");
    assert_eq!(whole.len(), 25);
    let in_parts = parts(&db, "big", 10);
    assert_eq!(sizes(&in_parts), [10, 10, 5]);
    assert_eq!(ids(&in_parts.concat()), ids(&whole));
    // As many rows as fill the last part: one more part, with nothing in it.
    assert_eq!(sizes(&parts(&db, "big", 5)), [5, 5, 5, 5, 5, 0]);
}

#[test]
fn a_row_that_is_not_listed_does_not_end_the_parts_early() {
    let (_dir, db) = state(false);
    big_folder(&db);
    // No file name: never a Finder item.
    for id in ["big-03", "big-04"] {
        item(&db, id, "", Some("big"), OWN, ItemKind::File, EDIT);
    }
    let in_parts = parts(&db, "big", 10);
    assert_eq!(sizes(&in_parts), [8, 10, 5]);
    assert_eq!(ids(&in_parts.concat()), ids(&list_file_provider_items(&db, "big")));
    assert_eq!(sizes(&parts(&db, "big", 2))[..3], [2, 1, 1]);
}

#[test]
fn the_root_in_parts_has_the_shared_folder_once_in_the_last() {
    let (_dir, db) = state(true);
    let in_parts = parts(&db, FP_ROOT_APPLE, 1);
    assert!(in_parts.len() > 1);
    let (last, before) = in_parts.split_last().unwrap();
    assert_eq!(ids(last), [NAMESPACE_SHARED_WITH_ME]);
    assert!(before.iter().flatten().all(|item| item.identifier != NAMESPACE_SHARED_WITH_ME));
    assert_eq!(ids(&in_parts.concat()), ids(&list_file_provider_items(&db, FP_ROOT_APPLE)));
}

#[test]
fn without_a_limit_the_answer_is_whole_and_names_no_next() {
    let (_dir, db) = state(true);
    big_folder(&db);
    let asked: IpcRequest = serde_json::from_str(r#"{"ListFileProviderItems":{"container_id":"big"}}"#).unwrap();
    let IpcRequest::ListFileProviderItems {
        container_id,
        after,
        limit,
    } = asked
    else {
        panic!("another request");
    };
    assert_eq!((after.as_deref(), limit), (None, None));
    let (items, next) = read_container_items(&db, &container_id, after.as_deref(), limit).unwrap();
    assert_eq!((items.len(), next.as_deref()), (25, None));
    let answer = serde_json::to_value(IpcResponse::FileProviderItems { items, next }).unwrap();
    let answer = answer["FileProviderItems"].as_object().unwrap();
    assert_eq!(answer.keys().collect::<Vec<_>>(), ["items"]);
}
