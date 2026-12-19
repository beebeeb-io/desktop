//! LD-142: "Back this up anyway" kept across restarts. One row per account, backup source folder and path inside it
//! (relative, so a moved source folder keeps working). Emptied by sign-out as account data.
//!
//! Owns: the table. Must not: decide what is skipped (`backup::skips`).

use super::*;

/// Create the table (`CREATE TABLE IF NOT EXISTS`, so a re-open is a no-op).
pub(super) fn create_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS backup_skip_overrides (
             account_owner TEXT NOT NULL,
             source TEXT NOT NULL,
             rel_path TEXT NOT NULL,
             PRIMARY KEY (account_owner, source, rel_path)
         );",
    )
}

impl StateDb {
    /// Keep "back this up anyway" for `rel_path` under the backup source `source` (nothing when no owner is recorded).
    pub fn put_backup_skip_override(&self, source: &str, rel_path: &str) -> Result<()> {
        let Some(owner) = self.backup_owner_key()? else {
            return Ok(());
        };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT OR IGNORE INTO backup_skip_overrides (account_owner, source, rel_path) VALUES (?1, ?2, ?3)",
            params![owner, source, rel_path],
        )?;
        Ok(())
    }

    /// The current owner's overrides as (source, relative path) (empty when no owner is recorded).
    pub fn backup_skip_overrides(&self) -> Result<Vec<(String, String)>> {
        let Some(owner) = self.backup_owner_key()? else {
            return Ok(Vec::new());
        };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT source, rel_path FROM backup_skip_overrides WHERE account_owner = ?1 ORDER BY source, rel_path",
        )?;
        let rows = stmt.query_map(params![owner], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect()
    }
}
