//! Notes which keys of what the owner adds to a folder that is shared already are owed to its members: the desktop
//! side of the web client's `owner-upload-key.ts`, up to the question.
//!
//! [`EngineBridge::for_members`] decides at the person's own change, before it is queued, which shared folders it goes
//! into, and [`EngineBridge::owe_member_keys`] writes that down (`state_db/share_keys.rs`, ids only). Nothing here
//! sends a key: what is owed is only noted, and the window (`crate::app::shares_api::files_only_yours`) asks and
//! shares exactly what it showed (`crate::app::shares_api::share_these`). Nothing that the server reports adds an
//! item: no listing, no sync change and no move made elsewhere.
//!
//! The note helpers are kept for the hooks of the person's own changes (create, move, upload), which are not in this
//! tree yet.
#![allow(dead_code)]

use super::*;
use crate::engine_bridge::EngineBridge;

/// The most folders a walk up goes through.
const MOST_FOLDERS_UP: usize = 256;

/// The shared folders an item goes into by the person's own change.
pub(crate) struct ForMembers {
    roots: Vec<String>,
    revision: u64,
}

impl ForMembers {
    pub(crate) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }
}

/// How an item came into a shared folder.
#[derive(Clone, Copy)]
pub(crate) enum Added<'a> {
    Made,
    /// From this folder, with all that is in it.
    Moved { from: Option<&'a str> },
}

impl EngineBridge {
    /// The shared folders of this account that `parent` is in, itself included, as the person sees them at this moment.
    /// `place`: the item's path as the person's own change named it. A shared folder counts only when its path is part of
    /// that path; without one (a change that names its folder by id only) only when the person made every folder between.
    pub(crate) fn for_members(&self, parent: Option<&str>, place: Option<&str>) -> ForMembers {
        let roots = if parent.is_some() {
            self.shared_folders_above(parent, place).unwrap_or_default()
        } else {
            Vec::new()
        };
        ForMembers {
            roots,
            revision: self.db().account_revision(),
        }
    }

    fn shared_folders_above(&self, parent: Option<&str>, place: Option<&str>) -> anyhow::Result<Vec<String>> {
        if self.db().place_of_new(parent)? != crate::state_db::PlaceOfNew::OwnDrive
            || place.is_some_and(|place| {
                crate::known_folder::backup_source_key_for_this_device(place.trim_matches('/')).is_some()
            })
        {
            return Ok(Vec::new());
        }
        let place = place.map(|place| place.trim_matches('/'));
        let mut roots = Vec::new();
        let mut own_so_far = true;
        let mut above = parent.map(str::to_string);
        for _ in 0..MOST_FOLDERS_UP {
            let Some(id) = above else { break };
            let Some(row) = self.db().get_file(&id)? else { break };
            if self.db().has_seen_folder_custody(&id)? {
                let path = row.path.trim_matches('/');
                let seen = match place {
                    Some(place) => !path.is_empty() && place.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')),
                    None => own_so_far,
                };
                if seen {
                    roots.push(id.clone());
                }
            }
            own_so_far &= matches!(class_of(&id), Ok(ItemClass::Owner));
            above = row.parent_id;
        }
        Ok(roots)
    }

    /// The person's change of `item` is queued: its key, and of a folder that came from outside those of all in it, are
    /// owed to the folders of `to`. Never fails the change. Returns whether the item's key is owed. Only noted: the
    /// window sends (`crate::app::shares_api::share_these`), never this.
    pub(crate) fn owe_member_keys(&self, to: &ForMembers, item: &str, added: Added<'_>) -> bool {
        if to.is_empty() || !matches!(class_of(item), Ok(ItemClass::Owner)) || self.is_request_row(item) {
            return false;
        }
        let made = matches!(added, Added::Made);
        let mut owed = false;
        for root in &to.roots {
            let written = self.db().owe_share_key(root, item, made, to.revision).and_then(|()| match added {
                Added::Moved { from } if !self.is_in_folder(from, root) => {
                    self.db().owe_share_keys_in(root, item, to.revision).map(|_| ())
                }
                _ => Ok(()),
            });
            match written {
                Ok(()) => owed = true,
                Err(e) => tracing::warn!(error = %e, "member keys: an item could not be noted"),
            }
        }
        owed
    }

    /// The item of this create was made by the queue, not by the person: its key is owed to nobody.
    pub(crate) fn owe_no_member_key(&self, created: &crate::engine_bridge::FinderWriteOutcome) {
        let crate::engine_bridge::FinderWriteOutcome::Queued { file_id: Some(id), .. } = created else {
            return;
        };
        for root in self.db().roots_owed_share_keys().unwrap_or_default() {
            if let Err(e) = self.db().forget_owed_share_keys(&root, [id.as_str()]) {
                tracing::warn!(error = %e, "member keys: the noted items could not be read");
            }
        }
    }

    /// Whether `folder` is `root` or in it, by the rows.
    fn is_in_folder(&self, folder: Option<&str>, root: &str) -> bool {
        let mut above = folder.map(str::to_string);
        for _ in 0..MOST_FOLDERS_UP {
            let Some(id) = above else { break };
            if id == root {
                return true;
            }
            above = self.db().get_file(&id).ok().flatten().and_then(|row| row.parent_id);
        }
        false
    }
}

/// The key of an own item, only when it opens the item's encrypted name. An item made on this device has the key of
/// its id also before the server's list named it. `None`: not known here, or a name that proves nothing.
pub(crate) fn provable_key(
    db: &StateDb,
    master: &MasterKey,
    id: &str,
    kind: ItemKind,
    made_here: bool,
) -> anyhow::Result<Option<FileKey>> {
    if class_of(id)? != ItemClass::Owner
        || db.get_owned_key_record(id)?.is_some_and(|record| record.request_row)
    {
        return Ok(None);
    }
    let Some(record) = db.get_owned_key_record(id)? else {
        return Ok(made_here.then(|| beebeeb_core::kdf::derive_file_key(master, id.as_bytes())));
    };
    if record.blocked_fingerprint.is_some() || !record.name_encrypted.starts_with('{') {
        return Ok(None);
    }
    let resolved = keys::resolve_owned_key(master, id, kind, None, None, &record.name_encrypted, None);
    Ok(resolved.ok().and_then(|resolved| {
        let proven = matches!(
            resolved.origin,
            keys::KeyOrigin::Derived | keys::KeyOrigin::DerivedBinary
        ) && authenticate(&resolved.key, &record.name_encrypted).is_ok();
        proven.then_some(resolved.key)
    }))
}
