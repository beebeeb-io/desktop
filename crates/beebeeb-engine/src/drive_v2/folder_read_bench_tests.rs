//! Where a folder read spends its time (mac-249). `cargo test --release folder_read_bench -- --ignored --nocapture`
//! prints one line per size; nothing is asserted except that the rows come back. Names are synthetic.

use std::time::Instant;

use super::case_place::{self, CaseRule};
use super::model::{self, Sort};
use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};

fn db_with(n: usize) -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut put = |id: String, path: String, parent: Option<&str>, folder: bool, status: FileStatus| {
        let entry = FileEntry {
            file_id: id,
            path,
            status,
            size_bytes: 1234,
            modified_at: 1_700_000_000,
            content_hash: None,
            remote_updated_at: 1_700_000_000,
            parent_id: None,
            item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
        };
        db.upsert_file_with_contract(&entry, |c| {
            c.parent_id = parent.map(str::to_string);
            c.item_kind = entry.item_kind.clone();
            c.current_version = 2;
        })
        .unwrap();
    };
    put("top".into(), "Top".into(), None, true, FileStatus::Local);
    for i in 0..n {
        let status = if i % 2 == 0 {
            FileStatus::Local
        } else {
            FileStatus::CloudOnly
        };
        put(format!("f{i}"), format!("Top/file {i}.txt"), Some("top"), false, status);
    }
    (dir, db)
}

#[test]
#[ignore = "a measurement, not a check"]
fn folder_read_bench() {
    for n in [1_000usize, 10_000] {
        let (dir, db) = db_with(n);
        for rule in [CaseRule::Sensitive, CaseRule::Insensitive] {
            let t = Instant::now();
            let (mut rows, total) = model::children_of(&db, Some("top"), Sort::default(), 0, usize::MAX).unwrap();
            let children_ms = t.elapsed().as_millis();
            assert_eq!(total, n);
            let t = Instant::now();
            case_place::with_rule_for_test(rule, || case_place::mark_shared_places(&db, dir.path(), &mut rows));
            let places_ms = t.elapsed().as_millis();
            let t = Instant::now();
            let folder = model::resolve_folder(&db, Some("top")).unwrap();
            let _ = model::crumbs(&db, folder.as_ref()).unwrap();
            let crumbs_ms = t.elapsed().as_millis();
            println!("folder_read_bench rows={n} rule={rule:?} children_ms={children_ms} places_ms={places_ms} crumbs_ms={crumbs_ms}");
        }
    }
}
