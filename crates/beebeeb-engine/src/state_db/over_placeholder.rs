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
    /// unknown content from an older version, nor one that was downloaded and freed), with its placeholder's version
    /// recorded (so not a file that lay there before the row did: a rebuilt database, a new install). `None`: not
    /// known; the file is held.
    ///
    /// A placeholder an older version made has no number, only the version's id. That id alone does not name the
    /// current number (a version saved through a public folder link arrives without one, and the row keeps the id
    /// before it), so only a file that has had one version takes that; any other takes the number before the current
    /// one, which the server always refuses: both are kept, and nobody's version is covered unseen.
    pub fn base_under_plain_file(&self, file_id: &str) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let row: Option<(i64, bool, Option<i64>)> = conn
            .query_row(
                "SELECT current_version, minted_object_version_id = current_object_version_id, minted_version_number
                 FROM files
                 WHERE file_id = ?1 AND item_kind = 'file' AND status IN ('cloud_only', 'local')
                   AND local_hash IS NULL AND local_base_version = 0 AND fetched_min_version = 0
                   AND content_seq <= ?2
                   AND minted_object_version_id IS NOT NULL AND current_object_version_id IS NOT NULL",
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
}
