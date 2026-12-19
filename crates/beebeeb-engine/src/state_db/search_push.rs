//! Where the push of the search index keeps its place: one `sync_state` row, `search_push`, its value the progress as
//! JSON (what each bucket of the local index held when it was last pushed, and the version the server answered for each
//! page this device wrote). Numbers and hashes only: never a name, an id or a key.
//!
//! The row is account data like every other `sync_state` row: a sign-out and an account switch delete it
//! (`sign_out_sync_state_purge`), so the next account starts its push from the server's manifest. A value that does not
//! read as progress is no progress: the push starts over, which costs requests and loses nothing.
//!
//! Owns: the row. Must not: decide what the progress means (`desktop_search::push`).

use super::*;

/// The key of the row (the only row of this file).
const KEY: &str = "search_push";

impl StateDb {
    /// The stored progress of the search-index push, if there is any.
    pub fn search_push_progress(&self) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row("SELECT value FROM sync_state WHERE key = ?1", params![KEY], |row| {
            row.get(0)
        })
        .optional()
    }

    /// WRITES: `progress` replaces the stored progress of the search-index push.
    pub fn put_search_push_progress(&self, progress: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY, progress],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_progress_is_kept_replaced_and_gone_with_the_account_data() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = StateDb::open(dir.path().join("state.db")).expect("state db");
        assert_eq!(db.search_push_progress().unwrap(), None);
        db.put_search_push_progress("{\"v\":1}").unwrap();
        assert_eq!(db.search_push_progress().unwrap().as_deref(), Some("{\"v\":1}"));
        db.put_search_push_progress("{\"v\":2}").unwrap();
        assert_eq!(db.search_push_progress().unwrap().as_deref(), Some("{\"v\":2}"));
        assert!(db.has_account_data().unwrap(), "a stored push belongs to the account");
        db.clear_account_data(false).unwrap();
        assert_eq!(
            db.search_push_progress().unwrap(),
            None,
            "the next account starts its push from the server's manifest"
        );
    }
}
