//! Local state the engine itself opens or empties: the state database for a configuration, and the macOS
//! hydrate cache; and the one gate every purge asks before it deletes a path (`is_disposable_cache_path`) with its
//! roots. Must not decide when a purge runs (sign-out and lock do, in the shell).

use std::path::PathBuf;

/// Task 2488: `pub` only with the `direct-state-db` feature (the Tauri shell). The native shell reaches the local
/// state through `app::Engine::local_state`.
#[cfg(any(test, feature = "direct-state-db"))]
pub fn state_db_for_config(
    identity: &'static crate::identity::EngineIdentity,
    cfg: &crate::config::DesktopConfig,
) -> Result<Option<crate::state_db::StateDb>, String> {
    state_db_for_config_unbound(identity, cfg)
}

/// The state database for a configuration, opened WITHOUT asking whose it is: for the engine's own device-level
/// reads (`backup::stop`) and the Tauri shell's door above.
#[cfg(any(test, feature = "direct-state-db"))]
pub(crate) fn state_db_for_config_unbound(
    identity: &'static crate::identity::EngineIdentity,
    cfg: &crate::config::DesktopConfig,
) -> Result<Option<crate::state_db::StateDb>, String> {
    let Some(_) = &cfg.sync_root else {
        return Ok(None);
    };
    let db_path = crate::state_paths::beebeeb_state_dir_for(identity)?.join(crate::state_paths::STATE_DB_FILENAME);
    if !db_path.exists() {
        return Ok(None);
    }
    crate::state_db::StateDb::open(&db_path)
        .map(Some)
        .map_err(|e| format!("open state.db: {e}"))
}

/// Whether `state.db` in `state_dir` still has the form an older version gave it. Reads only, once a move aside that
/// stopped halfway is put back: a look at the database without its `-wal` leaves an empty one in that place.
pub fn state_db_has_an_older_form(state_dir: &std::path::Path) -> bool {
    crate::moved_aside::put_back_sides(state_dir);
    crate::state_db::StateDb::has_an_older_form(&crate::state_paths::state_db_path_from_state_dir(state_dir))
}

/// The one word a damage note holds when the whole read of the list found it damaged.
pub const DAMAGE_NOTE_DAMAGED: &str = "damaged";

/// Whether `state.db` in `state_dir` is to be read whole before the engine opens it: the damage note is there and
/// empty. Reads only the note.
pub fn state_db_is_to_be_read_whole(state_dir: &std::path::Path) -> bool {
    matches!(std::fs::read(state_dir.join(DAMAGE_NOTE_FILENAME)), Ok(bytes) if bytes.is_empty())
}

/// What a whole read of `state.db` found ([`read_state_db_whole`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateDbWholeRead {
    /// Every page could be read: the damage note is gone.
    Sound,
    /// A page could not be read: the damage note holds [`DAMAGE_NOTE_DAMAGED`], and the next start puts the list
    /// aside without reading it again.
    Damaged,
    /// The list could not be opened or read for another reason: the damage note stays as it is.
    Failed,
}

/// Opens `state.db` in `state_dir` and reads every page of it. Seconds on a large account with a slow disk, so a
/// host calls it on a worker with a window open, before the engine opens the list.
pub fn read_state_db_whole(state_dir: &std::path::Path) -> StateDbWholeRead {
    let path = crate::state_paths::state_db_path_from_state_dir(state_dir);
    let note = state_dir.join(DAMAGE_NOTE_FILENAME);
    // As at a start: a move aside that stopped halfway goes back first, so the list is read with its newest changes.
    crate::moved_aside::put_back_sides(state_dir);
    if matches!(path.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
        // The list the note was about is not there, and none is made here.
        let _ = std::fs::remove_file(&note);
        return StateDbWholeRead::Sound;
    }
    let opened = crate::state_db::StateDb::open(&path).and_then(|db| {
        db.has_account_data()?;
        db.owner()?;
        db.read_every_page()
    });
    match opened {
        Ok(()) => {
            let _ = std::fs::remove_file(&note);
            StateDbWholeRead::Sound
        }
        Err(error) if is_corrupt_state_db_error(&error) => {
            if crate::flushed::replace(&note, DAMAGE_NOTE_DAMAGED.as_bytes()).is_err() {
                tracing::warn!("the local list has a page that cannot be read; the note could not be written");
            } else {
                tracing::warn!("the local list has a page that cannot be read; the next start puts it aside");
            }
            StateDbWholeRead::Damaged
        }
        Err(_) => {
            tracing::warn!("the local list could not be read whole; the note stays");
            StateDbWholeRead::Failed
        }
    }
}

/// Give `state.db` in `state_dir` today's form and close it again. Minutes on a large library with a slow disk, so a
/// host calls it on a worker with a window open. One transaction: ended half way, the old form is what is left.
///
/// False when the disk has no room for it: trying again at once would take as long and end the same. Any other failure
/// is only logged: the start opens the database itself and says what is wrong.
pub fn give_state_db_todays_form(state_dir: &std::path::Path) -> bool {
    let Err(error) = crate::state_db::StateDb::open(crate::state_paths::state_db_path_from_state_dir(state_dir)) else {
        return true;
    };
    tracing::warn!("state.db could not be opened");
    crate::engine_bridge::error_category(&error) != "database_full"
}

/// What became of the state database at a sign-out or sign-in (backlog 1857).
#[derive(Debug, PartialEq, Eq)]
pub enum StateDbCheck {
    /// No `state.db`, or one that opens: nothing was changed.
    Sound,
    /// `state.db` is corrupt (SQLite says not-a-database or malformed). It was moved aside to this path, with its
    /// `-wal` and `-shm` files, so the next sign-in starts a fresh one. The caller says so to the person.
    MovedAside(PathBuf),
}

/// Is this open error SQLite's "the file is corrupt"? By result code only (`error_category`), never by text.
pub fn is_corrupt_state_db_error(error: &(dyn std::error::Error + 'static)) -> bool {
    crate::engine_bridge::error_category(error) == "database_corrupt"
}

/// The file next to `state.db` that says a run met a page it could not read: the next start reads the whole database once.
pub const DAMAGE_NOTE_FILENAME: &str = "state.db.read-whole";

/// `error` came out of `db`. When it says the database is damaged, the next start reads it whole and puts it aside if
/// it is ([`move_corrupt_state_db_aside`]). Any other error: nothing.
pub fn note_damage(db: &crate::state_db::StateDb, error: &(dyn std::error::Error + 'static)) {
    if !is_corrupt_state_db_error(error) {
        return;
    }
    let Some(note) = db
        .file_path()
        .and_then(|path| path.parent().map(|dir| dir.join(DAMAGE_NOTE_FILENAME)))
    else {
        return;
    };
    if note.exists() {
        return;
    }
    // A note that cannot be written is tried again at the next read that meets the page.
    if std::fs::write(note, b"").is_ok() {
        tracing::warn!("the local list has a page that cannot be read; the next start reads it whole");
    }
}

/// Opens `state.db` in `state_dir`. A corrupt one is moved aside (never deleted: the person may still want it
/// looked at) and reported as [`StateDbCheck::MovedAside`]. Any other failure to open (busy, read-only, a
/// permission error) is an `Err` and the file stays where it is: it fails closed, it never starts over on a
/// database that may be healthy. When the one moved aside goes: `app::moved_aside_settle`.
/// After a run that met a damaged page it reads the whole database first. A note that says the whole read found it
/// damaged is the answer already: it is moved aside without another read.
pub fn move_corrupt_state_db_aside(state_dir: &std::path::Path) -> Result<StateDbCheck, String> {
    let path = crate::state_paths::state_db_path_from_state_dir(state_dir);
    crate::moved_aside::put_back_sides(state_dir);
    let note = state_dir.join(DAMAGE_NOTE_FILENAME);
    match std::fs::metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // The next list is a new one, and a note left here is not about it.
            let _ = std::fs::remove_file(&note);
            return Ok(StateDbCheck::Sound);
        }
        Err(error) => return Err(format!("check state.db: {error}")),
        Ok(meta) if !meta.is_file() => return Err("state.db is not a file".to_string()),
        Ok(_) => {}
    }
    // The word is about the list that is here now, so it is taken back before that list moves: a note that outlives the
    // move only asks for a read of the new one. While the word cannot be taken back, the list is read whole instead.
    let known_damaged = std::fs::read(&note).is_ok_and(|text| text == DAMAGE_NOTE_DAMAGED.as_bytes())
        && crate::flushed::replace(&note, b"").is_ok();
    if !known_damaged {
        let read_whole = note.is_file();
        let opened = crate::state_db::StateDb::open(&path).and_then(|db| {
            db.has_account_data()?;
            // Every start reads this before the first tick, and refuses without it: no tick would come to note the page.
            db.owner()?;
            if read_whole { db.read_every_page() } else { Ok(()) }
        });
        let error = match opened {
            Ok(()) => {
                // One that stays only costs the next start another whole read.
                let _ = std::fs::remove_file(&note);
                return Ok(StateDbCheck::Sound);
            }
            Err(error) => error,
        };
        if !is_corrupt_state_db_error(&error) {
            return Err(format!("open state.db: {error}"));
        }
    }
    let aside = crate::moved_aside::unused_path(state_dir, crate::moved_aside::Why::Corrupt)?;
    // RC2-4: the fresh `state.db` lists the files again with no content agreed with the server. The marker this leaves
    // asks the engine to check the files on disk against the server's content once the first pull is in
    // (`EngineBridge::check_after_rebuild`). A marker that cannot be written leaves them held, as before: never lost.
    if let Err(error) = crate::moved_aside::move_state_db(state_dir, &aside) {
        if known_damaged {
            let _ = crate::flushed::replace(&note, DAMAGE_NOTE_DAMAGED.as_bytes());
        }
        return Err(error);
    }
    tracing::warn!("state.db was corrupt; moved aside, the next sign-in starts fresh");
    Ok(StateDbCheck::MovedAside(aside))
}

/// RC2-4: the file next to `state.db` that says a rebuilt `state.db` still owes the check of the files on disk.
pub const REBUILT_CHECK_FILENAME: &str = "state.db.rebuilt-check";

/// RC2-4: the check a rebuilt `state.db` owes. Its file lists the ids of files already checked whose bytes on disk
/// differ from the server's content (held as real edits; never downloaded again by this check). Ids only, no names.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RebuiltCheck {
    /// When the engine first saw the rebuild's first pull in (seconds since the epoch), if it has.
    pub pulled_at: Option<i64>,
    pub differing: std::collections::BTreeSet<String>,
}

/// RC2-4: the check ends only once no file is left to check this long after the first pull, so rows a platform
/// marks synced a little after that pull (Windows' placeholders) are checked too.
pub const REBUILT_CHECK_SETTLE_SECS: i64 = 600;

impl RebuiltCheck {
    fn path(state_dir: &std::path::Path) -> PathBuf {
        state_dir.join(REBUILT_CHECK_FILENAME)
    }

    /// A rebuild owes the check: a fresh marker (a second rebuild starts it again, empty).
    pub fn owe(state_dir: &std::path::Path) -> std::io::Result<()> {
        crate::flushed::replace(&Self::path(state_dir), b"")
    }

    /// The check owed in `state_dir`, or `None` when none is.
    pub fn read(state_dir: &std::path::Path) -> std::io::Result<Option<Self>> {
        match std::fs::read_to_string(Self::path(state_dir)) {
            Ok(text) => {
                let mut owed = Self::default();
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    match line.strip_prefix("pulled_at=") {
                        Some(at) => owed.pulled_at = at.parse().ok(),
                        None => {
                            owed.differing.insert(line.to_string());
                        }
                    }
                }
                Ok(Some(owed))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Records the files found differing so far.
    pub fn save(&self, state_dir: &std::path::Path) -> std::io::Result<()> {
        let mut text = String::new();
        if let Some(at) = self.pulled_at {
            text.push_str(&format!("pulled_at={at}\n"));
        }
        for id in &self.differing {
            text.push_str(id);
            text.push('\n');
        }
        crate::flushed::replace(&Self::path(state_dir), text.as_bytes())
    }

    /// Every file is checked: no check is owed any more.
    pub fn finish(state_dir: &std::path::Path) -> std::io::Result<()> {
        match std::fs::remove_file(Self::path(state_dir)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// Task 1670 round 2: wipe the macOS hydrate-cache staging directory at every
/// account-security boundary (sign-out, lock, daemon startup) so a decrypted
/// plaintext copy staged for a Finder open can never outlive the boundary
/// that's supposed to end its access — independent of, and in addition to,
/// the per-request cleanup `fetchContents` itself does. Distinct from the
/// general local-file/smart-cache purge `purge_local_state_files` runs on
/// sign-out: THAT purge intentionally does NOT run on lock (lock keeps the
/// regular local file cache so re-unlocking stays fast), but the hydrate
/// cache holds nothing but ephemeral per-open staging copies, so it is always
/// safe — and always right — to empty here too. Best-effort and non-fatal:
/// logout/lock must always appear to succeed, and daemon startup must never
/// block on this.
#[cfg(target_os = "macos")]
pub fn purge_macos_hydrate_cache(identity: &crate::identity::EngineIdentity, context: &str) {
    let dir = crate::ipc_socket::macos_hydrate_cache_dir(identity);
    match crate::ipc_socket::macos_purge_hydrate_cache_dir(&dir) {
        Ok(removed) if removed > 0 => {
            tracing::info!(removed, context, "purged macOS hydrate-cache staged plaintext");
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(error = %error, context, "failed to purge macOS hydrate-cache dir (best-effort)");
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn purge_macos_hydrate_cache(_identity: &crate::identity::EngineIdentity, _context: &str) {}

pub fn disposable_cache_roots(identity: &crate::identity::EngineIdentity) -> Vec<PathBuf> {
    disposable_cache_roots_in(
        identity.scratch_dir_in(&std::env::temp_dir()),
        dirs::cache_dir().map(|dir| identity.scratch_dir_in(&dir)),
        macos_hydrate_cache_root(identity),
        &crate::engine_bridge::FinderStagingBases::current(identity),
    )
}

/// The hydrate cache's root on a Mac (task 1670); none elsewhere.
pub fn macos_hydrate_cache_root(identity: &crate::identity::EngineIdentity) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(crate::ipc_socket::macos_hydrate_cache_dir(identity))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = identity;
        None
    }
}

/// Spec 2026-10-10 §7.1 (U12): the roots `is_disposable_cache_path` accepts, from directories passed in, so a test can
/// check a release layout. The temp dir, the cache dir, the macOS hydrate cache, then every staging folder (spec
/// 2026-10-09 §8.4), never the whole data dir.
pub fn disposable_cache_roots_in(
    temp_dir: PathBuf,
    cache_dir: Option<PathBuf>,
    hydrate_cache_dir: Option<PathBuf>,
    staging: &crate::engine_bridge::FinderStagingBases,
) -> Vec<PathBuf> {
    let mut roots = vec![temp_dir];
    roots.extend(cache_dir);
    // Task 1670 round 2, Codex P1 (PR #75): `hydrate_file` records a macOS
    // hydrate-cache destination as `cache_path` via `mark_cached`, same as
    // any other cache entry. Without this, `is_disposable_cache_path` (the
    // gate `purge_local_state_files` — sign-out's purge — checks every
    // candidate path against) would refuse to remove it, since neither
    // `std::env::temp_dir()` nor `dirs::cache_dir()` contains it — a
    // sign-out purge would silently skip a staged plaintext file. In
    // practice `fetchContents` (`FileProviderExtension.swift`) already
    // deletes its own staged file unconditionally right after every
    // `completionHandler` call, and the dedicated
    // `macos_purge_hydrate_cache_dir` sweep (`purge_macos_hydrate_cache`)
    // independently wipes this whole directory on sign-out/lock/startup —
    // so this is defense in depth for the general-purpose per-path cleanup
    // machinery, not the primary mechanism, but it closes the gap Codex
    // named precisely (this general machinery must never treat a path
    // holding decrypted plaintext as "not ours to remove").
    roots.extend(hydrate_cache_dir);
    // Every folder a Finder write's plaintext copy is staged in, or was staged in by an earlier build (spec
    // 2026-10-09 §8.4): on macOS the data dir's `beebeeb/finder-writes`, which is under neither root above, so
    // without it a sign-out would skip those copies and leave plaintext on disk. The folders themselves, never the
    // whole data dir.
    roots.extend(staging.candidates());
    roots
}

/// `…/Logs/<the identity's log folder>` (`Logs/Beebeeb` for the real app) anywhere in `path`: the lifecycle log's directory, in the home or in the app's
/// container (spec 2026-10-06 §8). It survives sign-out, Repair and the account reset, so no purge may treat anything under it as disposable, whatever root it sits in.
pub fn is_lifecycle_log_path(identity: &crate::identity::EngineIdentity, path: &std::path::Path) -> bool {
    let names: Vec<&str> = path.components().filter_map(|part| part.as_os_str().to_str()).collect();
    names
        .windows(2)
        .any(|pair| pair[0].eq_ignore_ascii_case("Logs") && pair[1].eq_ignore_ascii_case(identity.logs_dir_name()))
}

pub fn is_disposable_cache_path(identity: &crate::identity::EngineIdentity, path: &std::path::Path) -> bool {
    if is_lifecycle_log_path(identity, path) || crate::left_in_place::is_left(path) {
        return false;
    }
    let canonical_path = match path.canonicalize() {
        Ok(path) => path,
        Err(_) => {
            let Some(parent) = path.parent() else {
                return false;
            };
            let Ok(parent) = parent.canonicalize() else {
                return false;
            };
            match path.file_name() {
                Some(name) => parent.join(name),
                None => parent,
            }
        }
    };
    // A symlink into the log directory is the same directory.
    if is_lifecycle_log_path(identity, &canonical_path) {
        return false;
    }
    disposable_cache_roots(identity)
        .into_iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| canonical_path.starts_with(root))
}

/// A development build's read-only look at one state database file the person names (`--db` of the native app).
/// It asks nobody whose the file is: it is the developer's own file, on their own command line. Compiled into debug
/// builds and builds with the `dev-viewer` feature only; a shipped build has no such door (task 2488).
#[cfg(any(debug_assertions, test, feature = "dev-viewer"))]
pub fn open_for_dev_viewer(
    path: &std::path::Path,
) -> Result<crate::state_db::StateDb, crate::state_db::ReadOnlyOpenError> {
    crate::state_db::StateDb::open_read_only(path)
}

#[cfg(test)]
#[path = "local_state_tests.rs"]
mod local_state_tests;
