//! What the account's list stopped naming because the server went back in time, and not because somebody deleted it.
//!
//! Owns: the ids that stay here although no list names them. Must not: decide that the server went back
//! (`engine_bridge/syncflow.rs`), or send anything.

use super::*;
use std::collections::HashSet;

/// The ids, as a JSON list under one key of `sync_state`; the line is not there while there are none.
const ONLY_HERE_KEY: &str = "only_here_ids";

impl StateDb {
    /// The own items that stay although the list `seen` does not name them. An id the list names again leaves the note.
    /// `went_back`: the list is older than what this computer knew, so every own item it does not name is noted now.
    pub fn stay_without_the_list(&self, seen: &HashSet<String>, went_back: bool) -> Result<HashSet<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let note: Option<String> = tx
            .query_row(
                "SELECT value FROM sync_state WHERE key = ?1",
                params![ONLY_HERE_KEY],
                |row| row.get(0),
            )
            .optional()?;
        if note.is_none() && !went_back {
            return Ok(HashSet::new());
        }
        let mut stays: HashSet<String> = note
            .map(|text| serde_json::from_str::<Vec<String>>(&text).unwrap_or_default())
            .unwrap_or_default()
            .into_iter()
            .filter(|id| !seen.contains(id))
            .collect();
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
            let mut still_here = tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1)")?;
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
        if stays.is_empty() {
            tx.execute("DELETE FROM sync_state WHERE key = ?1", params![ONLY_HERE_KEY])?;
        } else {
            let ids: Vec<&String> = stays.iter().collect();
            tx.execute(
                "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![ONLY_HERE_KEY, serde_json::json!(ids).to_string()],
            )?;
        }
        tx.commit()?;
        Ok(stays)
    }

    /// Whether `file_id` is noted: the account's list does not name it, so the copy here may be the last one.
    pub fn stays_without_a_list(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sync_state AS note, json_each(note.value) AS one
                           WHERE note.key = ?1 AND one.value = ?2)",
        )?
        .query_row(params![ONLY_HERE_KEY, file_id], |row| row.get(0))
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

        assert!(db.stay_without_the_list(&ids(&["named"]), false).unwrap().is_empty());
        assert_eq!(line(&db), None);
    }

    #[test]
    fn an_older_list_notes_the_own_items_it_does_not_name() {
        let dir = tempfile::tempdir().unwrap();
        let db = four(&dir);

        assert_eq!(
            db.stay_without_the_list(&ids(&["named"]), true).unwrap(),
            ids(&["unnamed"])
        );
        assert!(line(&db).is_some());
    }

    #[test]
    fn the_note_holds_until_a_list_names_the_item() {
        let dir = tempfile::tempdir().unwrap();
        let db = four(&dir);
        db.stay_without_the_list(&ids(&["named"]), true).unwrap();

        // Ordinary again: what was noted stays, and an item this list leaves out is not added.
        assert_eq!(db.stay_without_the_list(&ids(&[]), false).unwrap(), ids(&["unnamed"]));

        assert!(
            db.stay_without_the_list(&ids(&["named", "unnamed"]), false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(line(&db), None);
    }

    #[test]
    fn an_item_that_left_this_computer_leaves_the_note() {
        let dir = tempfile::tempdir().unwrap();
        let db = four(&dir);
        db.stay_without_the_list(&ids(&["named"]), true).unwrap();
        db.delete_file_subtree("unnamed").unwrap();

        assert!(db.stay_without_the_list(&ids(&["named"]), false).unwrap().is_empty());
        assert_eq!(line(&db), None);
    }
}
