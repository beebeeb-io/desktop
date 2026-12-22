//! 0.9.3: the rows of trashed items an older version left in a state the rules of this version do not expect, put right
//! once per database.
//!
//! Two kinds: an item that is live here inside a folder that is in the Trash (an older version marked only the folder;
//! such a row would answer for a file of a new folder of that name), and an item that is in the Trash here while the
//! server has it back (an older version did not take a restore made in the app into its rows). The first is marked at
//! once; the second only the server knows, so its list is asked once, and an item it lists is live again. What the others left in the sync folder goes then
//! (`engine_bridge/trashed_place.rs`).

use super::*;

/// No row: not settled yet. [`OWED`]: the marks are made and the next list says which items are back. [`GIVEN_UP`]: that
/// list never came whole; the rows stay as they are. Else: done.
const KEY: &str = "trashed_rows_settled";
const OWED: &str = "list_owed";
const GIVEN_UP: &str = "given_up";

/// The second the marks were made. What an older version left on disk was there before it.
const SETTLED_AT: &str = "trashed_rows_settled_at";
/// How often the owed list was asked for, counted before each request, so a process that dies of the list counts too. A
/// try the server had no part in is taken back.
const TRIES: &str = "trashed_rows_list_tries";
/// As [`TRIES`], but taken back only when this PC was offline: how long the next wait is.
const ASKS: &str = "trashed_rows_list_asks";
/// The second before which the owed list is not asked for again.
const NEXT_AT: &str = "trashed_rows_list_next_at";
/// The wait after each try; the last one from there on. After [`MAX_TRIES`] the owed list is given up.
const WAITS_SECS: [i64; 4] = [60, 300, 900, 1800];
const MAX_TRIES: i64 = WAITS_SECS.len() as i64 + 1;

/// The pending request (?1) is one request, and the reason kept with it (?2) names this file.
const ONLY_ASKED_HERE: &str = "key = ?1 AND value = '1'
     AND EXISTS (SELECT 1 FROM sync_state WHERE key = ?2 AND value LIKE '%trash_settle.rs:%')";

/// The wait after the `asks`-th request.
fn wait_after(asks: i64) -> i64 {
    WAITS_SECS[usize::try_from(asks - 1).unwrap_or(0).min(WAITS_SECS.len() - 1)]
}

/// Whether the wait stored at `key` still runs. One longer than the longest: the clock was set back.
fn waits_conn(conn: &Connection, key: &str, now: i64) -> Result<bool> {
    let wait = StateDb::sync_state_i64(conn, key)?.unwrap_or(0).saturating_sub(now);
    Ok(wait > 0 && wait <= WAITS_SECS[WAITS_SECS.len() - 1])
}

impl StateDb {
    /// 0.8.25 could not read the dates of the server's list and stored 0, which every reader takes for "the account does
    /// not have it". A row with a version is the account's: its time becomes [`SERVER_TIME_UNKNOWN`] until a list says
    /// it. At each start of the engine: an older version may have run in between, and the index makes it one look.
    fn mark_server_rows_without_a_time(&self) -> Result<()> {
        /// How many rows one transaction takes, so the window's reads get their turn.
        const BATCH: usize = 5000;
        const WITHOUT: &str = "remote_updated_at = 0 AND current_version > 0";
        loop {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            conn.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS idx_files_without_time ON files(file_id) WHERE {WITHOUT};"
            ))?;
            let marked = conn.execute(
                &format!(
                    "UPDATE files SET remote_updated_at = ?1
                      WHERE rowid IN (SELECT rowid FROM files WHERE {WITHOUT} LIMIT {BATCH})"
                ),
                params![SERVER_TIME_UNKNOWN],
            )?;
            if marked < BATCH {
                return Ok(());
            }
        }
    }

    /// The first of the two, at a start of the engine. `Some(marked)`: it ran now, and the server's list is asked for.
    /// `None`: it ran before, or nothing is in the Trash. While that list did not come whole (it failed, or the app
    /// ended during it), [`Self::ask_owed_trash_list`] asks for it again.
    pub fn settle_trash_once(&self) -> Result<Option<usize>> {
        self.mark_server_rows_without_a_time()?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (stored, any): (Option<String>, bool) = tx.query_row(
            "SELECT (SELECT value FROM sync_state WHERE key = ?1),
                    EXISTS(SELECT 1 FROM files WHERE status = 'trashing')",
            params![KEY],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if stored.is_some() {
            return Ok(None);
        }
        if !any {
            set_conn(&tx, "done")?;
            tx.commit()?;
            return Ok(None);
        }
        // Not under a folder whose own trash is still in the queue (that one may fail, or lands and marks what is in
        // it), and never a row this PC still has something to send for.
        let live: Vec<String> = {
            let mut stmt = tx.prepare(
                "WITH RECURSIVE sub(file_id) AS (
                     SELECT f.file_id FROM files p JOIN files f ON f.parent_id = p.file_id
                      WHERE p.status = 'trashing' AND p.item_kind = 'folder' AND p.namespace = 'my_files'
                        AND NOT EXISTS (SELECT 1 FROM operation_queue o
                                        WHERE o.file_id = p.file_id AND o.kind = 'trash_file')
                     UNION
                     SELECT f.file_id FROM files f JOIN sub ON f.parent_id = sub.file_id
                 )
                 SELECT file_id FROM files
                  WHERE file_id IN (SELECT file_id FROM sub)
                    AND namespace = 'my_files' AND status NOT IN ('trashing', 'uploading') AND remote_updated_at > 0
                    AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = files.file_id)",
            )?;
            stmt.query_map([], |row| row.get(0))?.collect::<Result<_>>()?
        };
        for id in &live {
            tx.execute("UPDATE files SET status = 'trashing' WHERE file_id = ?1", params![id])?;
            record_file_change_conn(&tx, id, FpChangeKind::Modified, None)?;
        }
        set_conn(&tx, OWED)?;
        // Only what is in the Trash now can be an older version's ([`Self::is_settling`]).
        tx.execute(
            "INSERT OR IGNORE INTO settling_trash (file_id) SELECT file_id FROM files WHERE status = 'trashing'",
            [],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO sync_state (key, value) VALUES (?1, strftime('%s', 'now'))",
            params![SETTLED_AT],
        )?;
        Self::request_resnapshot_conn(&tx)?;
        tx.commit()?;
        Ok(Some(live.len()))
    }

    /// At each tick: asks for the owed list again once its wait is over, or gives it up after [`MAX_TRIES`]. Giving up
    /// changes no row and no file: an item restored under an older version stays in the Trash here, and an empty folder
    /// with a trashed name counts as a new one again. A request that is still there (it is kept until a list came
    /// whole) is not made twice.
    pub fn ask_owed_trash_list(&self, now: i64) -> Result<()> {
        if !self.trash_list_owed()? {
            return Ok(());
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let tries = Self::sync_state_i64(&tx, TRIES)?.unwrap_or(0);
        if tries >= MAX_TRIES {
            set_conn(&tx, GIVEN_UP)?;
            tx.execute("DELETE FROM settling_trash", [])?;
            // The request goes too when nothing else asked: it is kept until a list came whole, so an app that dies of
            // the list would ask for it at every start.
            tx.execute(
                &format!("DELETE FROM sync_state WHERE {ONLY_ASKED_HERE}"),
                params![Self::NEEDS_RESNAPSHOT_KEY, Self::RESNAPSHOT_REASON_KEY],
            )?;
            tx.commit()?;
            tracing::warn!(tries, "the list that settles trashed items did not come whole; given up, the rows stay");
            return Ok(());
        }
        if !waits_conn(&tx, NEXT_AT, now)? && Self::sync_state_i64(&tx, Self::NEEDS_RESNAPSHOT_KEY)?.is_none() {
            Self::request_resnapshot_conn(&tx)?;
        }
        tx.commit()
    }

    /// A list is about to be asked for. `true`: it counts as a try of the owed one. Not inside the wait: a list someone
    /// else asked for then uses up no try, but settles the rows when it comes whole. On a Mac every list counts: there
    /// failures have only their own back-off.
    pub fn count_trash_list_try(&self, now: i64) -> Result<bool> {
        if !self.trash_list_owed()? {
            return Ok(false);
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !cfg!(target_os = "macos") && waits_conn(&tx, NEXT_AT, now)? {
            return Ok(false);
        }
        let tries = Self::sync_state_i64(&tx, TRIES)?.unwrap_or(0).saturating_add(1);
        let asks = Self::sync_state_i64(&tx, ASKS)?.unwrap_or(0).saturating_add(1);
        Self::set_sync_state_i64(&tx, TRIES, tries)?;
        Self::set_sync_state_i64(&tx, ASKS, asks)?;
        Self::set_sync_state_i64(&tx, NEXT_AT, now.saturating_add(wait_after(asks)))?;
        tx.commit()?;
        Ok(true)
    }

    /// The try just counted ended without a whole list: its wait starts now. `reached`: the server answers otherwise. A
    /// PC that is signed out, and a server that is down, give nothing up; the wait grows all the same.
    pub fn trash_list_try_failed(&self, now: i64, reached: bool) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !reached {
            let tries = Self::sync_state_i64(&tx, TRIES)?.unwrap_or(0);
            Self::set_sync_state_i64(&tx, TRIES, (tries - 1).max(0))?;
        }
        let asks = Self::sync_state_i64(&tx, ASKS)?.unwrap_or(0);
        Self::set_sync_state_i64(&tx, NEXT_AT, now.saturating_add(wait_after(asks)))?;
        tx.commit()
    }

    /// The try just counted never left this PC: it is taken back whole, with its wait.
    pub fn trash_list_was_offline(&self) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for key in [TRIES, ASKS] {
            let counted = Self::sync_state_i64(&tx, key)?.unwrap_or(0);
            Self::set_sync_state_i64(&tx, key, (counted - 1).max(0))?;
        }
        Self::set_sync_state_i64(&tx, NEXT_AT, 0)?;
        tx.commit()
    }

    /// The person quit during a list: a try that counted it is taken back, the wait stays.
    pub(super) fn trash_list_was_cut_conn(conn: &Connection) -> Result<()> {
        let tries = Self::sync_state_i64(conn, TRIES)?.unwrap_or(0);
        if tries > 0 {
            Self::set_sync_state_i64(conn, TRIES, tries - 1)?;
        }
        Ok(())
    }

    /// Whether the owed list is inside its wait. Never on a Mac: failures have only their own back-off there.
    pub fn trash_list_waits(&self, now: i64) -> Result<bool> {
        if cfg!(target_os = "macos") || !self.trash_list_owed()? {
            return Ok(false);
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        waits_conn(&conn, NEXT_AT, now)
    }

    /// Whether the pending request for a list is one, made here. It is kept until a list came whole, so without this
    /// it would ask again inside the wait, uncounted, also at every start of an app that dies of the list.
    pub fn only_the_trash_list_is_asked(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM sync_state WHERE {ONLY_ASKED_HERE})"),
            params![Self::NEEDS_RESNAPSHOT_KEY, Self::RESNAPSHOT_REASON_KEY],
            |row| row.get(0),
        )
    }

    /// The second [`Self::settle_trash_once`] made its marks. `None`: it made none.
    pub fn trash_settled_at(&self) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::sync_state_i64(&conn, SETTLED_AT)
    }

    /// Whether `file_id` was in the Trash when [`Self::settle_trash_once`] ran and the list that settles it is still
    /// owed. Only such an item is live again when that list has it (any other list, and this one for an item trashed
    /// since, may be behind the trash: task 0802), and only its folder on disk can be an older version's leftover.
    pub fn is_settling(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM settling_trash WHERE file_id = ?1)")?
            .query_row(params![file_id], |row| row.get(0))
    }

    /// `file_id` is live again: a later trash of it is a new one.
    pub fn forget_settling(&self, file_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM settling_trash WHERE file_id = ?1", params![file_id])?;
        Ok(())
    }

    /// Whether the list [`Self::settle_trash_once`] asked for did not come whole yet.
    pub fn trash_list_owed(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1 AND value = ?2)",
            params![KEY, OWED],
            |row| row.get(0),
        )
    }

    /// A whole list was applied. The ids go first: a process that ends between the two asks for the list again, and
    /// nothing counts as an older version's any more.
    pub fn trash_list_applied(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM settling_trash", [])?;
        conn.execute(
            "UPDATE sync_state SET value = 'done' WHERE key = ?1 AND value = ?2",
            params![KEY, OWED],
        )?;
        Ok(())
    }
}

fn set_conn(conn: &Connection, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![KEY, value],
    )?;
    Ok(())
}
