//! The copies Open makes for other apps (`fetch_for_open`: `<temp>/beebeeb-open/<item>/<time>/<name>`, read-only) go
//! after [`KEPT`]. Only a copy that is still exactly as Open left it goes: anything somebody may have saved there
//! stays. Never logs a path or a name.

use super::OPEN_COPIES;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a copy stays.
const KEPT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A copy changed later than this after it was asked for is somebody's work.
const WRITTEN_WITHIN: Duration = Duration::from_secs(60 * 60);
/// The first look waits until the app's start is over.
const FIRST_LOOK: Duration = Duration::from_secs(60);
const BETWEEN_LOOKS: Duration = Duration::from_secs(24 * 60 * 60);

/// Looks for old copies a minute after the app's start and then once a day, on a thread of its own.
pub(super) fn start() {
    let started = std::thread::Builder::new().name("bb-open-copies".into()).spawn(|| {
        std::thread::sleep(FIRST_LOOK);
        loop {
            let removed = remove_old(&std::env::temp_dir(), SystemTime::now());
            if removed > 0 {
                tracing::info!(removed, "files: removed old copies made for other apps");
            }
            std::thread::sleep(BETWEEN_LOOKS);
        }
    });
    if started.is_err() {
        tracing::warn!("files: could not start removing old copies");
    }
}

/// Removes the copies below `temp` that are [`KEPT`] old at `now`, with the folders they leave empty. Answers how
/// many copies went. One that can't go now (open in a program) stays as it was, for the next look.
pub(super) fn remove_old(temp: &Path, now: SystemTime) -> usize {
    let root = temp.join(OPEN_COPIES);
    if !is_plain_folder(&root) {
        return 0;
    }
    let mut removed = 0;
    for (item_name, item) in entries(&root) {
        if !is_uuid(&item_name) || !is_plain_folder(&item) {
            continue;
        }
        let mut went = 0;
        for (time_name, folder) in entries(&item) {
            let Some(made) = made_at(&time_name) else { continue };
            // A time in the future has no age: it stays.
            let old = now.duration_since(made).is_ok_and(|age| age >= KEPT);
            if old && is_plain_folder(&folder) && remove_copy(&folder, made) {
                went += 1;
                let _ = std::fs::remove_dir(&folder);
            }
        }
        if went > 0 {
            // Only goes when it is empty.
            let _ = std::fs::remove_dir(&item);
        }
        removed += went;
    }
    removed
}

/// Removes the one untouched copy in `folder`. `false`: there is something else there, or it could not go.
fn remove_copy(folder: &Path, made: SystemTime) -> bool {
    let Some(copy) = only_entry(folder) else { return false };
    let Ok(meta) = std::fs::symlink_metadata(&copy) else { return false };
    let untouched = meta.is_file()
        && !is_reparse_point(&meta)
        && meta.permissions().readonly()
        && made
            .checked_add(WRITTEN_WITHIN)
            .is_some_and(|latest| meta.modified().is_ok_and(|changed| changed <= latest));
    if !untouched {
        return false;
    }
    let read_only = meta.permissions();
    let mut writable = read_only.clone();
    // Windows removes no read-only file; this one goes in the next step or gets its read-only back.
    #[allow(clippy::permissions_set_readonly_false)]
    writable.set_readonly(false);
    if std::fs::set_permissions(&copy, writable).is_err() {
        return false;
    }
    if std::fs::remove_file(&copy).is_err() {
        let _ = std::fs::set_permissions(&copy, read_only);
        return false;
    }
    true
}

/// The names (those that are text) and paths in `folder`; none when it can't be read.
fn entries(folder: &Path) -> Vec<(String, PathBuf)> {
    let Ok(read) = std::fs::read_dir(folder) else { return Vec::new() };
    read.flatten()
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect()
}

/// The path of the entry in `folder` when it is the only one, whatever it is.
fn only_entry(folder: &Path) -> Option<PathBuf> {
    let mut read = std::fs::read_dir(folder).ok()?;
    let first = read.next()?.ok()?;
    read.next().is_none().then(|| first.path())
}

/// The moment a `<time>` folder's name stands for: milliseconds since 1970, in base 16.
fn made_at(name: &str) -> Option<SystemTime> {
    // `from_str_radix` takes a leading `+` as well.
    if !name.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let since = u64::from_str_radix(name, 16).ok()?;
    UNIX_EPOCH.checked_add(Duration::from_millis(since))
}

fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A folder itself, not a link or a junction to one.
fn is_plain_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_reparse_point(&meta))
}

#[cfg(target_os = "windows")]
fn is_reparse_point(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(target_os = "windows"))]
fn is_reparse_point(_meta: &Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITEM: &str = "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
    const HOUR: Duration = Duration::from_secs(60 * 60);
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn time_name(made: SystemTime) -> String {
        format!("{:x}", made.duration_since(UNIX_EPOCH).unwrap().as_millis())
    }

    fn write(folder: &Path, name: &str, read_only: bool) -> PathBuf {
        std::fs::create_dir_all(folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, b"copy").unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        if read_only {
            permissions.set_readonly(true);
            std::fs::set_permissions(&path, permissions).unwrap();
        }
        path
    }

    /// A read-only copy in `<temp>/beebeeb-open/<item>/<time>/`, written now.
    fn copy(temp: &Path, item: &str, time: &str) -> PathBuf {
        write(&temp.join(OPEN_COPIES).join(item).join(time), "report.txt", true)
    }

    #[test]
    fn a_copy_of_eight_days_goes_with_its_empty_folders() {
        let temp = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        copy(temp.path(), ITEM, &time_name(made));
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 1);
        assert!(!temp.path().join(OPEN_COPIES).join(ITEM).exists());
        assert!(temp.path().join(OPEN_COPIES).exists());
    }

    #[test]
    fn a_copy_of_six_days_stays() {
        let temp = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        let kept = copy(temp.path(), ITEM, &time_name(made));
        assert_eq!(remove_old(temp.path(), made + 6 * DAY), 0);
        assert!(kept.exists());
    }

    #[test]
    fn an_old_copy_goes_and_a_newer_one_of_the_same_item_stays() {
        let temp = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        let old = copy(temp.path(), ITEM, &time_name(made));
        let newer = copy(temp.path(), ITEM, &time_name(made + 5 * DAY));
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 1);
        assert!(!old.parent().unwrap().exists());
        assert!(newer.exists());
    }

    #[test]
    fn a_time_in_the_future_stays() {
        let temp = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let kept = copy(temp.path(), ITEM, &time_name(now + 8 * DAY));
        assert_eq!(remove_old(temp.path(), now), 0);
        assert!(kept.exists());
    }

    #[test]
    fn a_copy_that_can_be_written_stays() {
        let temp = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        let folder = temp.path().join(OPEN_COPIES).join(ITEM).join(time_name(made));
        let kept = write(&folder, "report.txt", false);
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 0);
        assert!(kept.exists());
    }

    #[test]
    fn a_copy_changed_later_stays() {
        let temp = tempfile::tempdir().unwrap();
        // Written now, two hours after the time its folder names.
        let made = SystemTime::now() - 2 * HOUR;
        let kept = copy(temp.path(), ITEM, &time_name(made));
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 0);
        assert!(kept.exists());
        assert!(std::fs::metadata(&kept).unwrap().permissions().readonly());
    }

    #[test]
    fn two_files_in_one_folder_stay() {
        let temp = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        let first = copy(temp.path(), ITEM, &time_name(made));
        let second = write(first.parent().unwrap(), "second.txt", true);
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 0);
        assert!(first.exists() && second.exists());
    }

    #[test]
    fn a_folder_that_is_no_time_stays() {
        let temp = tempfile::tempdir().unwrap();
        let kept = copy(temp.path(), ITEM, "notatime");
        assert_eq!(remove_old(temp.path(), SystemTime::now() + 8 * DAY), 0);
        assert!(kept.exists());
    }

    #[test]
    fn a_folder_that_is_no_item_stays() {
        let temp = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        let kept = copy(temp.path(), "my-own-folder", &time_name(made));
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 0);
        assert!(kept.exists());
    }

    #[test]
    fn a_file_beside_the_copies_stays() {
        let temp = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        copy(temp.path(), ITEM, &time_name(made));
        let beside = write(temp.path(), "beside.txt", true);
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 1);
        assert!(beside.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_not_entered() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let made = SystemTime::now();
        let kept = write(&elsewhere.path().join(time_name(made)), "report.txt", true);
        std::fs::create_dir_all(temp.path().join(OPEN_COPIES)).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), temp.path().join(OPEN_COPIES).join(ITEM)).unwrap();
        assert_eq!(remove_old(temp.path(), made + 8 * DAY), 0);
        assert!(kept.exists());
    }
}
