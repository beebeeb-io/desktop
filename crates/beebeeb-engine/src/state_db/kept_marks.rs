//! The "Available offline" marks of an account whose local data a Mac's account switch clears: one row per account in a
//! table of their own, with the ids of the items it switched on or off itself and nothing else of them (no name, no path).
//! Saved in the transaction that clears the account's rows ([`StateDb::clear_account_data_of`]), and set again, once, when
//! its file list is here again ([`put_back_conn`]). Every other clear leaves the rows alone, and they are not counted as
//! account data. Never in `sync_state`: a version before 0.9.4 counts a row there as an account's data, and with no owner
//! recorded (after a sign-out) it starts for nobody.

use super::*;

pub(super) fn create_table(conn: &Connection) -> Result<()> {
    // Whether the change log last said the item is kept (`cache.rs`). NULL: it said nothing yet. An older version changes
    // the pins and never this.
    ensure_column(conn, "files", "kept_told", "INTEGER")?;
    // Every step of the engine asks what is kept (`cache.rs`, `kept.rs`): these hold only those rows, one index for each
    // part of the rule.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_files_pinned ON files(pin_state) WHERE pin_state = 'pinned';
         CREATE INDEX IF NOT EXISTS idx_files_pinned_with_folder
             ON files(inherited_pin_state) WHERE inherited_pin_state = 'pinned';
         CREATE INDEX IF NOT EXISTS idx_files_kept_told ON files(kept_told) WHERE kept_told = 1;
         CREATE TABLE IF NOT EXISTS kept_marks (user_id TEXT PRIMARY KEY, marks TEXT NOT NULL);",
    )
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Marks {
    on: std::collections::BTreeSet<String>,
    off: std::collections::BTreeSet<String>,
}

fn saved_conn(conn: &Connection, user_id: &str) -> Result<Option<Marks>> {
    let saved: Option<String> = conn
        .query_row("SELECT marks FROM kept_marks WHERE user_id = ?1", params![user_id], |row| row.get(0))
        .optional()?;
    Ok(saved.map(|text| serde_json::from_str(&text).unwrap_or_default()))
}

pub(super) fn forget_conn(conn: &Connection, user_id: &str) -> Result<()> {
    conn.execute("DELETE FROM kept_marks WHERE user_id = ?1", params![user_id])?;
    Ok(())
}

/// Saves `user_id`'s own marks from its rows. Marks saved earlier that were never set again (the account left before its
/// list was here) stay, unless a row says otherwise now.
pub(super) fn save_conn(conn: &Connection, user_id: &str) -> Result<()> {
    let mut marks = saved_conn(conn, user_id)?.unwrap_or_default();
    let mut own = conn
        .prepare("SELECT file_id, pin_state FROM files WHERE pin_state IN ('pinned', 'unpinned') AND status != 'trashing'")?;
    for row in own.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
        let (id, state) = row?;
        let (now, before) = match PinState::from_str(&state) {
            PinState::Pinned => (&mut marks.on, &mut marks.off),
            _ => (&mut marks.off, &mut marks.on),
        };
        before.remove(&id);
        now.insert(id);
    }
    if marks.on.is_empty() {
        return forget_conn(conn, user_id);
    }
    let text = serde_json::to_string(&marks).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    conn.execute(
        "INSERT INTO kept_marks (user_id, marks) VALUES (?1, ?2) ON CONFLICT(user_id) DO UPDATE SET marks = excluded.marks",
        params![user_id, text],
    )?;
    Ok(())
}

/// Sets the owner's saved marks on its rows and forgets them, once its whole file list is here. An item the person
/// switched on or off since keeps that; one that is gone from the account is passed over. `true`: there were marks.
pub(super) fn put_back_conn(conn: &Connection) -> Result<bool> {
    let Some(user_id) = read_owner(conn)?.and_then(|owner| owner.user_id) else {
        return Ok(false);
    };
    let Some(marks) = saved_conn(conn, &user_id)? else {
        return Ok(false);
    };
    let listed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
        params![StateDb::SYNC_CURSOR_KEY],
        |row| row.get(0),
    )?;
    if !listed {
        return Ok(false);
    }
    for (ids, state) in [(&marks.on, PinState::Pinned), (&marks.off, PinState::Unpinned)] {
        let mut set = conn.prepare(
            "UPDATE files SET pin_state = ?2, inherited_pin_state = ?2 WHERE file_id = ?1 AND pin_state = 'inherit'",
        )?;
        for id in ids {
            set.execute(params![id, state.as_str()])?;
        }
    }
    forget_conn(conn, &user_id)?;
    Ok(true)
}

impl StateDb {
    /// The account `user_id` signed out for good: nothing is set again for it.
    pub fn forget_kept_marks(&self, user_id: &str) -> Result<()> {
        forget_conn(&self.0.lock().expect("state_db mutex poisoned"), user_id.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_binding::Identity;

    fn put(db: &StateDb, id: &str, path: &str, parent: Option<&str>, folder: bool) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: parent.map(str::to_owned),
            item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.item_kind = entry.item_kind.clone();
            contract.parent_id = entry.parent_id.clone();
        })
        .unwrap();
    }

    fn list(db: &StateDb) {
        put(db, "d", "D", None, true);
        put(db, "in", "D/in.txt", Some("d"), false);
        put(db, "off", "D/off.txt", Some("d"), false);
        put(db, "alone", "alone.txt", None, false);
        db.set_sync_cursor(1).unwrap();
    }

    fn kept(db: &StateDb) -> Vec<String> {
        db.kept_rows().unwrap().into_iter().map(|row| row.file_id).collect()
    }

    fn account(name: &str) -> Identity {
        Identity::new(Some(name), None)
    }

    /// One switch away and back: the folder and what is in it are kept again once the whole list is here, the file that
    /// was taken out of it is not, and Finder hears of each.
    #[test]
    fn the_marks_come_back_with_the_accounts_list_and_never_for_another() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.set_owner(&account("user-a")).unwrap();
        list(&db);
        db.set_recursive_pin("d", true, 1).unwrap();
        db.set_recursive_pin("off", false, 1).unwrap();
        assert_eq!(kept(&db), ["d", "in"]);

        db.clear_account_data_of("user-a", true).unwrap();
        assert!(!db.has_account_data().unwrap(), "the marks are no account data");
        let in_sync_state: i64 = db
            .0
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sync_state WHERE key LIKE '%kept_marks%'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(in_sync_state, 0, "an older version counts every row there it does not know");
        db.set_owner(&account("user-b")).unwrap();
        list(&db);
        db.settle_inherited_pins().unwrap();
        assert!(kept(&db).is_empty(), "not the second account's");

        db.clear_account_data_of("user-b", true).unwrap();
        db.set_owner(&account("user-a")).unwrap();
        db.settle_inherited_pins().unwrap();
        // Leaving again before the list is here loses nothing.
        db.clear_account_data_of("user-a", true).unwrap();
        db.set_owner(&account("user-a")).unwrap();
        list(&db);
        assert_eq!(db.settle_inherited_pins().unwrap(), ["d", "in"]);
        assert_eq!(kept(&db), ["d", "in"]);
        db.set_recursive_pin("d", false, 2).unwrap();
        db.settle_inherited_pins().unwrap();
        assert!(kept(&db).is_empty(), "set once");
    }

    #[test]
    fn an_account_that_signed_out_leaves_no_marks() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.set_owner(&account("user-a")).unwrap();
        list(&db);
        db.set_recursive_pin("d", true, 1).unwrap();
        db.clear_account_data_of("user-a", true).unwrap();
        db.forget_kept_marks("user-a").unwrap();
        db.set_owner(&account("user-a")).unwrap();
        list(&db);
        db.settle_inherited_pins().unwrap();
        assert!(kept(&db).is_empty());

        db.set_recursive_pin("d", true, 1).unwrap();
        db.clear_account_data_of("user-a", false).unwrap();
        db.set_owner(&account("user-a")).unwrap();
        list(&db);
        db.settle_inherited_pins().unwrap();
        assert!(kept(&db).is_empty());
    }

    fn on_a_mac<T>(f: impl FnOnce() -> T) -> T {
        crate::file_provider_port::with_finder_copies(Default::default(), f)
    }

    /// The ids in the change log after `since`, in order. Each is a change of what is kept.
    fn logged(db: &StateDb, since: i64) -> Vec<String> {
        let page = db
            .list_file_changes_paged(Some(since.to_string().as_bytes()), 100_000)
            .unwrap()
            .unwrap();
        let ids = page.0.into_iter().filter(|change| change.kind == FpChangeKind::Kept);
        ids.map(|change| change.file_id).collect()
    }

    /// One folder of 50 among 20,000 rows is switched: only its 51 rows change, and Finder hears of the same 51.
    #[test]
    fn a_switch_of_one_folder_of_fifty_among_twenty_thousand_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.set_owner(&account("user-a")).unwrap();
        for sql in [
            "INSERT INTO files (file_id, path, item_kind) VALUES ('d', 'D', 'folder'), ('m', 'M', 'folder')",
            "WITH a(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM a WHERE i < 50)
             INSERT INTO files (file_id, path, parent_id)
               SELECT printf('d%02d', i), 'D/' || printf('d%02d', i) || '.txt', 'd' FROM a",
            "WITH a(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM a WHERE i < 200),
                  b(j) AS (SELECT 0 UNION ALL SELECT j + 1 FROM b WHERE j < 99)
             INSERT INTO files (file_id, path, parent_id)
               SELECT printf('m%05d', n), 'M/' || printf('m%05d', n) || '.txt', 'm'
                 FROM (SELECT (a.i - 1) * 100 + b.j + 1 AS n FROM a, b WHERE (a.i - 1) * 100 + b.j + 1 <= 19948)",
        ] {
            db.test_execute(sql).unwrap();
        }
        let total: i64 = db
            .0
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))
            .unwrap();
        assert_eq!(total, 20_000);
        let since = db.fp_change_tip().unwrap();
        on_a_mac(|| {
            let mut ids = db.set_recursive_pin("d", true, 1).unwrap();
            ids.sort();
            assert_eq!(ids.len(), 51);
            assert_eq!(ids[0], "d");
            assert_eq!(ids[1], "d01");
            assert_eq!(ids[50], "d50");
            assert_eq!(logged(&db, since), ids);
            assert_eq!(kept(&db).len(), 51);
            let others: i64 = db
                .0
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM files WHERE parent_id = 'm' AND inherited_pin_state = 'pinned'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(others, 0);
            let since = db.fp_change_tip().unwrap();
            let mut off = db.set_recursive_pin("d", false, 2).unwrap();
            off.sort();
            assert_eq!(off, ids);
            assert_eq!(logged(&db, since), off);
            assert!(kept(&db).is_empty());
        });
    }

    /// The placeholder passes look at the rows of `files_touched` alone: a switch leaves a line for each row it changed.
    #[test]
    fn a_switch_leaves_a_line_for_each_row_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        list(&db);
        for on_a_mac_too in [false, true] {
            db.set_recursive_pin("d", false, 1).unwrap();
            db.forget_touched(db.files_touched_upto().unwrap()).unwrap();
            let switch = || db.set_recursive_pin("d", true, 2).unwrap();
            if on_a_mac_too { on_a_mac(switch) } else { switch() };
            let mut touched = db.files_touched().unwrap().unwrap().ids;
            touched.sort();
            assert_eq!(touched, ["d", "in", "off"]);
        }
    }

    /// Every tree ends with each row as its folder is: below a row that is kept though its folder is not known, in folders
    /// that are in each other, and below a folder that was not written itself.
    #[test]
    fn every_row_follows_its_folder_whatever_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        list(&db);
        db.set_recursive_pin("d", true, 1).unwrap();
        db.test_execute(
            "INSERT INTO files (file_id, path, parent_id, item_kind, pin_state, inherited_pin_state) VALUES
                 ('x', 'X/x', 'no-such-folder', 'folder', 'inherit', 'pinned'),
                 ('x1', 'X/x/x1', 'x', 'file', 'inherit', 'unpinned'),
                 ('r1', 'R/r1', 'r2', 'folder', 'pinned', 'pinned'),
                 ('r2', 'R/r2', 'r1', 'folder', 'inherit', 'unpinned'),
                 ('t', 't', NULL, 'folder', 'inherit', 'unpinned'),
                 ('t1', 't/t1', 't', 'folder', 'inherit', 'unpinned'),
                 ('t2', 't/t1/t2', 't1', 'file', 'inherit', 'unpinned')",
        )
        .unwrap();
        assert_eq!(db.settle_inherited_pins().unwrap(), ["d", "in", "off", "r1", "r2", "x", "x1"]);
        assert!(db.settle_inherited_pins().unwrap().is_empty());
        // Moved into the kept folder, and the file two folders down has another size.
        db.test_execute("UPDATE files SET parent_id = 'd' WHERE file_id = 't'").unwrap();
        db.test_execute("UPDATE files SET size_bytes = 9 WHERE file_id = 't2'").unwrap();
        assert_eq!(db.settle_inherited_pins().unwrap(), ["t", "t1", "t2"]);
        db.test_execute("UPDATE files SET parent_id = NULL WHERE file_id = 't'").unwrap();
        db.test_execute("UPDATE files SET size_bytes = 8 WHERE file_id = 't2'").unwrap();
        assert_eq!(db.settle_inherited_pins().unwrap(), ["t", "t1", "t2"]);
        assert!(db.settle_inherited_pins().unwrap().is_empty());
    }
}
