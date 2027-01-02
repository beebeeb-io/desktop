//! Unpacks the update's archive (a gzipped tar holding one `.app`) into a folder of our own.
//!
//! Its rules: one top-level app; folders, files and links that stay inside it, nothing else; no name that leads out of it;
//! no name twice. Links are made after everything else, so no file is ever written through one. Only the executable bit
//! of a mode is kept.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use tar::{Archive, EntryType};

/// Far above what the app is (about 150 MB in some 20 files), far below what would fill a disk.
const MAX_BYTES: u64 = 4 << 30;
const MAX_ENTRIES: usize = 50_000;

#[derive(Debug)]
pub(crate) enum Unpack {
    /// The archive is not what an update is, and why.
    Refused(&'static str),
    /// The disk said no.
    Io(io::Error),
}

use Unpack::Refused;

/// Unpacks `archive` into the empty folder `into` and returns the app's folder.
pub(crate) fn unpack(archive: impl Read, into: &Path) -> Result<PathBuf, Unpack> {
    let mut archive = Archive::new(GzDecoder::new(archive).take(MAX_BYTES));
    let mut app: Option<String> = None;
    let mut links = BTreeMap::new();
    let unreadable = |_| Refused("not a readable tar.gz");
    for (count, entry) in archive.entries().map_err(unreadable)?.enumerate() {
        let mut entry = entry.map_err(unreadable)?;
        let kind = entry.header().entry_type();
        if kind == EntryType::XGlobalHeader {
            continue;
        }
        if count >= MAX_ENTRIES {
            return Err(Refused("too many entries"));
        }
        let path = entry.path_bytes().into_owned();
        let names = names(&path, kind.is_dir())?;
        let top = names[0];
        if app.get_or_insert_with(|| top.to_owned()) != top || !top.ends_with(".app") || top.starts_with('.') {
            return Err(Refused("not exactly one app"));
        }
        if names.len() == 1 && !kind.is_dir() {
            return Err(Refused("the app is not a folder"));
        }
        let place: PathBuf = into.join(names.join("/"));
        match kind {
            EntryType::Directory => folder(&place)?,
            EntryType::Regular => {
                folder(place.parent().unwrap_or(into))?;
                let executable = entry.header().mode().map_err(unreadable)? & 0o111 != 0;
                let size = entry.size();
                file(&mut entry, size, &place, if executable { 0o755 } else { 0o644 })?;
            }
            EntryType::Symlink => {
                let target = entry.link_name_bytes().ok_or(Refused("a link without a target"))?;
                let target = link_target(&target, names.len())?.to_owned();
                if links.insert(place, target).is_some() {
                    return Err(Refused("a name twice"));
                }
            }
            _ => return Err(Refused("an entry that is no folder, file or link")),
        }
    }
    let app = into.join(app.ok_or(Refused("empty"))?);
    for (place, target) in links {
        // Path order puts a link before what is named under it: such a name would be made wherever the link points.
        real_folders(into, &place)?;
        folder(place.parent().unwrap_or(into))?;
        symlink(target, &place).map_err(taken)?;
    }
    Ok(app)
}

/// The parts of an entry's name. Refuses one that is absolute, leads up, or is not plain text.
fn names(path: &[u8], is_folder: bool) -> Result<Vec<&str>, Unpack> {
    let path = std::str::from_utf8(path).map_err(|_| Refused("a name that is not text"))?;
    let path = path.strip_prefix("./").unwrap_or(path);
    let path = if is_folder {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    let names: Vec<&str> = path.split('/').collect();
    if names
        .iter()
        .any(|name| matches!(*name, "" | "." | "..") || name.contains('\0'))
    {
        return Err(Refused("a name that leads out of the app"));
    }
    Ok(names)
}

/// A link's target, for a link whose own name has `depth` parts. It may go up first and then down, never up again
/// (which could leave the app through another link), and never above the app's own folder.
fn link_target(target: &[u8], depth: usize) -> Result<&str, Unpack> {
    let outside = Refused("a link that points outside the app");
    let Ok(text) = std::str::from_utf8(target) else {
        return Err(outside);
    };
    let mut parts = text.strip_suffix('/').unwrap_or(text).split('/').peekable();
    let mut up = 0;
    while parts.next_if_eq(&"..").is_some() {
        up += 1;
    }
    // The link's folder is `depth - 1` parts down; one of those is the app itself.
    if up + 2 > depth || parts.any(|part| matches!(part, "" | "." | "..") || part.contains('\0')) {
        return Err(outside);
    }
    Ok(text)
}

/// Refuses a `place` below `into` when a name above it is there already as something other than a folder.
fn real_folders(into: &Path, place: &Path) -> Result<(), Unpack> {
    for above in place.ancestors().skip(1).take_while(|above| *above != into) {
        match fs::symlink_metadata(above) {
            Ok(about) if about.is_dir() => {}
            Ok(_) => return Err(Refused("a name under a link")),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(Unpack::Io(error)),
        }
    }
    Ok(())
}

/// Makes a folder and those above it. No name in it is a link: files come before links, and a link's folders are looked
/// at first.
fn folder(place: &Path) -> Result<(), Unpack> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(place)
        .map_err(taken)?;
    fs::set_permissions(place, Permissions::from_mode(0o755)).map_err(Unpack::Io)
}

fn file(from: &mut impl Read, size: u64, place: &Path, mode: u32) -> Result<(), Unpack> {
    let mut to: File = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(place)
        .map_err(taken)?;
    let mut buffer = vec![0; 1 << 16];
    let mut written = 0;
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(Refused("not a readable tar.gz")),
        };
        to.write_all(&buffer[..read]).map_err(Unpack::Io)?;
        written += read as u64;
    }
    if written != size {
        return Err(Refused("cut short"));
    }
    to.set_permissions(Permissions::from_mode(mode)).map_err(Unpack::Io)?;
    // On the disk before the swap: a power cut must not leave the new app's name on empty files.
    to.sync_all().map_err(Unpack::Io)
}

/// A name that is there already, or a file where a folder has to be, is the archive's fault; the rest is the disk's.
fn taken(error: io::Error) -> Unpack {
    match error.kind() {
        ErrorKind::AlreadyExists | ErrorKind::NotADirectory | ErrorKind::IsADirectory => Refused("a name twice"),
        ErrorKind::InvalidFilename => Refused("a name that is too long"),
        _ => Unpack::Io(error),
    }
}
