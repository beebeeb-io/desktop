//! `sync_state`: which keys open the content of the version a shared file is at, once its content was asked for. A
//! version never changes, so it is asked for once. One line per file, of its newest version asked about; it goes with
//! the row (`new_in_share::create_trigger`) and with the account.

use super::*;

/// This and the id of the file. The value is a [`Line`].
pub(super) const CONTENT_OPENS_KEY: &str = "content_opens:";
/// At most this many keys per file, the last ones asked about.
const MOST_KEYS: usize = 4;

/// The version, and per key (a tag of it, never the key) whether it opens the content.
type Line = (String, Vec<(String, bool)>);

fn line_conn(conn: &Connection, file_id: &str) -> Result<Option<Line>> {
    let line: Option<String> = conn
        .prepare_cached("SELECT value FROM sync_state WHERE key = ?1 || ?2")?
        .query_row(params![CONTENT_OPENS_KEY, file_id], |row| row.get(0))
        .optional()?;
    Ok(line.and_then(|line| serde_json::from_str(&line).ok()))
}

impl StateDb {
    /// What is known of the content of `version` of the file `file_id`, per key. Empty: nothing yet.
    pub(crate) fn content_opens(&self, file_id: &str, version: &str) -> Result<Vec<(String, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(line_conn(&conn, file_id)?.filter(|(of, _)| of == version).map(|(_, keys)| keys).unwrap_or_default())
    }

    /// Whether the content of any version of the file `file_id` was asked for.
    pub(crate) fn content_was_asked(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1 || ?2)")?
            .query_row(params![CONTENT_OPENS_KEY, file_id], |row| row.get(0))
    }

    /// Keep `answers` for `version` of the file `file_id`, while it has a row and the account is the one of `revision`
    /// ([`Self::account_revision`]).
    pub(crate) fn remember_content_opens(
        &self,
        file_id: &str,
        version: &str,
        answers: &[(String, bool)],
        revision: u64,
    ) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Ok(());
        }
        let mut keys = answers.to_vec();
        if let Some((_, known)) = line_conn(&conn, file_id)?.filter(|(of, _)| of == version) {
            let others = known.into_iter().filter(|(key, _)| answers.iter().all(|(asked, _)| asked != key));
            keys.extend(others.collect::<Vec<_>>());
        }
        keys.truncate(MOST_KEYS);
        conn.execute(
            "INSERT INTO sync_state (key, value)
             SELECT ?1 || ?2, ?3 WHERE EXISTS(SELECT 1 FROM files WHERE file_id = ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![CONTENT_OPENS_KEY, file_id, serde_json::json!((version, keys)).to_string()],
        )?;
        Ok(())
    }
}
