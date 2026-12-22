//! W4: the version a plain file is based on that was put over an online-only file never opened on this PC.

use super::*;

/// A fresh placeholder's row has had one write of its content columns: the mint's mark that nothing was fetched
/// (`mark_no_fetched_content`, -1 to 0). Every fetch, download, landing or agreed content adds more, and none is ever
/// taken back (`files.content_seq`).
const CONTENT_SEQ_OF_A_MINT: i64 = 1;

impl StateDb {
    /// The base an upload of such a file is sent with: the number of the version its placeholder was made from, so the
    /// server refuses it when the file moved on. Only where no byte of the server's was ever on this PC for `file_id`:
    /// no agreed content, nothing fetched, and the row's content columns written by the mint alone (so not a file of
    /// unknown content from an older version, nor one that was downloaded and freed). That mark is the proof that an
    /// empty placeholder stood there: a file that lay there before the row did (a rebuilt database, a new install) has
    /// none. `None`: not known; the file is held. So is one whose row left the place its placeholder was made at
    /// ([`follow_the_place`]).
    ///
    /// The first full list names no version ids, so they may both be missing. A placeholder an older version made has no
    /// number either. An id alone does not name the current number (a version saved through a public folder link arrives
    /// without one, and the row keeps the id before it), so only a file that has had one version takes that; any other
    /// takes the number before the current one, which the server always refuses: both are kept, and nobody's version is
    /// covered unseen.
    pub fn base_under_plain_file(&self, file_id: &str) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let row: Option<(i64, bool, Option<i64>)> = conn
            .query_row(
                "SELECT current_version, minted_object_version_id IS current_object_version_id, minted_version_number
                 FROM files
                 WHERE file_id = ?1 AND item_kind = 'file' AND status IN ('cloud_only', 'local')
                   AND local_hash IS NULL AND local_base_version = 0 AND fetched_min_version = 0
                   AND content_seq <= ?2",
                params![file_id, CONTENT_SEQ_OF_A_MINT],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(row
            .map(|(current, same_id, minted)| match minted {
                Some(minted) => minted,
                None if same_id && current == 1 => 1,
                None => current - 1,
            })
            .filter(|base| *base > 0))
    }

    /// The placeholder of `file_id` was moved to its row's place by this app, a folder's with what is in it: what stands
    /// there is what was made from the recorded version, so the number counts again ([`follow_the_place`]). Not of an
    /// item in the folder whose own entry is somewhere else.
    pub fn placeholder_came_along(&self, file_id: &str) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE files SET minted_version_number = -minted_version_number
             WHERE minted_version_number < 0 AND file_id IN (
                 WITH RECURSIVE moved(id) AS (
                     SELECT ?1
                     UNION
                     SELECT f.file_id FROM moved CROSS JOIN files AS f ON f.parent_id = moved.id
                      WHERE NOT EXISTS (SELECT 1 FROM moved_places AS m WHERE m.file_id = f.file_id))
                 SELECT id FROM moved)",
            params![file_id],
        )
    }

    /// The placeholder of `made` was created now, from that row as the pass read it: its version's number is recorded.
    /// Only while the row still reads the same (place, size and time): the pass can be minutes behind the list, and a
    /// number the placeholder does not show would let a newer version be covered. Else [`NO_NUMBER`].
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn record_minted_number(&self, made: &FileEntry) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE files SET minted_version_number =
               CASE WHEN size_bytes = ?2 AND modified_at IS ?3 AND trim(path, '/') = trim(?4, '/')
                         AND status != 'trashing' THEN current_version ELSE ?5 END
             WHERE file_id = ?1",
            params![made.file_id, made.size_bytes, made.modified_at, made.path, NO_NUMBER],
        )?;
        Ok(())
    }
}

/// `minted_version_number` of a row whose placeholder is not known to have been at the row's place, or not to show the
/// row's version: a plain file there is held. A placeholder made there writes the number again.
const NO_NUMBER: i64 = 0;

/// The number counts only where the placeholder is. A row that gets another place, or goes to the Trash, may find
/// a file there that has nothing to do with the item, and that file must never go up over it. For another place it is
/// kept below zero, until the placeholder is there too ([`StateDb::placeholder_came_along`]).
///
/// `first`: the column was added just now (once per database). An older version read every plain file at a row's place
/// as `local` and held it; nothing says whether it was put over a placeholder or lay there before, so it stays held.
pub(super) fn follow_the_place(conn: &Connection, first: bool) -> Result<()> {
    if first {
        conn.execute(
            "UPDATE files SET minted_version_number = ?1
             WHERE item_kind = 'file' AND status IN ('local', 'trashing') AND local_hash IS NULL",
            params![NO_NUMBER],
        )?;
    }
    conn.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS files_minted_number_follows_place
         AFTER UPDATE OF path, status ON files
         WHEN NEW.minted_version_number IS NOT {NO_NUMBER}
          AND (trim(NEW.path, '/') IS NOT trim(OLD.path, '/')
               OR (NEW.status = 'trashing' AND OLD.status != 'trashing'))
         BEGIN
             UPDATE files SET minted_version_number =
                 CASE WHEN NEW.status = 'trashing' THEN {NO_NUMBER} ELSE COALESCE(-abs(NEW.minted_version_number), {NO_NUMBER}) END
             WHERE file_id = NEW.file_id;
         END;"
    ))
}
