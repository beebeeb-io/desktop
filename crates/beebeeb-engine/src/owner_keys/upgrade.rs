//! Gives a folder of this account that was shared without a custody record that record, in one write for all its key
//! rows (L11). The folder key comes from the owner's own copy in an invite, never a new one, and nothing is sent unless
//! every row opens with it. The rows stay the same rows: nobody gets an item through this.

use super::publish::MOST_FOLDERS_UP;
use super::*;
use crate::engine_bridge::{EngineBridge, error_http_status};

/// The service's answers here that are a state of the folder, not a failed request.
enum Refusal {
    /// The folder has its record already.
    HasRecord,
    /// The folder's rows are others than the ones sent.
    OtherRows,
    /// Not at this moment, or not for this account.
    NotNow,
}

/// `Err`: everything that is the request's failure (signed out, a server error, no connection).
fn refusal(error: anyhow::Error) -> anyhow::Result<Refusal> {
    let text = error.to_string();
    match error_http_status(&error) {
        Some(409) if text.contains("custody_exists") => Ok(Refusal::HasRecord),
        Some(409) if text.contains("rewrap_incomplete") => Ok(Refusal::OtherRows),
        Some(409) if text.contains("share_busy") => Ok(Refusal::NotNow),
        Some(400 | 404 | 413 | 501) => Ok(Refusal::NotNow),
        _ => Err(error),
    }
}

/// The owner's copies of the folder's key in the invites to `id`, whatever became of the invite: newest first, each
/// once.
fn owner_copies(invites: &Value, id: &str) -> Vec<Vec<u8>> {
    let mut sent: Vec<&Value> = invites["invites"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|invite| invite["file_id"] == id && invite["is_folder_share"] == true)
        .collect();
    sent.sort_by(|a, b| {
        b["created_at"]
            .as_str()
            .unwrap_or_default()
            .cmp(a["created_at"].as_str().unwrap_or_default())
    });
    let mut seen = HashSet::new();
    sent.into_iter()
        .filter_map(|invite| normalize_wrap(&invite["encrypted_owner_folder_key"]).ok().flatten())
        .filter(|copy| seen.insert(copy.clone()))
        .collect()
}

/// The folder key from `copies`: every purpose-bound copy is tried before any legacy one, which core opens only with
/// proof over the folder's own rows.
fn folder_key(master: &MasterKey, id: &str, copies: &[Vec<u8>], rows: &[Value]) -> Option<FileKey> {
    if let Some(key) = copies.iter().find_map(|copy| invite_owner_copy(master, id, copy)) {
        return Some(key);
    }
    let proof: Vec<(&str, Vec<u8>)> = rows
        .iter()
        .filter_map(|row| {
            let wrap = normalize_wrap(&row["encrypted_file_key"]).ok().flatten()?;
            Some((row["file_id"].as_str()?, wrap))
        })
        .collect();
    copies.iter().find_map(|copy| {
        beebeeb_core::kdf::open_legacy_invite_owner_copy(
            master,
            id.as_bytes(),
            copy,
            proof
                .iter()
                .map(|(file_id, wrap)| (file_id.as_bytes(), wrap.as_slice())),
        )
    })
}

/// Every row sealed again for the folder `id`, as (item, wrap in base64). `None` when one does not open.
fn sealed_again(folder_key: &FileKey, id: &str, rows: &[Value]) -> Option<Vec<(String, String)>> {
    rows.iter()
        .map(|row| {
            let file_id = row["file_id"].as_str()?;
            let frame = normalize_wrap(&row["encrypted_file_key"]).ok().flatten()?;
            let item_key = beebeeb_core::kdf::open_legacy_child_key(folder_key, &frame)?;
            // The kind is part of the new seal, so it is taken from the row and never assumed.
            let kind = if row["is_folder"].as_bool()? { 2 } else { 1 };
            let wrap = keys::wrap_child_key(folder_key, id, file_id, kind, &item_key).ok()?;
            Some((file_id.to_string(), STANDARD.encode(wrap)))
        })
        .collect()
}

impl EngineBridge {
    /// Gives the own folder `id` its custody record. `invites`: the answer of `sent_folder_invites`. `Ok(true)`: the
    /// record is there, opens and is remembered. `Ok(false)`: not now, the caller asks again later. The one write is
    /// all or nothing, and nothing is kept here before the record was read back, so a stop in between only means that
    /// the next look begins again.
    pub(super) async fn give_folder_its_record(
        &self,
        scope: &AccountScope<'_>,
        id: &str,
        invites: &Value,
    ) -> anyhow::Result<bool> {
        if self.is_under_a_custody_folder(id)? {
            return Ok(false);
        }
        let master = MasterKey::from_bytes(*scope.api.master_key());
        let copies = owner_copies(invites, id);
        // Twice at most: an item can be added between the read and the write.
        for _ in 0..2 {
            let answer = scope.api.legacy_folder_keys(id).await;
            scope.check()?;
            let body = match answer {
                Ok(body) => body,
                Err(error) => match refusal(error)? {
                    Refusal::HasRecord => return self.record_opens(scope, &master, id).await,
                    Refusal::OtherRows | Refusal::NotNow => return Ok(false),
                },
            };
            let rows = body["keys"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("invalid key inventory"))?;
            let Some(key) = folder_key(&master, id, &copies, rows) else {
                tracing::debug!(copies = copies.len(), "folder record: no copy of the folder key opens");
                return Ok(false);
            };
            let Some(sealed) = sealed_again(&key, id, rows) else {
                tracing::debug!(rows = rows.len(), "folder record: not every row opens, nothing sent");
                return Ok(false);
            };
            let wrapped = STANDARD.encode(keys::wrap_folder_custody(&master, id, &key)?);
            scope.check()?;
            let answer = scope.api.upgrade_shared_folder_key(id, &wrapped, &sealed).await;
            scope.check()?;
            match answer {
                Ok(_) => {
                    tracing::debug!(rows = sealed.len(), "folder record: written");
                    return self.record_opens(scope, &master, id).await;
                }
                Err(error) => match refusal(error)? {
                    Refusal::HasRecord => return self.record_opens(scope, &master, id).await,
                    Refusal::OtherRows => {}
                    Refusal::NotNow => return Ok(false),
                },
            }
        }
        Ok(false)
    }

    /// Whether a folder above `id` has custody: its record covers what is in it. A way up that is not here as a whole,
    /// or longer than [`MOST_FOLDERS_UP`], counts as one that has.
    fn is_under_a_custody_folder(&self, id: &str) -> anyhow::Result<bool> {
        let mut above = self.db().get_file(id)?.and_then(|row| row.parent_id);
        for _ in 0..MOST_FOLDERS_UP {
            let Some(folder) = above.filter(|folder| !folder.is_empty()) else {
                return Ok(false);
            };
            if self.db().has_seen_folder_custody(&folder)? {
                return Ok(true);
            }
            let Some(row) = self.db().get_file(&folder)? else {
                return Ok(true);
            };
            above = row.parent_id;
        }
        Ok(above.is_some_and(|folder| !folder.is_empty()))
    }

    /// Reads the record back, and remembers it only when it opens.
    async fn record_opens(&self, scope: &AccountScope<'_>, master: &MasterKey, id: &str) -> anyhow::Result<bool> {
        let answer = scope.api.get_shared_folder(id).await;
        scope.check()?;
        let row = match answer {
            Ok(row) => row,
            Err(error) => {
                refusal(error)?;
                return Ok(false);
            }
        };
        let opens = normalize_wrap(&row["owner_wrapped_folder_key"])
            .ok()
            .flatten()
            .is_some_and(|wrap| keys::unwrap_folder_custody(master, id, &wrap).is_ok());
        if opens {
            scope.remember_custody(id)?;
            self.db().retry_unreadable_names()?;
        }
        Ok(opens)
    }
}
