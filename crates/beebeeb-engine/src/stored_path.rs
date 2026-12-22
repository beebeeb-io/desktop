//! Task 2413, path checks: what a server row's name and stored path may be, and the one map from a stored path onto
//! the sync folder.
//!
//! Two rules, on purpose:
//! - **Stored** ([`is_one_name`], [`is_a_path`]), the same on every system: each segment is ONE name. A name that is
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

use beebeeb_core::path_safety::check_component_for;

use crate::drive_v2::case_place::windows_allows;

/// The most UTF-16 units one name holds on NTFS.
const MAX_WINDOWS_UNITS: usize = 255;

/// The stored rule for one name: not empty, not `.` or `..`, no `/` and no NUL. Nothing else about it is the state
/// database's business: a folder whose name shows as nothing is still one folder.
pub(crate) fn is_one_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\0'])
}

/// The stored rule for a path: every '/'-separated segment passes [`is_one_name`]. Outer `/`s are the stored form some
/// older rows have (every reader trims them).
pub(crate) fn is_a_path(path: &str) -> bool {
    path.trim_matches('/').split('/').all(is_one_name)
}

/// Whether every name on `rel` (a stored path) is one this Windows holds as exactly one entry reached by that name: the
/// characters it allows ([`windows_allows`]), no dot or space at the end (it strips them), at most 255 UTF-16 units and
/// no device name. Only what Windows itself refuses counts: core's rule for names on every system also refuses
/// characters people have in their folder (a text direction mark in an exported chat's name).
///
/// Core refuses every device name (`CON`, `aux.c`, `COM1.txt`), as Windows 10 opens a device for them. Windows 11
/// takes most of them as ordinary files, and people have such files in their folder: where this Windows does, the name
/// has its place ([`names_a_device`]).
pub fn has_place_on_windows(rel: &str) -> bool {
    rel.trim_matches('/').split('/').all(|name| {
        is_one_name(name)
            && windows_allows(name)
            && !name.ends_with(['.', ' '])
            && name.encode_utf16().count() <= MAX_WINDOWS_UNITS
            && !(may_name_a_device(name) && names_a_device(name))
    })
}

/// `rel` (a stored path) as a path under `root`, or `None` when it has no place there: empty, a segment that is not one
/// name, or on Windows a name it does not hold ([`has_place_on_windows`]). The answer is `root` followed by exactly
/// one plain component per segment.
pub(crate) fn path_under(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.trim_matches('/');
    if !is_a_path(rel) || (cfg!(target_os = "windows") && !has_place_on_windows(rel)) {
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

/// Whether `name` is spelled like a device's, by core's list. A device is read from the stem: what is before the first
/// '.', without its trailing spaces.
fn may_name_a_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    // Core's answer for a device name, told apart from its other refusals.
    !stem.is_empty() && check_component_for(stem, false, true) == check_component_for("CON", false, true)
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
        ("chat with \u{202a}+31 6\u{202c}.txt", true, true),
        ("next\u{85}line.txt", true, true),
        ("quote\u{92}s.txt", true, true),
        ("\u{3164}", true, true),
        ("nul", true, false),
    ];

    #[test]
    fn task_2413_each_name_class_meets_both_rules() {
        for (name, stored, windows) in NAMES {
            assert_eq!(is_one_name(name), *stored, "{name:?} stored");
            assert_eq!(has_place_on_windows(name), *windows, "{name:?} on Windows");
        }
        for name in ["a/b", "/a", "a/", "../../x"] {
            assert!(!is_one_name(name), "{name:?} is not one name");
        }
        for path in ["../up/a.txt", "docs/../../a.txt", "docs//x/a.txt", ""] {
            assert!(!is_a_path(path), "{path:?}");
            assert_eq!(path_under(Path::new("root"), path), None, "{path:?}");
        }
        assert!(is_a_path("/docs/a.txt"), "an older row's leading slash");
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
        assert!(is_one_name(&han(256)));
        for name in [format!("{}:x", han(100)), format!("{}.", han(100)), format!("nul  .{}", han(100))] {
            assert!(is_one_name(&name), "{name}");
            assert!(!has_place_on_windows(&name) || !names_a_device(&name), "{name}");
        }
        assert!(!is_one_name(&format!("{}/x", han(100))));
    }
}
