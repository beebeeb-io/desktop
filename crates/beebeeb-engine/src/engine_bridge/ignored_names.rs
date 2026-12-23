//! `ignored_names` — the names that are never sent, and the names an app gives a file it has not finished.
//!
//! Owns: which names the engine leaves alone (a create, the scan, the watcher, a copy from this computer), and which
//! names the queue waits for ([`wait_for_an_unfinished_file`]).
//! Must not: say anything about an item the account already has: a rename to one of these names, or an edit under one,
//! is the person's and is sent (`finder_edit.rs`, `finder_move.rs`).
//!
//! On a Mac an ignored item is excluded from sync: the system keeps it on disk. The list there holds only what the
//! system, Office and LibreOffice make for themselves, by exact name, so a file is never left out for how its name
//! ends or because of a space around it. Windows and Linux also leave out every unfinished name: there the file simply
//! stays in the folder.

use super::*;

/// Whether the rules of a Mac apply.
const ON_A_MAC: bool = cfg!(target_os = "macos");

/// OS bookkeeping files (Windows `desktop.ini`/`Thumbs.db`, macOS `.DS_Store`, Office `~$` locks): never
/// uploaded, never listed in Files. Rows already on the server are only hidden, not deleted.
pub fn is_system_file_name(name: &str) -> bool {
    system_file_name(name, ON_A_MAC)
}

/// A name that is never sent.
pub fn is_ignored_finder_name(name: &str) -> bool {
    ignored_name(name, ON_A_MAC)
}

/// The name of a file an app is still writing, or keeps beside another one: a browser's download, an editor's swap,
/// save or backup file.
fn is_unfinished_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with('~')
        || [".tmp", ".temp", ".swp", ".swo", ".part", ".crdownload"]
            .iter()
            .any(|ending| lower.ends_with(ending))
}

/// On a Mac the system hands a file over while an app is still writing it, whole each time: a save under an unfinished
/// name waits in the queue until the file rests or gets another name (`state_db/settling.rs`). Elsewhere such a name is
/// not sent at all.
pub(super) fn wait_for_an_unfinished_file(name: &str, payload: &mut serde_json::Value) {
    if ON_A_MAC && is_unfinished_name(name) {
        crate::state_db::settling::mark(payload, now_secs());
    }
}

/// `name` as the rules read it: on a Mac exactly as it is, since a space around a name is part of it.
fn read_as(name: &str, mac: bool) -> &str {
    if mac { name } else { name.trim() }
}

fn system_file_name(name: &str, mac: bool) -> bool {
    let name = read_as(name, mac);
    let lower = name.to_ascii_lowercase();
    lower == "desktop.ini" || lower == "thumbs.db" || lower == ".ds_store" || name.starts_with("~$")
}

fn ignored_name(name: &str, mac: bool) -> bool {
    let read = read_as(name, mac);
    read.is_empty()
        || system_file_name(read, mac)
        || matches!(
            read,
            ".DocumentRevisions-V100" | ".Spotlight-V100" | ".TemporaryItems" | ".Trashes" | "TemporaryItems"
        )
        || read.starts_with("._")
        // LibreOffice/OpenOffice lock file: `.~lock.<name>#`
        || (read.starts_with(".~lock.") && read.ends_with('#'))
        || is_engine_partial_name(read)
        || if mac {
            // The file that holds a folder's own icon.
            read == "Icon\r"
        } else {
            is_unfinished_name(read)
        }
}

/// A file the engine itself is writing, by the exact names it makes: `.beebeeb-new-{pid}-{n}-{attempt}.part`
/// (`file_ops/create_file.rs`), `.{name}.{uuid}.part` (`write_hydrated_from_reader`) and `.{name}.{uuid}.tmp`
/// (`copy_to_temp`).
fn is_engine_partial_name(name: &str) -> bool {
    let Some(name) = name.strip_prefix('.') else {
        return false;
    };
    if let Some(numbers) = name
        .strip_prefix("beebeeb-new-")
        .and_then(|rest| rest.strip_suffix(".part"))
    {
        let mut parts = 0;
        return numbers.split('-').all(|part| {
            parts += 1;
            !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
        }) && parts == 3;
    }
    name.strip_suffix(".part")
        .or_else(|| name.strip_suffix(".tmp"))
        .and_then(|stem| stem.rsplit_once('.'))
        .is_some_and(|(_, id)| is_canonical_item_id(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNFINISHED: [&str; 9] = [
        "notes.temp",
        "budget.tmp",
        "letter.txt~",
        ".report.swp",
        ".report.swo",
        "song.part",
        "video.crdownload",
        "VIDEO.CRDOWNLOAD",
        "~",
    ];

    #[test]
    fn what_a_system_or_an_office_app_makes_for_itself_is_ignored_everywhere() {
        for name in [
            ".DS_Store",
            "desktop.ini",
            "Desktop.INI",
            "Thumbs.db",
            "._report.pdf",
            "~$budget.xlsx",
            ".~lock.report.odt#",
            ".~lock.a b.docx#",
            ".DocumentRevisions-V100",
            ".Spotlight-V100",
            ".TemporaryItems",
            ".Trashes",
            "TemporaryItems",
            "",
        ] {
            assert!(ignored_name(name, true), "{name:?} on a Mac");
            assert!(ignored_name(name, false), "{name:?} elsewhere");
        }
        for name in ["report.pdf", ".env.sample", "report.odt", ".~lock.notes", "template", "part"] {
            assert!(!ignored_name(name, true), "{name:?} on a Mac");
            assert!(!ignored_name(name, false), "{name:?} elsewhere");
        }
    }

    #[test]
    fn a_name_that_only_looks_unfinished_is_an_ordinary_one_on_a_mac() {
        for name in UNFINISHED {
            assert!(is_unfinished_name(name), "{name:?}");
            assert!(!ignored_name(name, true), "{name:?} on a Mac");
            assert!(ignored_name(name, false), "{name:?} elsewhere, as before");
        }
    }

    /// A space, or any other white space, around a name is part of it on a Mac, and never hides a file.
    #[test]
    fn an_odd_name_is_an_ordinary_one_on_a_mac() {
        for name in [" ", "\r", " .DS_Store", "~ $a.docx", " ~$a.docx", " ._a", ".Trashes ", "Icon", "Icon\r "] {
            assert!(!ignored_name(name, true), "{name:?}");
        }
        assert!(ignored_name("Icon\r", true), "a folder's own icon");
        assert!(ignored_name(" .DS_Store ", false), "elsewhere as before");
    }

    #[test]
    fn a_file_the_engine_is_writing_is_ignored_by_its_exact_name() {
        for name in [
            ".beebeeb-new-4120-0-3.part",
            ".report.pdf.9f8e7d6c-1234-4abc-9def-0123456789ab.part",
            ".report.9f8e7d6c-1234-4abc-9def-0123456789ab.tmp",
        ] {
            assert!(ignored_name(name, true), "{name:?} on a Mac");
            assert!(ignored_name(name, false), "{name:?} elsewhere");
        }
        for name in [
            ".beebeeb-new-notes.part",
            ".beebeeb-new-1-2.part",
            ".beebeeb-new-1-2-3-4.part",
            "beebeeb-new-1-2-3.part",
            ".report.pdf.part",
            "report.9f8e7d6c-1234-4abc-9def-0123456789ab.part",
        ] {
            assert!(!ignored_name(name, true), "{name:?} is a person's");
        }
    }
}
