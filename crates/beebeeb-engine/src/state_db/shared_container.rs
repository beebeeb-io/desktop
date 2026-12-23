//! 0.9.4: up to 0.9.3 the app sent its own folder "Shared with me" to the account as a folder of the person. That folder
//! is the person's now: it stays in the account under its name and gets a place of its own here
//! ([`crate::shared_container::own_leaf`]). A row an earlier version wrote is brought there as the database is opened.

use super::conn::{entry_is_at_conn, move_row_with_entry_conn};
use super::moved_places::{forget_place_conn, place_conn};
use super::*;

/// `sync_state`: the own folders whose identity the container on disk can still have, by id, one per line. Written only
/// when there is one, so it never stands without the rows of an account.
const LEFT_KEY: &str = "shared_container_left";

/// The rows at the container's place: an index of their own, so that every open asks this without reading the table.
fn at_the_container() -> String {
    format!("lower(trim(path, '/')) = '{}'", crate::shared_container::NAME.to_ascii_lowercase())
}

/// As the database is opened. No file is touched: what is directly in such a folder gets a line that says where its entry
/// is, and the entries follow as after any move ([`crate::follow_places`]).
pub(super) fn place_own_folders_beside(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS idx_files_at_the_container ON files(file_id) WHERE {};
         SAVEPOINT shared_container;",
        at_the_container()
    ))?;
    match move_rows(conn) {
        Ok(()) => conn.execute_batch("RELEASE shared_container"),
        Err(e) => {
            conn.execute_batch("ROLLBACK TO shared_container; RELEASE shared_container")?;
            Err(e)
        }
    }
}

fn move_rows(conn: &Connection) -> Result<()> {
    let own: Vec<(String, String, bool, bool)> = conn
        .prepare(&format!(
            "SELECT file_id, path, item_kind = 'folder', status = 'trashing' FROM files WHERE {} AND namespace != ?1",
            at_the_container()
        ))?
        .query_map(params![Namespace::SharedWithMe.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_>>()?;
    let mut left = Vec::new();
    for (id, path, is_folder, trashing) in own {
        if is_folder && !trashing && never_sent_and_empty(conn, &id)? {
            conn.execute("DELETE FROM operation_queue WHERE file_id = ?1", params![id])?;
            conn.execute("DELETE FROM files WHERE file_id = ?1", params![id])?;
            continue;
        }
        let name = path.trim_matches('/').to_string();
        // Its entry is somewhere else still: that one goes to the new place, with what is in it.
        let elsewhere = place_conn(conn, &id)?.is_some();
        move_row_with_entry_conn(conn, &id, &path, &crate::shared_container::beside(&name, &id), None)?;
        if !is_folder || elsewhere {
            continue;
        }
        if trashing {
            // The folder on disk can have its identity all the same, and it can be restored.
            left.push(id);
            continue;
        }
        // The folder on disk is the container from now on. The item gets a new one, and what is in it follows one by one.
        forget_place_conn(conn, &id)?;
        conn.execute("UPDATE files SET status = 'cloud_only' WHERE file_id = ?1 AND status = 'local'", params![id])?;
        conn.execute(
            "UPDATE moved_places SET parent_id = NULL, name = ?2 || '/' || name WHERE parent_id = ?1",
            params![id, name],
        )?;
        let inside: Vec<(String, String)> = conn
            .prepare(
                "SELECT file_id, TRIM(path, '/') FROM files
                 WHERE parent_id = ?1 AND status != 'trashing' AND TRIM(path, '/') != ''
                   AND NOT EXISTS (SELECT 1 FROM moved_places AS m WHERE m.file_id = files.file_id)",
            )?
            .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        for (child, child_path) in inside {
            let leaf = child_path.rsplit('/').next().unwrap_or(&child_path);
            entry_is_at_conn(conn, &child, None, &format!("{name}/{leaf}"), 0)?;
        }
        left.push(id);
    }
    if !left.is_empty() {
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = value || char(10) || excluded.value",
            params![LEFT_KEY, left.join("\n")],
        )?;
    }
    Ok(())
}

/// Whether the folder `id` was only made here: its create still waits, and nothing is in it. One that was tried may
/// have reached the account: the next list gives it back, as an own folder.
fn never_sent_and_empty(conn: &Connection, id: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'create_folder')
            AND NOT EXISTS(SELECT 1 FROM operation_queue
                           WHERE (file_id = ?1 AND kind != 'create_folder') OR parent_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM files WHERE parent_id = ?1)",
        params![id],
        |r| r.get(0),
    )
}

impl StateDb {
    /// The own folders whose identity the container on disk can still have ([`place_own_folders_beside`]).
    pub(crate) fn left_on_the_container(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let ids: Option<String> = conn
            .prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
            .query_row(params![LEFT_KEY], |r| r.get(0))
            .optional()?;
        Ok(ids.map(|ids| ids.lines().map(str::to_string).collect()).unwrap_or_default())
    }
    /// The container on disk carries no identity any more.
    pub(crate) fn container_is_plain(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM sync_state WHERE key = ?1", params![LEFT_KEY])?;
        Ok(())
    }
}
