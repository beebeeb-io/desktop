//! Task 2413, path checks: what a server row's name and stored path may be, and the one map from a stored path onto
//! the sync folder.
//!
//! Two rules, on purpose:
//! - **Stored** ([`check_name`], [`check_path`]), the same on every system: each segment is ONE name. A name that is
//!   not is never stored as a path; its row is kept and marked as one whose name could not be read
//!   (`engine_bridge::meta_2`).
//! - **On disk** ([`has_place_on_windows`]): each segment is also a name this Windows holds as exactly one entry. A
//!   stored name that is not (`say "hi".txt` from a Mac, `Acme Inc.`) keeps its row, gets the "Windows doesn't allow
//!   this name" mark (`drive_v2::case_place`) and can be renamed in the app; nothing on disk is made, read, written or
//!   removed for it.
//!
//! A name is never rewritten: the stored path is the key the folder scan compares with the name on disk, so a
//! rewritten one would read as another file.

use std::io;
use std::path::{Component, Path, PathBuf};

use beebeeb_core::path_safety::{MAX_COMPONENT_BYTES, UnsafeName, check_component_for};

/// The most UTF-16 units one name holds on NTFS.
const MAX_WINDOWS_UNITS: usize = 255;

/// The stored rule for one name: not empty (or only invisible characters), not `.` or `..`, no `/` and no NUL. Its
/// length is not the state database's business.
pub(crate) fn check_name(name: &str) -> Result<(), UnsafeName> {
    check_any_length(name, false)
}

/// The stored rule for a path: every '/'-separated segment passes [`check_name`]. Outer `/`s are the stored form some
/// older rows have (every reader trims them).
pub(crate) fn check_path(path: &str) -> Result<(), UnsafeName> {
    path.trim_matches('/').split('/').try_for_each(check_name)
}

/// Whether every name on `rel` (a stored path) is one this Windows holds as exactly one entry reached by that name:
/// core's Windows rules, and at most 255 UTF-16 units. `drive_v2::case_place::windows_allows` is the narrower
/// question, the characters alone.
///
/// Core refuses every device name (`CON`, `aux.c`, `COM1.txt`), as Windows 10 opens a device for them. Windows 11
/// takes most of them as ordinary files, and people have such files in their folder: where this Windows does, the name
/// has its place ([`names_a_device`]).
pub fn has_place_on_windows(rel: &str) -> bool {
    rel.trim_matches('/').split('/').all(|name| {
        name.encode_utf16().count() <= MAX_WINDOWS_UNITS
            && match check_any_length(name, true) {
                Ok(()) => true,
                // Core looks for a device name last, so the name passed every other check.
                Err(refused) => refused == device_refusal() && !names_a_device(name),
            }
    })
}

/// `rel` (a stored path) as a path under `root`, or `None` when it has no place there: empty, a segment that is not one
/// name, or on Windows a name it does not hold ([`has_place_on_windows`]). The answer is `root` followed by exactly
/// one plain component per segment.
pub(crate) fn path_under(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.trim_matches('/');
    if check_path(rel).is_err() || (cfg!(target_os = "windows") && !has_place_on_windows(rel)) {
        return None;
    }
    let path = rel.split('/').fold(root.to_path_buf(), |mut path, name| {
        path.push(name);
        path
    });
    let below = path.strip_prefix(root).ok()?;
    let plain = below.components().all(|part| matches!(part, Component::Normal(_)));
    (plain && below.components().count() == rel.split('/').count()).then_some(path)
}

/// Whether a folder on the way from `root` (trusted, not looked at) down to `path`, or `path` itself, is a link: a
/// symlink, and on Windows also a junction. A Cloud Files placeholder is none (std reads the reparse tag). The walk
/// ends at the first entry that is not there. `Err`: an entry could not be looked at, or `path` is not a path of plain
/// names below `root`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn link_below(root: &Path, path: &Path) -> io::Result<bool> {
    let not_below = || io::Error::new(io::ErrorKind::InvalidInput, "the path is not below its base");
    let mut at = root.to_path_buf();
    for part in path.strip_prefix(root).map_err(|_| not_below())?.components() {
        let Component::Normal(name) = part else {
            return Err(not_below());
        };
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            Ok(entry) if entry.file_type().is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Core's check of one name without its limit of 255 BYTES: Windows and macOS hold 255 UTF-16 units, so 100 CJK
/// characters (300 bytes) are an ordinary name there. Core refuses a name on that limit only once its earlier checks
/// passed; the later ones are [`check_past_core_length`].
fn check_any_length(name: &str, windows: bool) -> Result<(), UnsafeName> {
    match check_component_for(name, false, windows) {
        Err(refused) if name.len() > MAX_COMPONENT_BYTES && refused == length_refusal() => {
            check_past_core_length(name, windows)
        }
        other => other,
    }
}

/// What core answers for a name whose only fault is its length.
fn length_refusal() -> UnsafeName {
    check_component_for(&"a".repeat(MAX_COMPONENT_BYTES + 1), false, false)
        .expect_err("core refuses a name over its byte limit")
}

/// What core answers for a device name.
fn device_refusal() -> UnsafeName {
    check_component_for("CON", false, true).expect_err("core refuses a device name")
}

/// Core's checks after its byte limit, in its order (`check_component_for`), for a name core refused on length alone.
fn check_past_core_length(name: &str, windows: bool) -> Result<(), UnsafeName> {
    if name.contains('\0') {
        return Err(UnsafeName("contains a NUL byte"));
    }
    if name.contains('/') || (windows && name.contains('\\')) {
        return Err(UnsafeName("contains a path separator"));
    }
    if !windows {
        return Ok(());
    }
    let refused = |c: char| {
        c.is_control()
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*')
    };
    if name.chars().any(refused) {
        return Err(UnsafeName("contains a character Windows does not allow"));
    }
    if name.ends_with(['.', ' ']) {
        return Err(UnsafeName("ends with a dot or space (Windows strips it)"));
    }
    // Core reads the device name from the stem (before the first '.', trailing spaces trimmed).
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    if stem.len() <= MAX_COMPONENT_BYTES && check_component_for(stem, false, true) == Err(device_refusal()) {
        return Err(device_refusal());
    }
    Ok(())
}

/// Whether this Windows opens a device, not a file, for `name` in a folder. Asked of Windows itself (no disk is read):
/// it leaves the path of an ordinary file as it is, and turns a device's into `\\.\NUL`. Elsewhere: always.
fn names_a_device(name: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        let path = Path::new(r"C:\").join(name);
        !std::path::absolute(&path).is_ok_and(|full| full.as_os_str() == path.as_os_str())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = name;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (name, the stored rule takes it, Windows has a place for it)
    const NAMES: &[(&str, bool, bool)] = &[
        ("report.pdf", true, true),
        (" leading space.txt", true, true),
        ("élan.txt", true, true),
        ("", false, false),
        (".", false, false),
        ("..", false, false),
        ("a\0b", false, false),
        ("a\\b", true, false),
        ("..\\outside.txt", true, false),
        ("C:x", true, false),
        ("a:b", true, false),
        ("trailing.", true, false),
        ("trailing ", true, false),
        ("star*", true, false),
        ("bell\u{7}", true, false),
        ("nul", true, false),
    ];

    #[test]
    fn task_2413_each_name_class_meets_both_rules() {
        for (name, stored, windows) in NAMES {
            assert_eq!(check_name(name).is_ok(), *stored, "{name:?} stored");
            assert_eq!(has_place_on_windows(name), *windows, "{name:?} on Windows");
        }
        for name in ["a/b", "/a", "a/", "../../x"] {
            assert!(check_name(name).is_err(), "{name:?} is not one name");
        }
        for path in ["../up/a.txt", "docs/../../a.txt", "docs//x/a.txt", ""] {
            assert!(check_path(path).is_err(), "{path:?}");
            assert_eq!(path_under(Path::new("root"), path), None, "{path:?}");
        }
        assert!(check_path("/docs/a.txt").is_ok(), "an older row's leading slash");
        assert_eq!(
            path_under(Path::new("root"), "/docs/a.txt"),
            Some(Path::new("root").join("docs").join("a.txt"))
        );
    }

    /// Core's 255-byte limit is not Windows': a long CJK name has its place there, and every other rule still applies.
    #[test]
    fn task_2413_a_long_name_meets_every_other_rule() {
        let han = |n: usize| "漢".repeat(n);
        assert!(has_place_on_windows(&han(255)));
        assert!(!has_place_on_windows(&han(256)));
        assert!(check_name(&han(256)).is_ok());
        for name in [format!("{}:x", han(100)), format!("{}.", han(100)), format!("nul  .{}", han(100))] {
            assert!(check_name(&name).is_ok(), "{name}");
            assert!(!has_place_on_windows(&name) || !names_a_device(&name), "{name}");
        }
        assert!(check_name(&format!("{}/x", han(100))).is_err());
    }
}
