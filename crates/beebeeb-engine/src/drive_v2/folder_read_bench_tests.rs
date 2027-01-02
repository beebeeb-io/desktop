//! Where a folder read spends its time (mac-249). `cargo test --release folder_read_bench -- --ignored --nocapture`
//! prints one line per size; nothing is asserted except that the rows come back. Names are synthetic.

use std::time::Instant;

use super::case_place::{self, CaseRule};
use super::model::{self, Sort};
use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};

fn db_with(n: usize) -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let put = |id: String, path: String, parent: Option<&str>, folder: bool, status: FileStatus| {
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

// ---------------------------------------------------------------------------
// mac-267: the folder read under Finder load
// ---------------------------------------------------------------------------

/// 300,000 rows: the folders `big` (4,500 rows, listed by the load), `k1000` (1,000), `one` (1), the rest in filler
/// folders of 5,000. Written in write batches, as the first pull does.
#[cfg(unix)]
fn big_account(total: usize) -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut folders: Vec<(String, usize)> = vec![("big".into(), 4_500), ("k1000".into(), 1_000), ("one".into(), 1)];
    let mut left = total - 5_501;
    let mut i = 0;
    while left > 0 {
        let n = left.min(5_000);
        folders.push((format!("fill{i}"), n));
        left -= n;
        i += 1;
    }
    let mut batch = db.write_batch(1_000).unwrap();
    for (folder, n) in &folders {
        let mut put = |id: String, path: String, parent: Option<&str>, kind: ItemKind, status: FileStatus| {
            let entry = FileEntry {
                file_id: id,
                path,
                status,
                size_bytes: 1234,
                modified_at: 1_700_000_000,
                content_hash: None,
                remote_updated_at: 1_700_000_000,
                parent_id: None,
                item_kind: kind.clone(),
            };
            db.upsert_file_with_contract(&entry, |c| {
                c.parent_id = parent.map(str::to_string);
                c.item_kind = kind;
                c.current_version = 2;
            })
            .unwrap();
            batch.row_done(|_| {}).unwrap();
        };
        put(
            folder.clone(),
            folder.clone(),
            None,
            ItemKind::Folder,
            FileStatus::Local,
        );
        for k in 0..*n {
            let status = if k % 2 == 0 {
                FileStatus::Local
            } else {
                FileStatus::CloudOnly
            };
            put(
                format!("{folder}-{k}"),
                format!("{folder}/file {k}.txt"),
                Some(folder),
                ItemKind::File,
                status,
            );
        }
    }
    batch.finish().unwrap();
    (dir, db)
}

#[cfg(unix)]
fn p95(mut ms: Vec<f64>) -> f64 {
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ms[(ms.len() * 95).div_ceil(100) - 1]
}

/// The folder read as it was before mac-267: each step takes the connection lock for itself.
#[cfg(unix)]
fn read_in_steps(db: &StateDb, folder: &str, sync_root: &std::path::Path) -> usize {
    let (mut rows, _) = model::children_of(db, Some(folder), Sort::default(), 0, usize::MAX).unwrap();
    case_place::mark_shared_places(db, sync_root, &mut rows);
    let f = model::resolve_folder(db, Some(folder)).unwrap();
    let _ = model::crumbs(db, f.as_ref()).unwrap();
    rows.len()
}

/// Finder listings of a 4,500-row folder in a loop on `threads` threads, while the folder read of a 1,000-row and a
/// 1-row folder is timed (p95 over 20 reads). Budgets (<= 100 ms and <= 30 ms) hold in an optimised run only.
/// `cargo test --release --config profile.release.debug-assertions=true folder_read_under_finder_load -- --ignored --nocapture`
#[cfg(unix)]
#[test]
fn folder_read_under_finder_load() {
    use std::sync::atomic::{AtomicBool, Ordering};
    // The engine has no build script to say the opt level; an optimised test binary lives under `target/release`.
    let optimised = std::env::current_exe().is_ok_and(|exe| exe.components().any(|c| c.as_os_str() == "release"));
    let (dir, db) = big_account(300_000);
    let db = std::sync::Arc::new(db);
    // The window's read handle: its own connection to the file (`owned_state`'s kept read-only handle).
    let own = StateDb::open_read_only(dir.path().join("state.db")).unwrap();
    for threads in [2usize, 12] {
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let loads: Vec<_> = (0..threads)
            .map(|_| {
                let (db, stop) = (db.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut lists = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        assert_eq!(crate::ipc_socket::list_file_provider_items(&db, "big").len(), 4_500);
                        lists += 1;
                    }
                    lists
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(300));
        for (folder, rows, budget_ms) in [("k1000", 1_000usize, 100.0), ("one", 1, 30.0)] {
            let (mut before, mut shared, mut own_ms) = (Vec::new(), Vec::new(), Vec::new());
            for _ in 0..20 {
                let t = Instant::now();
                assert_eq!(read_in_steps(&db, folder, dir.path()), rows);
                before.push(t.elapsed().as_secs_f64() * 1000.0);
                let t = Instant::now();
                let read = model::folder_read(&db, Some(folder), Some(dir.path())).unwrap();
                shared.push(t.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(read.rows.len(), rows);
                let t = Instant::now();
                let read = model::folder_read(&own, Some(folder), Some(dir.path())).unwrap();
                own_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(read.rows.len(), rows);
            }
            let (before, shared, own_ms) = (p95(before), p95(shared), p95(own_ms));
            println!(
                "folder_read_under_load threads={threads} rows={rows} p95_steps_ms={before:.1} p95_one_hold_shared_conn_ms={shared:.1} p95_one_hold_own_conn_ms={own_ms:.1} budget_ms={budget_ms} optimised={optimised}"
            );
            if optimised {
                assert!(
                    own_ms <= budget_ms,
                    "{rows}-row folder read p95 {own_ms:.1} ms > {budget_ms} ms under {threads} Finder threads"
                );
            }
        }
        stop.store(true, Ordering::Relaxed);
        let lists: u64 = loads.into_iter().map(|h| h.join().unwrap()).sum();
        println!("folder_read_under_load threads={threads} finder_listings={lists}");
    }
}
