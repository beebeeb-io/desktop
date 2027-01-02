//! M13: the hash a staged copy was given while it was made (`staged_payloads.sha256`), and the swap of a damaged copy
//! for one taken again. A row an older version wrote has no hash: its upload is sent as before.

use super::*;

impl StateDb {
    /// `hash` (SHA-256, hex) is what the staged copy at `path` holds. Written before the queue row that names the copy.
    pub fn set_staged_payload_hash(&self, path: &str, hash: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE staged_payloads SET sha256 = ?2 WHERE path = ?1",
            params![path, hash],
        )?;
        Ok(())
    }

    /// The hash the staged copy at `path` was given; `None` for a path that is no staged copy, or one without a hash.
    pub fn staged_payload_hash(&self, path: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .query_row(
                "SELECT sha256 FROM staged_payloads WHERE path = ?1",
                params![path],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// The claimed upload `op_id` sends the copy at `new` (taken again from the sync folder) in place of the damaged one at
    /// `old`, which is released for the caller to unlink. `false`: the op moved since the claim; nothing was written.
    pub fn swap_staged_payload_claimed(&self, op_id: &str, claim_id: &str, old: &str, new: &str) -> Result<bool> {
        let claim = ClaimId::parse(claim_id).map_err(StateDbError::into_sql)?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE operation_queue SET payload_path = ?4 WHERE op_id = ?1 AND claim_id = ?2 AND payload_path = ?3",
            params![op_id, claim.as_str(), old, new],
        )?;
        if n == 1 {
            // The copy a fetch of the save's place is served from (`place_writes`).
            tx.execute(
                "UPDATE place_writes SET payload_path = ?2 WHERE payload_path = ?1",
                params![old, new],
            )?;
            tx.execute("UPDATE staged_payloads SET completed = 1 WHERE path = ?1", params![old])?;
        }
        tx.commit()?;
        Ok(n == 1)
    }
}
