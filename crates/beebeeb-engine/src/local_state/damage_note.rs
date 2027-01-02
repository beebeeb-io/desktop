//! The note next to `state.db` that says a run met a page it could not read, and which file that was. Must not decide
//! what becomes of the list ([`super::move_corrupt_state_db_aside`]), nor log what is in the note.
//!
//! One line: the word, then the file's volume, number and the time it was made (`-` where the disk keeps none). A note
//! of an older version is empty or holds the one word `damaged`; it is about the list that is there when it is read.

use std::path::{Path, PathBuf};

/// The file next to `state.db` that says a run met a page it could not read: the next start reads the whole database once.
pub const DAMAGE_NOTE_FILENAME: &str = "state.db.read-whole";

/// The word a damage note begins with when the whole read of the list found it damaged.
pub const DAMAGE_NOTE_DAMAGED: &str = "damaged";

/// The word of a note that asks for a whole read.
const READ_WHOLE: &str = "read";

/// Which file a list is. It keeps this when it gets another name, and another file under its name has another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ListFile {
    volume: u64,
    number: u64,
    /// Nanoseconds since 1970; `None` where the disk does not keep it.
    made: Option<u128>,
}

impl ListFile {
    /// Asked by name alone: opening and closing the file here would drop the locks SQLite holds on it.
    #[cfg(unix)]
    pub(super) fn at(path: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path)?;
        Ok(Self {
            volume: metadata.dev(),
            number: metadata.ino(),
            made: made(&metadata),
        })
    }

    #[cfg(windows)]
    pub(super) fn at(path: &Path) -> std::io::Result<Self> {
        let file = crate::windows_cf::placeholders::open_for_state(path)?;
        let stamp = crate::windows_cf::placeholders::change_stamp_of(&file)?;
        Ok(Self {
            volume: u64::from(stamp.volume_serial),
            number: stamp.file_index,
            made: made(&file.metadata()?),
        })
    }

    /// The number and the time it was made decide. A volume can get another number when the computer starts again, so
    /// it counts only where a time is missing.
    fn is_the_same_as(&self, other: &Self) -> bool {
        self.number == other.number
            && match (self.made, other.made) {
                (Some(one), Some(another)) => one == another,
                _ => self.volume == other.volume,
            }
    }

    fn from_words(words: &[&str]) -> Option<Self> {
        let [volume, number, made] = words else { return None };
        Some(Self {
            volume: volume.parse().ok()?,
            number: number.parse().ok()?,
            made: match *made {
                "-" => None,
                made => Some(made.parse().ok()?),
            },
        })
    }
}

fn made(metadata: &std::fs::Metadata) -> Option<u128> {
    let made = metadata.created().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(made.as_nanos())
}

/// Whether a note is about the list that is there now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum About {
    ThisList,
    AnotherFile,
    /// It names no file, or the list could not be asked which file it is.
    NotKnown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DamageNote {
    /// The whole read found the list damaged; false asks for that read.
    pub(super) damaged: bool,
    file: Option<ListFile>,
}

impl DamageNote {
    /// The note in `state_dir`. One that cannot be read or understood asks for a read of the list that is there.
    pub(super) fn read(state_dir: &Path) -> Option<Self> {
        let note = path_in(state_dir);
        match std::fs::read(&note) {
            Ok(bytes) => Some(Self::from_bytes(&bytes)),
            Err(_) if note.is_file() => Some(Self {
                damaged: false,
                file: None,
            }),
            Err(_) => None,
        }
    }

    fn from_bytes(bytes: &[u8]) -> Self {
        let text = std::str::from_utf8(bytes).unwrap_or_default();
        if text == DAMAGE_NOTE_DAMAGED {
            return Self {
                damaged: true,
                file: None,
            };
        }
        let mut words = text.split(' ');
        let word = words.next().unwrap_or_default();
        let file = ListFile::from_words(&words.collect::<Vec<_>>());
        if file.is_none() || (word != DAMAGE_NOTE_DAMAGED && word != READ_WHOLE) {
            return Self {
                damaged: false,
                file: None,
            };
        }
        Self {
            damaged: word == DAMAGE_NOTE_DAMAGED,
            file,
        }
    }

    pub(super) fn about(&self, list: &Path) -> About {
        let Some(file) = self.file else { return About::NotKnown };
        match ListFile::at(list) {
            Ok(there) if there.is_the_same_as(&file) => About::ThisList,
            Ok(_) => About::AnotherFile,
            Err(_) => About::NotKnown,
        }
    }

    pub(super) fn names_a_file(&self) -> bool {
        self.file.is_some()
    }
}

pub(super) fn path_in(state_dir: &Path) -> PathBuf {
    state_dir.join(DAMAGE_NOTE_FILENAME)
}

/// Writes the note about the list at `list`, in place of the one that is there. A list that cannot be asked which file
/// it is gets a note in the older form.
pub(super) fn write(state_dir: &Path, list: &Path, damaged: bool) -> std::io::Result<()> {
    let text = match ListFile::at(list) {
        Ok(ListFile { volume, number, made }) => {
            let word = if damaged { DAMAGE_NOTE_DAMAGED } else { READ_WHOLE };
            let made = made.map_or_else(|| "-".to_string(), |made| made.to_string());
            format!("{word} {volume} {number} {made}")
        }
        Err(_) if damaged => DAMAGE_NOTE_DAMAGED.to_string(),
        Err(_) => String::new(),
    };
    crate::flushed::replace(&path_in(state_dir), text.as_bytes())
}

/// `error` came out of `db`. When it says the database is damaged, the next start reads it whole and puts it aside if
/// it is ([`super::move_corrupt_state_db_aside`]). Any other error: nothing.
pub fn note_damage(db: &crate::state_db::StateDb, error: &(dyn std::error::Error + 'static)) {
    if !super::is_corrupt_state_db_error(error) {
        return;
    }
    let Some(list) = db.file_path() else { return };
    let Some(state_dir) = list.parent() else { return };
    // One about another file says nothing of this list, and gives way.
    if DamageNote::read(state_dir).is_some_and(|note| note.about(&list) != About::AnotherFile) {
        return;
    }
    // A note that cannot be written is tried again at the next read that meets the page.
    if write(state_dir, &list, false).is_ok() {
        tracing::warn!("the local list has a page that cannot be read; the next start reads it whole");
    }
}

#[cfg(test)]
#[path = "damage_note_tests.rs"]
mod damage_note_tests;
