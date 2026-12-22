//! The made-up library: a `state.db` of N items as a finished first list and an idle engine leave it, and the few
//! files of it that are on this PC. The schema is the engine's own ([`StateDb::open`]); the rows go in as one
//! transaction (the engine's row writer keeps a change log and is far too slow for 341,000 rows).
//!
//! Every name is built from a fixed list of words and a number. The same size always gives the same library.
//!
//! What a row must hold so that no pass has work for it:
//! - `path` has no leading slash, as the engine writes it; an owner's row has one record in `owned_key_records` (the
//!   first list stores one for EVERY item, and each tick reads them all, so a library without them looks too cheap);
//! - `fetched_min_version` is what each system leaves: on Windows 0 (the placeholder was made empty), elsewhere the
//!   default -1 on a file that was never fetched;
//! - the listing's own fields (version id, type, permissions, thumbnail) are filled: they are read back in every row;
//! - a file on this PC carries the SHA-256 of what is on disk, at the version the server has.

use std::path::Path;

use beebeeb_core::kdf::MasterKey;
use beebeeb_engine::engine_bridge::sha256_hex;
use beebeeb_engine::owner_keys::OwnedKeyRecord;
use beebeeb_engine::state_db::{PERMISSION_READ, PERMISSION_SHARE, PERMISSION_WRITE, StateDb};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

/// How many of a library's items are what.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub folders: usize,
    pub files: usize,
    /// Files whose bytes are on this PC (a subset of `files`).
    pub local: usize,
    /// Files with a name Windows refuses (a subset of `files`, none of them local).
    pub refused: usize,
}

impl Shape {
    /// The shape of the largest real account, scaled: 26,000 folders in 341,000 items, 1 file in 100 on this PC, and
    /// 38 names Windows refuses.
    pub fn of(items: usize, with_refused: bool) -> Self {
        let folders = (items * 26 / 341).max(10);
        let files = items - folders;
        Self {
            folders,
            files,
            local: files / 100,
            refused: if with_refused { (items / 8_970).max(4) } else { 0 },
        }
    }
}

/// The longest path below the sync folder, in characters, so no place is over Windows' old limit of 260.
const LONGEST_PATH: usize = 170;
const DEEPEST: usize = 9;
const TOP_FOLDERS: usize = 40;
/// 2026-01-01, in Unix seconds: the oldest change in the library.
const FIRST_DAY: i64 = 1_767_225_600;

const WORDS: [&str; 20] = [
    "Annual report",
    "Café receipts",
    "Überweisung",
    "São Paulo trip",
    "Ærø summer",
    "invoice",
    "budget",
    "draft",
    "Kraków plan",
    "meeting",
    "taxes",
    "contract",
    "scan",
    "notes",
    "résumé",
    "Zürich",
    "holiday",
    "design",
    "minutes",
    "recording",
];
const EXTENSIONS: [&str; 10] = ["jpg", "jpg", "jpg", "heic", "pdf", "docx", "txt", "xlsx", "mp4", "zip"];
/// One each of the characters Windows allows in no name (a Mac and the web allow them).
const REFUSED: [&str; 6] = ["say \"hi\"", "ratio 4:3", "what?", "a|b", "a<b>c", "star*"];

struct Folder {
    id: String,
    path: String,
    depth: usize,
}

/// A stable pseudo-random number for item `n` of stream `salt` (splitmix64).
fn mix(salt: u64, n: usize) -> u64 {
    let mut z = (n as u64)
        .wrapping_add(salt.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A random-looking UUID (version 4), as the server gives out: neighbours in a folder are not neighbours by id.
fn id(salt: u64, n: usize) -> String {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&mix(salt, n).to_le_bytes());
    bytes[8..].copy_from_slice(&mix(salt + 1, n).to_le_bytes());
    uuid::Builder::from_random_bytes(bytes).into_uuid().to_string()
}

fn words(salt: u64, n: usize) -> (&'static str, &'static str) {
    let r = mix(salt, n);
    (WORDS[(r % 20) as usize], WORDS[((r >> 8) % 20) as usize])
}

fn below(parent: Option<&Folder>, name: &str) -> String {
    parent.map_or_else(|| name.to_string(), |p| format!("{}/{name}", p.path))
}

/// The name of folder or file `n`; every 40th is long when it fits below `parent`.
fn name(salt: u64, n: usize, parent: Option<&Folder>, extension: Option<&str>) -> String {
    let (a, b) = words(salt, n);
    let end = extension.map(|e| format!(".{e}")).unwrap_or_default();
    let long = format!("{a} and {b}, the long version with every page of the scanned original kept {n}{end}");
    if n % 40 == 39 && below(parent, &long).chars().count() <= LONGEST_PATH {
        return long;
    }
    format!("{a} {n}{end}")
}

fn folders(count: usize) -> Vec<(Folder, Option<usize>)> {
    let mut made: Vec<(Folder, Option<usize>)> = Vec::with_capacity(count);
    for n in 0..count {
        // Any earlier folder may hold this one, unless it is too deep or its path leaves no room for names.
        let parent = (0..8)
            .filter(|_| n >= TOP_FOLDERS)
            .map(|attempt| (mix(10 + attempt, n) % n as u64) as usize)
            .find(|&p| made[p].0.depth < DEEPEST && made[p].0.path.chars().count() < LONGEST_PATH - 60);
        let above = parent.map(|p| &made[p].0);
        let path = below(above, &name(1, n, above, None));
        let depth = above.map_or(1, |p| p.depth + 1);
        made.push((
            Folder {
                id: id(100, n),
                path,
                depth,
            },
            parent,
        ));
    }
    made
}

/// The folder file `n` is in: 1 in 60 in the one big folder, 1 in 50 at the top, the rest uneven over all folders.
fn parent_of(n: usize, folders: usize) -> Option<usize> {
    if n % 60 == 7 {
        return Some(0);
    }
    if n % 50 == 3 {
        return None;
    }
    let at = (mix(2, n) >> 11) as f64 / (1u64 << 53) as f64;
    Some(((at * at * folders as f64) as usize).min(folders - 1))
}

/// The type a listing gives a file with this extension, and whether it has a thumbnail.
fn content_type(extension: &str) -> (&'static str, bool) {
    match extension {
        "jpg" => ("image/jpeg", true),
        "heic" => ("image/heic", true),
        "mp4" => ("video/mp4", true),
        "pdf" => ("application/pdf", false),
        "txt" => ("text/plain", false),
        "zip" => ("application/zip", false),
        "docx" => (
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            false,
        ),
        _ => (
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            false,
        ),
    }
}

/// Made-up contents of a local file: 1 to 8 KB, different for every file.
fn contents(n: usize) -> Vec<u8> {
    let words = 128 + (mix(3, n) % 900) as usize;
    (0..words).flat_map(|w| mix(4 + n as u64, w).to_le_bytes()).collect()
}

/// Writes the library: `state_db` (which must not exist yet) and the local files below `sync_root`.
pub fn write(state_db: &Path, sync_root: &Path, shape: &Shape) -> Result<(), Box<dyn std::error::Error>> {
    if state_db.exists() {
        return Err("there is a state.db already; give a folder that does not exist".into());
    }
    std::fs::create_dir_all(state_db.parent().ok_or("state.db has no folder")?)?;
    std::fs::create_dir_all(sync_root)?;
    let db = StateDb::open(state_db)?;
    // The fake's change log ends at 0 too: nothing is new, and no list is owed.
    db.set_sync_cursor(0)?;
    drop(db);

    let mut conn = Connection::open(state_db)?;
    let tx = conn.transaction()?;
    {
        // The names in the key records are encrypted for real (their size counts), with a key of no account.
        let key = MasterKey::from_bytes([7; 32]);
        let mut row = tx.prepare(
            "INSERT INTO files (file_id, path, status, size_bytes, modified_at, remote_updated_at, parent_id, item_kind,
                                current_version, local_base_version, local_hash, fetched_min_version, cache_path,
                                cache_bytes, server_created_at, last_sync_at, permission_bits,
                                current_object_version_id, minted_object_version_id, content_type, has_thumbnail,
                                has_thumbnail_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, 1, ?8, ?9, ?10, ?11, ?12, ?5, ?5, ?13, ?14, ?15, ?16, ?17,
                     IIF(?17 IS NULL, NULL, 1))",
        )?;
        let mut record = tx.prepare("INSERT INTO owned_key_records (file_id, record) VALUES (?1, ?2)")?;
        let mut key_record = |id: &str, name: &str| -> Result<(), Box<dyn std::error::Error>> {
            #[allow(deprecated)] // what an owner's own names are stored as
            let name_encrypted = beebeeb_core::encrypt::encrypt_name(&key, id, name, None)?;
            let stored = OwnedKeyRecord {
                file_id: id.into(),
                name_encrypted,
                ..Default::default()
            };
            record.execute(params![id, serde_json::to_string(&stored)?])?;
            Ok(())
        };
        let none = None::<String>;
        // An owner's rights on every row: read, write, share.
        let rights = PERMISSION_READ | PERMISSION_WRITE | PERMISSION_SHARE;
        let never_fetched = if cfg!(windows) { 0 } else { -1 };

        let folders = folders(shape.folders);
        for (n, (folder, parent)) in folders.iter().enumerate() {
            let parent = parent.map(|p| &folders[p].0.id);
            let at = FIRST_DAY + (mix(5, n) % 30_000_000) as i64;
            row.execute(params![
                folder.id,
                folder.path,
                "cloud_only",
                0,
                at,
                parent,
                "folder",
                0,
                none,
                never_fetched,
                none,
                0,
                rights,
                none,
                none,
                none,
                None::<bool>
            ])?;
            key_record(&folder.id, folder.path.rsplit('/').next().unwrap_or_default())?;
        }
        for n in 0..shape.files {
            let (id, at) = (id(200, n), FIRST_DAY + (mix(6, n) % 30_000_000) as i64);
            let is_local = n < shape.local;
            let is_refused = !is_local && n < shape.local + shape.refused;
            // A refused name stays below a folder: at the top "a:b" reads as a drive letter.
            let parent = parent_of(n, folders.len())
                .or(is_refused.then_some(1))
                .map(|p| &folders[p].0);
            let extension = EXTENSIONS[(mix(8, n) % 10) as usize];
            let name = if is_refused {
                format!("{} {n}.txt", REFUSED[n % REFUSED.len()])
            } else {
                name(7, n, parent, Some(extension))
            };
            let path = below(parent, &name);
            let parent_id = parent.map(|p| &p.id);
            let version = self::id(300, n);
            let (kind, thumbnail) = content_type(if is_refused { "txt" } else { extension });
            if is_local {
                let bytes = contents(n);
                let place = path
                    .split('/')
                    .fold(sync_root.to_path_buf(), |dir, part| dir.join(part));
                std::fs::create_dir_all(place.parent().ok_or("a file has a folder")?)?;
                std::fs::write(&place, &bytes)?;
                let (size, hash) = (bytes.len() as i64, sha256_hex(&bytes));
                let cache = place.to_string_lossy();
                row.execute(params![
                    id, path, "local", size, at, parent_id, "file", 1, hash, 0, cache, size, rights, version, version,
                    kind, thumbnail
                ])?;
            } else {
                let size = (mix(9, n) % 6_000_000) as i64 + 1;
                row.execute(params![
                    id,
                    path,
                    "cloud_only",
                    size,
                    at,
                    parent_id,
                    "file",
                    0,
                    none,
                    never_fetched,
                    none,
                    0,
                    rights,
                    version,
                    none,
                    kind,
                    thumbnail
                ])?;
            }
            key_record(&id, &name)?;
        }
    }
    // A trigger only Windows and the tests have asked for a check of every row of unknown content.
    tx.execute("DELETE FROM unknown_checks", [])?;
    tx.commit()?;
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

/// What must read the same before and after an idle run. Counts only.
#[derive(Debug, PartialEq, Eq)]
pub struct Counts {
    pub items: i64,
    pub folders: i64,
    pub local: i64,
    pub cloud_only: i64,
    pub key_records: i64,
    pub queued: i64,
    pub unknown: i64,
    /// Over every row's id, place, status and versions: a rename or an exchange of two rows shows too.
    pub rows_hash: String,
}

pub fn counts(state_db: &Path) -> rusqlite::Result<Counts> {
    let conn = Connection::open_with_flags(state_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let one = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0));
    let mut hash = Sha256::new();
    let mut rows = conn.prepare(
        "SELECT file_id || '|' || path || '|' || status || '|' || current_version || '|' || local_base_version
         FROM files ORDER BY file_id",
    )?;
    for row in rows.query_map([], |row| row.get::<_, String>(0))? {
        hash.update(row?.as_bytes());
        hash.update([0]);
    }
    Ok(Counts {
        rows_hash: hash.finalize()[..6].iter().map(|byte| format!("{byte:02x}")).collect(),
        items: one("SELECT COUNT(*) FROM files")?,
        folders: one("SELECT COUNT(*) FROM files WHERE item_kind = 'folder'")?,
        local: one("SELECT COUNT(*) FROM files WHERE status = 'local'")?,
        cloud_only: one("SELECT COUNT(*) FROM files WHERE status = 'cloud_only'")?,
        key_records: one("SELECT COUNT(*) FROM owned_key_records")?,
        queued: one("SELECT COUNT(*) FROM operation_queue")?,
        unknown: one("SELECT COUNT(*) FROM unknown_checks")?,
    })
}

/// The depth and the length of the longest path, and the most files in one folder: the shape as it was written.
pub fn describe(state_db: &Path) -> rusqlite::Result<String> {
    let conn = Connection::open_with_flags(state_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let one = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0));
    Ok(format!(
        "deepest={} longest_path={} biggest_folder={} refused_names={} repeated_paths={} state_db_mb={}",
        one("SELECT MAX(LENGTH(path) - LENGTH(REPLACE(path, '/', ''))) + 1 FROM files")?,
        one("SELECT MAX(LENGTH(path)) FROM files")?,
        one("SELECT MAX(n) FROM (SELECT COUNT(*) AS n FROM files WHERE parent_id IS NOT NULL GROUP BY parent_id)")?,
        one("SELECT COUNT(*) FROM files WHERE path GLOB '*[<>:\"|?*]*'")?,
        one("SELECT COUNT(*) - COUNT(DISTINCT LOWER(path)) FROM files")?,
        one("SELECT page_count * page_size / 1048576 FROM pragma_page_count(), pragma_page_size()")?,
    ))
}
