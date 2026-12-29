//! What the account's list does not name, or names in an older version, after the account's data was put back from a copy:
//! nobody deleted it.
//!
//! Owns: the ids that stay here although no list names them as they are here. Must not: decide that the server went back
//! (`engine_bridge/syncflow.rs`), or send anything.

use super::*;
use std::collections::{BTreeMap, HashSet};

/// The ids, as a JSON list under one key of `sync_state`; the line is not there while there are none.
const ONLY_HERE_KEY: &str = "only_here_ids";

/// Of the noted files a change of the account gave another version: the file id to the version id the last such change named
/// (`""`: it named none), as a JSON object. A list names only a number, and the same change can be applied twice: neither
/// may take such a file out of the note. The line is not there while there are none.
const PASSED_KEY: &str = "only_here_passed";

/// The version a node of the list names; `None`: it names none.
fn named_version(node: &serde_json::Value) -> Option<i64> {
    ["current_version", "version", "version_number"].iter().find_map(|key| node[*key].as_i64())
}

fn read_line_conn(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
        .query_row(params![key], |row| row.get(0))
        .optional()
}

/// Writes the line `key`; `None` takes it away.
fn write_line_conn(conn: &Connection, key: &str, value: Option<String>) -> Result<()> {
    match value {
        None => conn.execute("DELETE FROM sync_state WHERE key = ?1", params![key])?,
        Some(value) => conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?,
    };
    Ok(())
}

/// Writes both lines: the note, and what passed the files in it. An id that is not in the note is in neither.
fn write_note_conn(conn: &Connection, noted: &HashSet<String>, passed: &mut BTreeMap<String, String>) -> Result<()> {
    passed.retain(|id, _| noted.contains(id));
    let ids: Vec<&String> = noted.iter().collect();
    write_line_conn(
        conn,
        ONLY_HERE_KEY,
        (!ids.is_empty()).then(|| serde_json::json!(ids).to_string()),
    )?;
    write_line_conn(
        conn,
        PASSED_KEY,
        (!passed.is_empty()).then(|| serde_json::json!(passed).to_string()),
    )
}

/// The whole note; empty when there is none.
pub(super) fn noted_conn(conn: &Connection) -> Result<HashSet<String>> {
    Ok(read_line_conn(conn, ONLY_HERE_KEY)?
        .map(|text| serde_json::from_str(&text).unwrap_or_default())
        .unwrap_or_default())
}

fn passed_conn(conn: &Connection) -> Result<BTreeMap<String, String>> {
    Ok(read_line_conn(conn, PASSED_KEY)?
        .map(|text| serde_json::from_str(&text).unwrap_or_default())
        .unwrap_or_default())
}

/// Whether `file_id` is in the note.
pub(super) fn noted_here_conn(conn: &Connection, file_id: &str) -> Result<bool> {
    conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM sync_state AS note, json_each(note.value) AS one
                       WHERE note.key = ?1 AND one.value = ?2)",
    )?
    .query_row(params![ONLY_HERE_KEY, file_id], |row| row.get(0))
}

/// The item came into the note or left it: Finder reads it again. Only where there is a Finder.
fn record_note_change_conn<C: std::ops::Deref<Target = Connection>>(conn: &C, file_id: &str) -> Result<()> {
    if cfg!(any(target_os = "macos", test)) {
        record_file_change_conn(conn, file_id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

/// The copy here is the account's version `version` now: it was fetched whole, or sent from here. A noted file whose row
/// names no later version leaves the note.
pub(super) fn is_the_accounts_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    file_id: &str,
    version: i64,
) -> Result<()> {
    if !noted_here_conn(conn, file_id)? {
        return Ok(());
    }
    let later: bool = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND current_version > ?2)")?
        .query_row(params![file_id, version], |row| row.get(0))?;
    if later {
        return Ok(());
    }
    let mut noted = noted_conn(conn)?;
    noted.remove(file_id);
    write_note_conn(conn, &noted, &mut passed_conn(conn)?)?;
    record_note_change_conn(conn, file_id)
}

impl StateDb {
    /// [`is_the_accounts_conn`], after a whole fetch of `version` became the copy here.
    pub fn fetched_from_the_account(&self, file_id: &str, version: i64) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if !noted_here_conn(&conn, file_id)? {
            return Ok(());
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        is_the_accounts_conn(&tx, file_id, version)?;
        tx.commit()
    }

    /// The own items that stay although the list `seen` does not name them, or names them in an older version than the copy
    /// here, and the ids that came into the note or left it now (Finder reads those again). `nodes`: the list itself.
    /// `went_back`: the list is older than what this computer knew, so every own item it does not name is noted now.
    pub fn stay_without_the_list(
        &self,
        seen: &HashSet<String>,
        nodes: &[serde_json::Value],
        went_back: bool,
    ) -> Result<(HashSet<String>, Vec<String>)> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !went_back && read_line_conn(&tx, ONLY_HERE_KEY)?.is_none() {
            return Ok((HashSet::new(), Vec::new()));
        }
        let before = noted_conn(&tx)?;
        let mut passed = passed_conn(&tx)?;
        let mut stays: HashSet<String> = before.iter().filter(|id| !seen.contains(*id)).cloned().collect();
        {
            // `?3`: a change of the account gave this file another version, so the number the list names says nothing.
            let mut newer_here = tx.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM files
                               WHERE file_id = ?1 AND namespace = 'my_files' AND item_kind = 'file'
                                 AND status NOT IN ('trashing', 'cloud_only') AND (?3 OR current_version > ?2))",
            )?;
            for node in nodes {
                let (Some(id), Some(named)) = (node["id"].as_str(), named_version(node)) else {
                    continue;
                };
                if (went_back || before.contains(id))
                    && newer_here.query_row(params![id, named, passed.contains_key(id)], |row| row.get::<_, bool>(0))?
                {
                    stays.insert(id.to_string());
                }
            }
        }
        let mut changed: Vec<String> = Vec::new();
        {
            let mut still_here = tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1)")?;
            if went_back {
                let mut own =
                    tx.prepare("SELECT file_id FROM files WHERE namespace = 'my_files' AND status != 'trashing'")?;
                let mut rows = own.query([])?;
                while let Some(row) = rows.next()? {
                    let file_id = row.get_ref(0)?.as_str()?;
                    if !seen.contains(file_id) {
                        stays.insert(file_id.to_string());
                    }
                }
            } else {
                let mut gone: Vec<String> = Vec::new();
                for id in &stays {
                    if !still_here.query_row(params![id], |row| row.get::<_, bool>(0))? {
                        gone.push(id.clone());
                    }
                }
                for id in &gone {
                    stays.remove(id);
                }
            }
            for id in before.symmetric_difference(&stays) {
                if still_here.query_row(params![id], |row| row.get::<_, bool>(0))? {
                    changed.push(id.clone());
                }
            }
        }
        write_note_conn(&tx, &stays, &mut passed)?;
        for id in &changed {
            record_note_change_conn(&tx, id)?;
        }
        tx.commit()?;
        Ok((stays, changed))
    }

    /// Whether `file_id` is noted: the account's list does not name it as it is here, so the copy here may be the last one.
    pub fn stays_without_a_list(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        noted_here_conn(&conn, file_id)
    }

    /// A change of the account names a version of `file_id`, by its number and its id. Asked BEFORE the change is written
    /// in the row: only when it is the very version here the account has it, and it leaves the note. `true`: it left just now.
    pub fn the_account_has(&self, file_id: &str, named: i64, version_id: Option<&str>) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if !noted_here_conn(&conn, file_id)? {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(i64, Option<String>, bool)> = tx
            .query_row(
                "SELECT current_version, current_object_version_id,
                        local_hash IS NOT NULL AND local_base_version != current_version
                 FROM files WHERE file_id = ?1",
                params![file_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let mut noted = noted_conn(&tx)?;
        let mut passed = passed_conn(&tx)?;
        if let Some((here, id_here, copy_is_behind)) = &row {
            if *here > named {
                return Ok(false);
            }
            // One number can name two versions after the account's data was put back from a copy: only the id says which
            // one this is. The id of a change that was applied before is in the row by now, and is still not the version
            // that was kept. Nor does the row's id say anything of a copy that is behind its row.
            let the_one_here = !copy_is_behind
                && version_id.is_some()
                && version_id == id_here.as_deref()
                && version_id != passed.get(file_id).map(String::as_str);
            if !the_one_here {
                passed.insert(file_id.to_string(), version_id.unwrap_or_default().to_string());
                write_note_conn(&tx, &noted, &mut passed)?;
                tx.commit()?;
                return Ok(false);
            }
        }
        noted.remove(file_id);
        write_note_conn(&tx, &noted, &mut passed)?;
        if row.is_some() {
            record_note_change_conn(&tx, file_id)?;
        }
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(db: &StateDb, id: &str, status: FileStatus, namespace: Namespace) {
        db.upsert_file_with_contract(
            &FileEntry {
                file_id: id.into(),
                path: format!("/{id}"),
                status,
                size_bytes: 10,
                modified_at: 1,
                content_hash: None,
                remote_updated_at: 1,
                parent_id: None,
                item_kind: ItemKind::File,
            },
            |contract| {
                contract.namespace = namespace;
                contract.item_kind = ItemKind::File;
            },
        )
        .unwrap();
    }

    fn ids(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn line(db: &StateDb) -> Option<String> {
        db.0.lock()
            .unwrap()
            .query_row(
                "SELECT value FROM sync_state WHERE key = ?1",
                params![ONLY_HERE_KEY],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    /// Two own files, one of a share and one in the Trash.
    fn four(dir: &tempfile::TempDir) -> StateDb {
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, "named", FileStatus::Local, Namespace::MyFiles);
        seed(&db, "unnamed", FileStatus::Local, Namespace::MyFiles);
        seed(&db, "shared", FileStatus::Local, Namespace::SharedWithMe);
        seed(&db, "trashed", FileStatus::Trashing, Namespace::MyFiles);
        db
    }

    #[test]
    fn an_ordinary_list_notes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = four(&dir);

        let (stays, changed) = db.stay_without_the_list(&ids(&["named"]), &[], false).unwrap();
        assert!(stays.is_empty() && changed.is_empty());
        assert_eq!(line(&db), None);
    }

    #[test]
    fn an_older_list_notes_the_own_items_it_does_not_name() {
        let dir = tempfile::tempdir().unwrap();
        let db = four(&dir);

        assert_eq!(
            db.stay_without_the_list(&ids(&["named"]), &[], true).unwrap().0,
            ids(&["unnamed"])
        );
        assert!(line(&db).is_some());
    }

    #[test]
    fn the_note_holds_until_a_list_names_the_item() {
        let dir = tempfile::tempdir().unwrap();
        let db = four(&dir);
        db.stay_without_the_list(&ids(&["named"]), &[], true).unwrap();

        // Ordinary again: what was noted stays, and an item this list leaves out is not added.
        assert_eq!(
            db.stay_without_the_list(&ids(&[]), &[], false).unwrap().0,
            ids(&["unnamed"])
        );

        assert!(
            db.stay_without_the_list(&ids(&["named", "unnamed"]), &[], false)
                .unwrap()
                .0
                .is_empty()
        );
        assert_eq!(line(&db), None);
    }

    #[test]
    fn an_item_that_left_this_computer_leaves_the_note() {
        let dir = tempfile::tempdir().unwrap();
        let db = four(&dir);
        db.stay_without_the_list(&ids(&["named"]), &[], true).unwrap();
        db.delete_file_subtree("unnamed").unwrap();

        assert!(
            db.stay_without_the_list(&ids(&["named"]), &[], false)
                .unwrap()
                .0
                .is_empty()
        );
        assert_eq!(line(&db), None);
    }

    const FILE: &str = "versioned";

    /// The row of [`FILE`] holds `version`, with the version id `version_id`.
    fn holds(db: &StateDb, version: i64, version_id: &str) {
        let mut contract = db.get_file_contract_state(FILE).unwrap().unwrap();
        contract.current_version = version;
        contract.current_object_version_id = Some(version_id.into());
        db.set_file_contract_state(&contract).unwrap();
    }

    /// One own file at version 8.
    fn at_eight(dir: &tempfile::TempDir, status: FileStatus) -> StateDb {
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, FILE, status, Namespace::MyFiles);
        holds(&db, 8, "ov-8");
        db
    }

    /// A list that names [`FILE`] in `version`: what stays, and what came or left.
    fn listed(db: &StateDb, version: i64, went_back: bool) -> (HashSet<String>, Vec<String>) {
        let nodes = [serde_json::json!({"id": FILE, "version_number": version})];
        db.stay_without_the_list(&ids(&[FILE]), &nodes, went_back).unwrap()
    }

    fn noted(db: &StateDb) -> bool {
        db.stays_without_a_list(FILE).unwrap()
    }

    /// The lines `act` adds to the change log: the item and what happened.
    fn lines(db: &StateDb, act: impl FnOnce()) -> Vec<(String, &'static str)> {
        let tip = db.fp_change_tip().unwrap();
        act();
        let (changes, _) = db.list_file_changes(None).unwrap().unwrap();
        changes
            .into_iter()
            .filter(|change| change.seq > tip)
            .map(|change| (change.file_id, change.kind.as_str()))
            .collect()
    }

    fn modified() -> Vec<(String, &'static str)> {
        vec![(FILE.to_string(), FpChangeKind::Modified.as_str())]
    }

    #[test]
    fn an_older_version_in_the_list_is_noted_until_the_account_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = at_eight(&dir, FileStatus::Local);

        assert_eq!(listed(&db, 5, true), (ids(&[FILE]), vec![FILE.to_string()]));
        assert_eq!(listed(&db, 5, false), (ids(&[FILE]), Vec::new()));
        assert!(noted(&db));
        assert_eq!(listed(&db, 8, false), (HashSet::new(), vec![FILE.to_string()]));
        assert_eq!(line(&db), None);
    }

    #[test]
    fn a_file_without_its_bytes_is_not_noted_for_an_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let db = at_eight(&dir, FileStatus::CloudOnly);

        assert_eq!(listed(&db, 5, true), (HashSet::new(), Vec::new()));
        assert_eq!(line(&db), None);
    }

    #[test]
    fn what_comes_into_the_note_or_leaves_it_is_in_the_change_log() {
        let dir = tempfile::tempdir().unwrap();
        let db = at_eight(&dir, FileStatus::Local);

        assert_eq!(lines(&db, || drop(listed(&db, 5, true))), modified());
        assert!(lines(&db, || drop(listed(&db, 5, true))).is_empty());
        assert_eq!(lines(&db, || drop(listed(&db, 8, false))), modified());
    }

    #[test]
    fn a_change_that_names_the_version_here_takes_the_file_out() {
        let dir = tempfile::tempdir().unwrap();
        let db = at_eight(&dir, FileStatus::Local);
        listed(&db, 5, true);

        assert!(!db.the_account_has(FILE, 7, Some("ov-7")).unwrap());
        assert!(noted(&db));
        let left = lines(&db, || assert!(db.the_account_has(FILE, 8, Some("ov-8")).unwrap()));
        assert_eq!(left, modified());
        assert!(!noted(&db));
        assert!(!db.the_account_has(FILE, 8, Some("ov-8")).unwrap());
    }

    #[test]
    fn the_same_number_of_another_version_leaves_it_noted() {
        let dir = tempfile::tempdir().unwrap();
        let db = at_eight(&dir, FileStatus::Local);
        listed(&db, 5, true);

        assert!(!db.the_account_has(FILE, 8, None).unwrap());
        assert!(noted(&db));
        assert!(!db.the_account_has(FILE, 8, Some("other")).unwrap());
        assert!(noted(&db));

        // The change is in the row now, and the same change comes once more.
        holds(&db, 8, "other");
        assert!(!db.the_account_has(FILE, 8, Some("other")).unwrap());
        assert!(noted(&db));
        assert_eq!(listed(&db, 8, false), (ids(&[FILE]), Vec::new()));

        // An own save landed: its version is the one here.
        holds(&db, 9, "ov-9");
        assert!(db.the_account_has(FILE, 9, Some("ov-9")).unwrap());
        assert!(!noted(&db));
        assert_eq!(passed_conn(&db.0.lock().unwrap()).unwrap(), BTreeMap::new());
    }

    #[test]
    fn a_copy_behind_its_row_stays_noted_when_the_account_names_the_rows_version() {
        let dir = tempfile::tempdir().unwrap();
        let db = at_eight(&dir, FileStatus::Local);
        let mut contract = db.get_file_contract_state(FILE).unwrap().unwrap();
        contract.local_base_version = 8;
        contract.local_hash = Some("eight".into());
        db.set_file_contract_state(&contract).unwrap();
        listed(&db, 5, true);
        assert!(!db.the_account_has(FILE, 9, Some("ov-9")).unwrap());

        // A save made from version 9 landed as version 10, and the place still holds version 8.
        holds(&db, 10, "ov-10");
        assert!(!db.the_account_has(FILE, 10, Some("ov-10")).unwrap());
        assert!(noted(&db));

        // A whole fetch brought the place to version 10.
        db.fetched_from_the_account(FILE, 10).unwrap();
        assert!(!noted(&db));
    }

    #[test]
    fn a_whole_fetch_of_the_rows_version_takes_the_file_out() {
        let dir = tempfile::tempdir().unwrap();
        let db = at_eight(&dir, FileStatus::Local);
        listed(&db, 5, true);
        assert!(!db.the_account_has(FILE, 9, Some("ov-9")).unwrap());
        holds(&db, 9, "ov-9");

        db.fetched_from_the_account(FILE, 8).unwrap();
        assert!(noted(&db));
        assert_eq!(lines(&db, || db.fetched_from_the_account(FILE, 9).unwrap()), modified());
        assert!(!noted(&db));
        assert_eq!(passed_conn(&db.0.lock().unwrap()).unwrap(), BTreeMap::new());
    }

    /// A write-keyed save of [`FILE`] lands as `version`; `place_written`: its bytes are the copy in the file's place.
    fn lands(db: &StateDb, version: i64, place_written: bool) {
        let rekey = |op: &PendingOperation, _: &str| -> std::result::Result<Option<String>, StateDbError> {
            Ok(op.metadata_json.clone())
        };
        db.apply_landing(
            &LandingInput {
                op_id: "save",
                claim_id: None,
                write_id: Some("w-save"),
                local_file_id: FILE,
                server_file_id: FILE,
                target_path: None,
                parent_id: None,
                landed_base: Some(version - 1),
                produced_version: version,
                produced_object_version_id: "ov-landed",
                size_bytes: 10,
                content_type: None,
                mime_type: None,
                completed_payload: Some("/staged/save"),
                completed_payload_hash: None,
                place_written,
                finalization: None,
                now: 30,
            },
            &rekey,
        )
        .unwrap()
        .expect("it lands");
    }

    /// [`FILE`] is noted, its place holds version 8 and its row version 9.
    fn noted_and_behind(dir: &tempfile::TempDir) -> StateDb {
        let db = at_eight(dir, FileStatus::Local);
        let mut contract = db.get_file_contract_state(FILE).unwrap().unwrap();
        contract.local_base_version = 8;
        contract.local_hash = Some("eight".into());
        db.set_file_contract_state(&contract).unwrap();
        listed(&db, 5, true);
        holds(&db, 9, "ov-9");
        assert!(noted(&db));
        db
    }

    #[test]
    fn a_save_from_a_staged_copy_leaves_a_noted_file_noted_while_the_place_is_behind() {
        let dir = tempfile::tempdir().unwrap();
        let db = noted_and_behind(&dir);

        lands(&db, 10, false);
        assert!(noted(&db));
        let contract = db.get_file_contract_state(FILE).unwrap().unwrap();
        assert_eq!(contract.current_version, 10);
        assert_eq!(contract.local_base_version, 8);
        assert_eq!(contract.local_hash.as_deref(), Some("eight"));

        // A whole fetch brought the place to version 10.
        db.fetched_from_the_account(FILE, 10).unwrap();
        assert!(!noted(&db));
    }

    #[test]
    fn a_handed_over_write_takes_a_noted_file_out() {
        let dir = tempfile::tempdir().unwrap();
        let db = noted_and_behind(&dir);

        lands(&db, 10, true);
        assert!(!noted(&db));
        let contract = db.get_file_contract_state(FILE).unwrap().unwrap();
        assert_eq!(contract.local_base_version, 10);
    }
}
