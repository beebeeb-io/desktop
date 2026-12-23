//! The state databases that were moved aside: a corrupt one (`crate::local_state`) and the one of a lost sync folder
//! (`crate::app::setup_api`), each with its `-wal` and `-shm`. Files only; when one is not needed any more is decided in
//! `crate::app::moved_aside_settle`.

use crate::local_state::RebuiltCheck;
use crate::state_db::StateDb;
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
};

const SIDES: [&str; 2] = ["-wal", "-shm"];

/// Why a database was moved aside. Its name says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Corrupt,
    LostFolder,
}

impl Why {
    fn name(self) -> &'static str {
        match self {
            Self::Corrupt => "state.db.corrupt",
            Self::LostFolder => "state.db.lost-folder",
        }
    }

    /// The database called `name`, exactly: never one's `-wal`, nor the folder of sealed copies beside one.
    fn of(name: &OsStr) -> Option<Self> {
        let name = name.to_str()?;
        [Self::Corrupt, Self::LostFolder].into_iter().find(|why| {
            name.strip_prefix(why.name()).is_some_and(|rest| {
                rest.is_empty()
                    || rest
                        .strip_prefix('-')
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedAside {
    pub path: PathBuf,
    pub why: Why,
}

impl MovedAside {
    /// The folder with the sealed copies that were kept from it. Opening one needs what the database says of it.
    pub fn sealed_folder(&self) -> PathBuf {
        with_suffix(&self.path, ".unsent")
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = path.as_os_str().to_os_string();
    path.push(suffix);
    path.into()
}

/// The databases moved aside in `state_dir`, by name.
pub fn list(state_dir: &Path) -> io::Result<Vec<MovedAside>> {
    let mut found = Vec::new();
    for name in names_in(state_dir)? {
        if let Some(why) = Why::of(&name)
            && state_dir.join(&name).symlink_metadata()?.is_file()
        {
            let path = state_dir.join(name);
            found.push(MovedAside { path, why });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// The names in `folder`; none when it is not there.
fn names_in(folder: &Path) -> io::Result<Vec<OsString>> {
    match std::fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        entries => entries?.map(|entry| entry.map(|entry| entry.file_name())).collect(),
    }
}

/// The free name the next database moved aside gets: neither a database nor the `-wal` or `-shm` of one has it.
pub fn unused_path(state_dir: &Path, why: Why) -> Result<PathBuf, String> {
    (0..1000)
        .map(|n| match n {
            0 => state_dir.join(why.name()),
            n => state_dir.join(format!("{}-{n}", why.name())),
        })
        .find(|path| ["", SIDES[0], SIDES[1]].iter().all(|suffix| !with_suffix(path, suffix).exists()))
        .ok_or_else(|| "no free name to move state.db to".to_string())
}

/// Moves `state.db` to `aside`, and owes the check of the files on disk a fresh one needs. The check is asked for
/// first and `state.db` itself moves last, so a stop in between never leaves a fresh database without the check, nor one
/// beside another's `-wal`; the next start puts back what had moved ([`put_back_sides`]). A failure leaves all as it was.
pub fn move_state_db(state_dir: &Path, aside: &Path) -> Result<(), String> {
    let path = crate::state_paths::state_db_path_from_state_dir(state_dir);
    let owed_before = !matches!(RebuiltCheck::read(state_dir), Ok(None));
    if let Err(error) = RebuiltCheck::owe(state_dir) {
        tracing::warn!(%error, "state.db rebuilt: the check of the files on disk could not be asked for; they stay held");
    }
    let mut moved = Vec::new();
    for suffix in [SIDES[0], SIDES[1], ""] {
        let (from, to) = (with_suffix(&path, suffix), with_suffix(aside, suffix));
        match std::fs::rename(&from, &to) {
            Ok(()) => moved.push((from, to)),
            Err(error) if !suffix.is_empty() && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                for (from, to) in moved {
                    let _ = std::fs::rename(to, from);
                }
                if !owed_before {
                    let _ = RebuiltCheck::finish(state_dir);
                }
                return Err(format!("move state.db aside: {error}"));
            }
        }
    }
    Ok(())
}

/// A move that stopped after the `-wal` and before `state.db` ([`move_state_db`]): the `-wal` goes back, before anything
/// opens the database without it. Only when `state.db` was not written to since, so nothing of it is in there twice.
pub fn put_back_sides(state_dir: &Path) {
    let path = crate::state_paths::state_db_path_from_state_dir(state_dir);
    let wal = with_suffix(&path, "-wal");
    let written = |path: &Path| path.metadata().and_then(|metadata| metadata.modified()).ok();
    if !path.is_file() || wal.exists() {
        return;
    }
    let strays: Vec<PathBuf> = names_in(state_dir)
        .unwrap_or_default()
        .iter()
        .filter_map(|name| name.to_str()?.strip_suffix("-wal"))
        .filter(|name| Why::of(OsStr::new(name)).is_some())
        .map(|name| state_dir.join(name))
        .filter(|aside| !aside.exists())
        .collect();
    let [aside] = strays.as_slice() else { return };
    let stray = with_suffix(aside, "-wal");
    if !matches!((written(&stray), written(&path)), (Some(wal), Some(db)) if wal >= db) {
        return;
    }
    // The `-shm` is only an index of the `-wal`; SQLite makes it again.
    let _ = std::fs::remove_file(with_suffix(aside, "-shm"));
    if std::fs::rename(stray, wal).is_err() {
        tracing::warn!("a database that was not moved aside whole could not be put back");
    }
}

/// Removes a database moved aside. The database itself goes last: a stop in between leaves it listed for the next time.
pub fn remove(aside: &Path) -> io::Result<()> {
    for suffix in [SIDES[0], SIDES[1], ""] {
        match std::fs::remove_file(with_suffix(aside, suffix)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// The file names of the staged copies the databases moved aside in `state_dir` still name; `None` when that cannot be
/// told, as for a corrupt one: a copy that nothing else names can then be the only one of a change.
pub fn copies_named(state_dir: &Path) -> Option<HashSet<OsString>> {
    let mut names = HashSet::new();
    for aside in list(state_dir).ok()? {
        if aside.why == Why::Corrupt {
            return None;
        }
        names.extend(copies_of(&StateDb::open(&aside.path).ok()?).ok()?);
    }
    Some(names)
}

/// The file names of the staged copies `db` names.
pub fn copies_of(db: &StateDb) -> rusqlite::Result<HashSet<OsString>> {
    let paths = db.staged_copy_names()?;
    Ok(paths.iter().filter_map(|path| Path::new(path).file_name().map(OsStr::to_os_string)).collect())
}

/// Whether a staging folder of `roots` holds a file that is not in `named`: a corrupt database can be the one that named
/// it. A folder that cannot be read may hold one.
pub fn has_loose_copies(named: &HashSet<OsString>, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        names_in(root).map_or(true, |names| {
            names.iter().any(|name| {
                !named.contains(name)
                    && !name.to_string_lossy().starts_with('.')
                    && !root.join(name).symlink_metadata().is_ok_and(|metadata| !metadata.is_file())
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &str) {
        std::fs::write(path, bytes).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = names_in(dir)
            .unwrap()
            .into_iter()
            .map(|name| name.into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_the_databases_themselves_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "state.db",
            "state.db-wal",
            "state.db.corrupt",
            "state.db.corrupt-wal",
            "state.db.corrupt-12",
            "state.db.corrupt-12-shm",
            "state.db.lost-folder-1",
            "state.db.lost-folder-",
            "state.db.lost-folders",
            "state.db.rebuilt-check",
        ] {
            write(&dir.path().join(name), "x");
        }
        std::fs::create_dir(dir.path().join("state.db.lost-folder.unsent")).unwrap();
        std::fs::create_dir(dir.path().join("state.db.lost-folder")).unwrap();
        let listed: Vec<_> = list(dir.path())
            .unwrap()
            .into_iter()
            .map(|aside| (aside.path.file_name().unwrap().to_str().unwrap().to_string(), aside.why))
            .collect();
        assert_eq!(
            listed,
            [
                ("state.db.corrupt".to_string(), Why::Corrupt),
                ("state.db.corrupt-12".to_string(), Why::Corrupt),
                ("state.db.lost-folder-1".to_string(), Why::LostFolder),
            ]
        );
        assert_eq!(list(&dir.path().join("not-there")).unwrap(), []);
    }

    #[test]
    fn a_move_takes_all_three_files_and_a_removal_too() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        for suffix in ["", "-wal", "-shm"] {
            write(&state.join(format!("state.db{suffix}")), "x");
        }
        // Left behind by another one: the name is not free.
        write(&state.join("state.db.corrupt-wal"), "another's");
        let aside = unused_path(state, Why::Corrupt).unwrap();
        assert_eq!(aside, state.join("state.db.corrupt-1"));
        move_state_db(state, &aside).unwrap();
        assert_eq!(
            names(state),
            [
                "state.db.corrupt-1",
                "state.db.corrupt-1-shm",
                "state.db.corrupt-1-wal",
                "state.db.corrupt-wal",
                "state.db.rebuilt-check"
            ]
        );
        remove(&aside).unwrap();
        assert_eq!(names(state), ["state.db.corrupt-wal", "state.db.rebuilt-check"]);
        remove(&aside).unwrap();
    }

    #[test]
    fn a_move_that_fails_leaves_all_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        write(&state.join("state.db"), "the list");
        write(&state.join("state.db-wal"), "its newest changes");
        let aside = state.join("state.db.corrupt");
        // A folder with something in it cannot be replaced.
        std::fs::create_dir(&aside).unwrap();
        write(&aside.join("x"), "x");
        assert!(move_state_db(state, &aside).is_err());
        assert_eq!(names(state), ["state.db", "state.db-wal", "state.db.corrupt"]);
    }

    #[test]
    fn a_move_that_stopped_halfway_is_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        write(&state.join("state.db"), "the list");
        write(&state.join("state.db.lost-folder-wal"), "its newest changes");
        put_back_sides(state);
        assert_eq!(names(state), ["state.db", "state.db-wal"]);

        // One beside its own database is that one's.
        write(&state.join("state.db.corrupt"), "a list");
        std::fs::rename(state.join("state.db-wal"), state.join("state.db.corrupt-wal")).unwrap();
        put_back_sides(state);
        assert_eq!(names(state), ["state.db", "state.db.corrupt", "state.db.corrupt-wal"]);
    }

    #[test]
    fn a_wal_older_than_the_database_is_not_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        write(&state.join("state.db.corrupt-wal"), "old");
        write(&state.join("state.db"), "written since");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(state.join("state.db"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        put_back_sides(state);
        assert_eq!(names(state), ["state.db", "state.db.corrupt-wal"]);
    }

    #[test]
    fn the_copies_of_a_lost_folders_database_are_named_and_a_corrupt_one_names_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(copies_named(dir.path()), Some(HashSet::new()));
        let db = StateDb::open(dir.path().join("state.db.lost-folder")).unwrap();
        db.track_staged_payload("/staged/a-copy", None, false).unwrap();
        drop(db);
        assert_eq!(copies_named(dir.path()), Some(HashSet::from([OsString::from("a-copy")])));
        write(&dir.path().join("state.db.corrupt"), "not a database");
        assert_eq!(copies_named(dir.path()), None);
    }

    #[test]
    fn a_copy_the_live_database_does_not_name_is_loose() {
        let dir = tempfile::tempdir().unwrap();
        let live = StateDb::open(dir.path().join("state.db")).unwrap();
        let root = dir.path().join("staging");
        let roots = [root.clone(), dir.path().join("not-there")];
        assert!(!has_loose_copies(&copies_of(&live).unwrap(), &roots));
        std::fs::create_dir_all(root.join("a-folder")).unwrap();
        write(&root.join(".hidden"), "the system's");
        write(&root.join("named"), "x");
        live.track_staged_payload(&root.join("named").to_string_lossy(), None, false)
            .unwrap();
        assert!(!has_loose_copies(&copies_of(&live).unwrap(), &roots));
        write(&root.join("loose"), "x");
        assert!(has_loose_copies(&copies_of(&live).unwrap(), &roots));
    }
}
