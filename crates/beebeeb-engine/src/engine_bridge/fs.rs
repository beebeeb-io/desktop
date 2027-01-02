//! `fs` items split out of `engine_bridge.rs`.

use super::*;

/// Name of the per-sync-root state directory (mirrors `runner::STATE_DIR`).
pub(super) const SYNC_STATE_DIR: &str = ".beebeeb";

/// Name of the cross-process lock file the engine writes at the sync root.
pub(super) const SYNC_LOCK_FILE: &str = ".beebeeb-sync.lock";

/// True if `path` is something the engine itself writes (so it must never be
/// fed back as a user upload): the `<sync_root>/.beebeeb-sync.lock`, anything
/// inside `<sync_root>/.beebeeb/`, or any path component named `.beebeeb`
/// (defense in depth for a nested-root layout).
///
/// Shared by [`EngineBridge::classify_local_path`] (filter 1) so the retired
/// `notify` path and the Windows Cloud Files NOTIFY callbacks run ONE identical
/// engine-internal check.
pub fn path_is_engine_internal(sync_root: &Path, path: &Path) -> bool {
    let state_dir = sync_root.join(SYNC_STATE_DIR);
    let lock = sync_root.join(SYNC_LOCK_FILE);
    if path == lock || path.starts_with(&state_dir) {
        return true;
    }
    path.components()
        .any(|c| matches!(c.as_os_str().to_str(), Some(SYNC_STATE_DIR)))
}

/// `path` in its one canonical form: symlinks/junctions resolved, 8.3 names expanded, on-disk case, and
/// no `\\?\` verbatim prefix (so an already-canonical drive path is returned unchanged). A path that
/// cannot be resolved (missing, no access) is returned as given. LD-0116.
pub fn canonical_root(path: &Path) -> std::path::PathBuf {
    let Ok(canon) = std::fs::canonicalize(path) else {
        return path.to_path_buf();
    };
    if let Some(s) = canon.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            let b = rest.as_bytes();
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                return std::path::PathBuf::from(rest);
            }
        }
    }
    canon
}

/// Map an absolute on-disk path under `sync_root` to the server-relative,
/// '/'-separated, leading-slash-free key the state DB stores in `files.path`
/// (the same shape [`crate::state_db::StateDb::get_file_by_path`] expects, and
/// the same the nested-enumeration sweep writes). Returns `None` if `path` is
/// not under `sync_root` or resolves to the empty (root) key.
///
/// Shared by [`EngineBridge::classify_local_path`] and
/// [`EngineBridge::resolve_parent_id_for`] so the DB lookup key is computed in
/// exactly one place.
pub fn relative_db_path(sync_root: &Path, path: &Path) -> Option<String> {
    let canonical;
    let rel = match path.strip_prefix(sync_root) {
        Ok(rel) => rel,
        Err(_) => {
            // Not a plain prefix: the root may be reached through a junction, an 8.3 name or another
            // case (LD-0116). Compare canonical forms.
            canonical = (canonical_root(sync_root), canonical_root(path));
            canonical.1.strip_prefix(&canonical.0).ok()?
        }
    };
    let mut out = String::new();
    for (i, comp) in rel.components().enumerate() {
        let part = comp.as_os_str().to_str()?;
        if i > 0 {
            out.push('/');
        }
        out.push_str(part);
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Task 2229: what [`EngineBridge::classify_local_path_verdict`] makes of a local file.
pub enum LocalPathVerdict {
    /// An upload to queue: a new file, or a change of a synced one.
    Write(FinderWriteTarget),
    /// A tracked file that needs nothing while its row and its bytes stay as they are: a folder
    /// row, a row not `Local`, bytes that are the agreed content, or a change held until its row
    /// records the agreed content or a base (task 2191). The scan may skip it until either changes.
    Settled,
    /// Nothing this pass; ask again next pass.
    Skip,
    /// As `Skip`, because something is there that could not be read now (a program has it open).
    NotRead,
}

/// Task 2271: what [`EngineBridge::row_judging_bytes_at`] found at a path.
pub(super) enum RowAtPath {
    None,
    One(FileEntry),
    /// Several rows record content this PC agreed on, and the bytes are none of them (or more than one): the ids of
    /// those rows, and how many rows share the path.
    Ambiguous {
        file_ids: Vec<String>,
        rows: usize,
    },
    /// Something is there that could not be read now.
    NotRead,
    /// Windows: several rows, and choosing would read bytes that are not wholly on this PC.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    NotWhollyOnDisk,
}

/// Open `dir` as a directory fd, refusing to follow a symlink at its final
/// component. Used only for the trusted allowed-root itself.
#[cfg(unix)]
pub(super) fn open_dir_no_follow(dir: &Path) -> std::io::Result<std::os::unix::io::OwnedFd> {
    use std::os::unix::io::FromRawFd;
    let c = path_to_cstring(dir.as_os_str())?;
    let raw = unsafe { libc::open(c.as_ptr(), libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::unix::io::OwnedFd::from_raw_fd(raw) })
}

/// Open a single child directory `component` relative to `dir_fd`, refusing to
/// follow a symlink. This is the anchored descent step: because the open is
/// relative to an already-open dir fd, a rename of `component` racing this call
/// cannot redirect it outside the subtree, and once returned the fd tracks that
/// exact inode regardless of later renames. `component` must be a single normal
/// name (callers pass `Component::Normal` only); reject the obvious escapes as
/// belt-and-braces.
#[cfg(unix)]
pub(super) fn open_dir_relative_no_follow(
    dir_fd: std::os::unix::io::RawFd,
    component: &std::ffi::OsStr,
) -> std::io::Result<std::os::unix::io::OwnedFd> {
    use std::os::unix::io::FromRawFd;
    if component.is_empty() || component == std::ffi::OsStr::new(".") || component == std::ffi::OsStr::new("..") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "unsafe path component in hydrate destination",
        ));
    }
    let c = path_to_cstring(component)?;
    let raw = unsafe {
        libc::openat(
            dir_fd,
            c.as_ptr(),
            libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::unix::io::OwnedFd::from_raw_fd(raw) })
}

/// Create/open the leaf file `leaf` relative to the anchored parent `dir_fd`
/// (O_NOFOLLOW|O_CREAT|O_WRONLY|O_TRUNC). Refuses a symlink at the leaf.
#[cfg(unix)]
pub(super) fn create_leaf_relative(
    dir_fd: std::os::unix::io::RawFd,
    leaf: &std::ffi::OsStr,
) -> std::io::Result<std::os::unix::io::OwnedFd> {
    use std::os::unix::io::FromRawFd;
    let c = path_to_cstring(leaf)?;
    let raw = unsafe {
        libc::openat(
            dir_fd,
            c.as_ptr(),
            libc::O_NOFOLLOW | libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC | libc::O_CLOEXEC,
            0o600 as libc::c_int,
        )
    };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::unix::io::OwnedFd::from_raw_fd(raw) })
}

/// Convert an `OsStr` path component to a NUL-terminated `CString` for the raw
/// `libc::open`/`openat` calls in `write_hydrated_plaintext`.
#[cfg(unix)]
pub(super) fn path_to_cstring(s: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(s.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains an interior NUL byte"))
}

/// Create (if needed) and harden the staging root: owner-only `0700`, excluded from backups,
/// a real directory this user owns, never a symlink (the App Group staging folders' hardening).
#[cfg(target_os = "macos")]
pub(super) fn prepare_private_staging_root(root: &Path) -> std::io::Result<()> {
    crate::ipc_socket::macos_ensure_private_staging_dir(root)
}

/// Test builds off macOS: the same `0700` folder (there is no backup exclusion to set).
#[cfg(all(unix, any(test, feature = "test-support"), not(target_os = "macos")))]
pub(super) fn prepare_private_staging_root(root: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(root)?;
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
}

/// Test builds on Windows: the folder only.
#[cfg(all(windows, any(test, feature = "test-support")))]
pub(super) fn prepare_private_staging_root(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root)
}

pub(super) fn verify_staging_root_writable(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    let probe = root.join(format!(".beebeeb-write-test-{}", uuid::Uuid::new_v4()));
    std::fs::write(&probe, b"")?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

/// The name at the end of `path`. A path this app keeps has only `/`, and a name may begin with a letter and a colon; a
/// text with a `\` in it comes from the system and is read as one.
pub(super) fn display_name_for_path(path: &str) -> String {
    let name = if path.contains('\\') {
        Path::new(path).file_name().and_then(|s| s.to_str())
    } else {
        path.trim_end_matches('/').rsplit('/').next()
    };
    name.filter(|name| !name.is_empty()).unwrap_or(path).to_string()
}

/// Resolve the plaintext relative path for a server file row.
///
/// This is an **E2EE** product: the `GET /api/v1/files` listing returns the
/// filename only as the encrypted `name_encrypted` blob — there is NO
/// plaintext `path`/`display_path`/`name` field on the wire (confirmed in
/// `server/.../routes/files.rs::list_files`). The desktop must therefore
/// decrypt the name itself, with the unlocked master key, before it can
/// place a placeholder or compute a hydration destination.
///
/// Decryption goes through the **shared core primitive**
/// [`beebeeb_core::encrypt::decrypt_name`] — the exact same path the CLI
/// (`repos/cli/src/crypto::decrypt_name`) and the desktop SelectiveSync page
/// ([`crate::try_decrypt_name`]) use, so every client decrypts identically.
/// The per-file key is HKDF-derived in core (`derive_file_key(master_key,
/// file_id)`); the `MasterKey` zeroizes on drop. We never log the plaintext
/// name here.
///
/// `sync_tick` lists only the vault root (`list_files(None)` is one level —
/// the server endpoint is non-recursive), so a decrypted name IS the file's
/// relative path under the sync root. When nested traversal is added, this is
/// the single place that must compose `<parent rel path>/<name>`.
///
/// Fallback order (keeps legacy/test rows that DO carry a plaintext path
/// working, and degrades safely if a blob is missing/garbled):
///   1. decrypt `name_encrypted` (the canonical zero-knowledge path)
///   2. a plaintext `path`/`display_path`/`name` field if the server ever
///      surfaces one (older rows / test fixtures)
///   3. empty string — caller skips placeholder seeding for the row
pub(super) fn resolve_relative_path(f: &serde_json::Value, file_id: &str, master_key: &[u8; 32]) -> String {
    if let Some(name_enc) = f["name_encrypted"].as_str() {
        let mk_bytes: [u8; 32] = *master_key;
        let mk = beebeeb_core::kdf::MasterKey::from_bytes(mk_bytes);
        if let Ok(name) = beebeeb_core::encrypt::decrypt_name(&mk, file_id, name_enc) {
            let name = name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
        // Decryption failed (wrong key, garbled blob, legacy envelope) —
        // fall through to any plaintext field rather than abort the sweep.
    }
    f["path"]
        .as_str()
        .or_else(|| f["display_path"].as_str())
        .or_else(|| f["name"].as_str())
        .unwrap_or("")
        .to_string()
}

/// Task 1640 (review N5): move `from` to `to`, never over an existing file (`AlreadyExists`).
/// Windows: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` (a hard link may be refused inside a
/// Cloud Files sync root). Elsewhere: a hard link, then the old name is removed.
#[cfg_attr(
    not(any(target_os = "windows", any(test, feature = "test-support"))),
    allow(dead_code)
)]
pub fn move_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let wide = |path: &Path| {
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            // A long path needs the verbatim form, as the standard library gives it to an open, with `\` as its only
            // separator (`windows_cf::follow_places`).
            if wide.get(1) == Some(&u16::from(b':')) && wide.len() >= 240 {
                for unit in &mut wide {
                    if *unit == u16::from(b'/') {
                        *unit = u16::from(b'\\');
                    }
                }
                wide.splice(0..0, r"\\?\".encode_utf16());
            }
            wide.push(0);
            wide
        };
        let (from_wide, to_wide) = (wide(from), wide(to));
        // SAFETY: both wide strings are NUL-terminated and alive for the call.
        unsafe {
            MoveFileExW(
                windows::core::PCWSTR(from_wide.as_ptr()),
                windows::core::PCWSTR(to_wide.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        }
        // An HRESULT from a Win32 error carries the code in its low 16 bits.
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::fs::hard_link(from, to)?;
        remove_after_link(from, to)
    }
}

/// The second step of a move by hard link: remove the old name `from` (`to` is its new link). Task 2407: when that
/// fails, the new link `to` is removed again and the error returned, so a failed move leaves one name, never two.
#[cfg_attr(target_os = "windows", allow(dead_code))]
pub(crate) fn remove_after_link(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    let removed = if FAIL_REMOVE_AFTER_LINK.with(std::cell::Cell::get) {
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    } else {
        std::fs::remove_file(from)
    };
    #[cfg(not(any(test, feature = "test-support")))]
    let removed = std::fs::remove_file(from);
    removed.inspect_err(|_| {
        let _ = std::fs::remove_file(to);
    })
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Tests only: the removal after a hard link fails on this thread (an immutable file, a sticky folder).
    pub static FAIL_REMOVE_AFTER_LINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `path` relative to `sync_root`, '/'-joined.
#[cfg_attr(
    not(any(target_os = "windows", any(test, feature = "test-support"))),
    allow(dead_code)
)]
pub(super) fn rel_under(sync_root: &Path, path: &Path) -> String {
    relative_db_path(sync_root, path).unwrap_or_default()
}

/// Resolve a parent's FULL relative path from the local mirror by its `file_id`
/// — the parent path a freshly-created/moved child must be prefixed with. This
/// mirrors how [`apply_snapshot`] resolves nesting (it threads each parent's
/// resolved full path into its children), so an op-driven create/move lands at
/// the SAME path a fresh snapshot would produce.
///
///   * `parent_id == None`            → the top level,
///   * parent row present locally     → the parent's stored full `path` (its
///     leading slash trimmed so it composes cleanly as a prefix),
///   * a parent this PC cannot place (a folder whose name cannot be read, or a
///     folder under one) → [`ParentPath::NotPlaced`], and nothing is asked: the
///     snapshot does not place it either,
///   * `parent_id == Some` but the parent row is NOT in the local mirror yet
///     (the create/move arrived before its parent's create op landed) →
///     [`ParentPath::Unknown`] AND a re-snapshot is requested, so the
///     authoritative snapshot places the row under its prefix on the next tick.
pub(super) fn parent_rel_path_by_id(bridge: &EngineBridge, parent_id: Option<&str>) -> Result<ParentPath, EngineError> {
    let Some(pid) = parent_id.filter(|p| !p.is_empty()) else {
        return Ok(ParentPath::At(String::new())); // root child — no prefix
    };
    match bridge.db().get_file(pid)? {
        Some(parent) if parent.path.trim_matches('/').is_empty() => Ok(ParentPath::NotPlaced),
        Some(parent) => Ok(ParentPath::At(parent.path.trim_start_matches('/').to_string())),
        None if bridge.is_not_placed(pid) => Ok(ParentPath::NotPlaced),
        None => {
            bridge.db().request_resnapshot()?;
            tracing::info!(
                parent_id = %pid,
                "sync_tick: op references a parent not in the local mirror; scheduling re-snapshot"
            );
            Ok(ParentPath::Unknown)
        }
    }
}

/// Task 2413: where an op's row goes. A row is never put at the top level because its parent's path is not known.
pub(super) enum ParentPath {
    /// Under this path ("" is the top level).
    At(String),
    /// Under a folder this PC does not place: the row is not placed either.
    NotPlaced,
    /// Under a folder this PC does not hold yet: the re-snapshot that was asked for places it.
    Unknown,
}

/// The parent path a held row keeps: the folders of its stored path, or, when it has none (its name could not be read
/// before), its parent's.
pub(super) fn kept_parent_path(bridge: &EngineBridge, held: &FileEntry) -> Result<ParentPath, EngineError> {
    if held.path.is_empty() {
        parent_rel_path_by_id(bridge, held.parent_id.as_deref())
    } else {
        Ok(ParentPath::At(existing_parent_rel_path(bridge, &held.file_id)))
    }
}

/// The PARENT relative path of an existing local row (everything before the last
/// `/` in its stored `path`), or "" when the row is unknown / at the vault root.
/// Used so an op-driven re-ingest keeps a nested row under its folder prefix
/// without needing the parent's plaintext name in the op.
pub(super) fn existing_parent_rel_path(bridge: &EngineBridge, id: &str) -> String {
    bridge
        .db()
        .get_file(id)
        .ok()
        .flatten()
        .and_then(|e| {
            let p = e.path.trim_start_matches('/');
            p.rsplit_once('/').map(|(parent, _leaf)| parent.to_string())
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod canonical_root_tests {
    use super::*;

    #[test]
    fn a_root_reached_another_way_maps_to_the_same_key() {
        let dir = std::env::temp_dir().join(format!("bb-canon-{}", std::process::id()));
        let real = dir.join("real");
        std::fs::create_dir_all(real.join("a")).unwrap();
        std::fs::write(real.join("a").join("f.txt"), b"x").unwrap();
        let via = dir.join("via");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &via).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&real, &via).or_else(|_| {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"]).arg(&via).arg(&real)
                .output().map(|_| ())
        }).unwrap();
        let file = real.join("a").join("f.txt");
        assert_eq!(relative_db_path(&real, &file).as_deref(), Some("a/f.txt"));
        assert_eq!(relative_db_path(&via, &file).as_deref(), Some("a/f.txt"));
        assert_eq!(relative_db_path(&real, &via.join("a").join("f.txt")).as_deref(), Some("a/f.txt"));
        assert_eq!(relative_db_path(&real, &dir.join("other")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod rel_under_tests {
    use super::*;

    /// Task 2199 F12: `rel_under` is `relative_db_path` with an empty string for "not under the root".
    #[test]
    fn rel_under_agrees_with_relative_db_path() {
        let root = std::path::PathBuf::from("/sync");
        for path in [root.join("a.txt"), root.join("d").join("b.md"), std::path::PathBuf::from("/other/c")] {
            assert_eq!(rel_under(&root, &path), relative_db_path(&root, &path).unwrap_or_default());
        }
        assert_eq!(rel_under(&root, &root.join("d").join("b.md")), "d/b.md");
        assert_eq!(rel_under(&root, &std::path::PathBuf::from("/other/c")), "");
    }
}

#[cfg(test)]
mod display_name_tests {
    use super::*;

    #[test]
    fn the_name_is_what_stands_after_the_last_slash() {
        for (path, name) in
            [("x: 1.txt", "x: 1.txt"), ("a/x: 1.txt", "x: 1.txt"), ("a/b/", "b"), ("a.txt", "a.txt")]
        {
            assert_eq!(display_name_for_path(path), name, "{path}");
        }
    }
}
