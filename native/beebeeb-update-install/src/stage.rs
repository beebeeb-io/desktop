//! The part before the app quits: where the app is, whether it can be replaced there, and a checked copy of the update
//! beside it. Nothing here touches the installed app.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::archive::{Unpack, unpack};
use crate::{Check, MacRefusal, Request, SERVICE_SUFFIX, is_version, sys};

/// What our folder beside the app is called, followed by a number. Hidden, and never an app's own name.
const FOLDER: &str = ".beebeeb-update-";
/// The unpacked app's folder within it.
const UNPACKED: &str = "new";
/// The archive is about 65 MB.
const MAX_ARCHIVE: u64 = 1 << 30;

/// The app this service belongs to.
#[derive(Debug, Clone)]
pub struct Installed {
    pub app: PathBuf,
    pub version: String,
}

/// From the service's own executable: the app it sits in and that app's identifier
/// (`<app>.app/Contents/XPCServices/<identifier>.update-install.xpc/Contents/MacOS/<file>`). `None` anywhere else.
pub fn enclosing_app(service_exe: &Path) -> Option<(PathBuf, String)> {
    let above = |path: &'_ Path, name: &str| (path.file_name()? == name).then(|| path.parent().map(PathBuf::from))?;
    let bundle = above(&above(service_exe.parent()?, "MacOS")?, "Contents")?;
    let id = bundle
        .file_name()?
        .to_str()?
        .strip_suffix(".xpc")?
        .strip_suffix(SERVICE_SUFFIX)?;
    let app = above(&above(bundle.parent()?, "XPCServices")?, "Contents")?;
    let plain = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b));
    (plain && app.is_absolute() && app.extension()? == "app").then(|| (app, id.to_owned()))
}

/// Whether the app can be replaced where it is.
pub fn replaceable(app: &Path) -> Result<(), MacRefusal> {
    if app.components().any(|part| part.as_os_str() == "AppTranslocation") {
        return Err(MacRefusal::Translocated);
    }
    if sys::on_read_only_volume(app) {
        return Err(MacRefusal::DiskImage);
    }
    // The app's own folder too: without that right the old copy could be moved but never removed.
    match app.parent() {
        Some(folder) if sys::writable(folder) && sys::writable(app) => Ok(()),
        _ => Err(MacRefusal::NotWritable),
    }
}

/// Our folder beside the app, with the update in it. Removed when dropped, unless it was handed over.
#[derive(Debug)]
pub struct Stage {
    folder: PathBuf,
    app: PathBuf,
    /// The folder, open and locked: another run leaves it alone for as long as someone holds this.
    lock: File,
    handed_over: bool,
}

impl Stage {
    fn create(beside: &Path) -> Result<Self, MacRefusal> {
        let number = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let folder = beside.join(format!("{FOLDER}{number}"));
        DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .map_err(|error| disk(&error))?;
        let lock = File::open(&folder).map_err(|error| disk(&error));
        let locked = lock.and_then(|lock| {
            if sys::try_lock(&lock) {
                Ok(lock)
            } else {
                Err(MacRefusal::SwapFailed)
            }
        });
        match locked {
            Ok(lock) => Ok(Self {
                app: folder.join(UNPACKED),
                folder,
                lock,
                handed_over: false,
            }),
            Err(refusal) => {
                let _ = fs::remove_dir(&folder);
                Err(refusal)
            }
        }
    }

    /// The two names the finisher needs: our folder's, and the unpacked app's within it.
    pub fn names(&self) -> Option<(&str, &str)> {
        Some((self.folder.file_name()?.to_str()?, self.app.file_name()?.to_str()?))
    }

    pub fn lock(&self) -> &File {
        &self.lock
    }

    /// From here on the folder is the finisher's to remove.
    pub fn hand_over(mut self) {
        self.handed_over = true;
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.handed_over {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }
}

/// The folder and the unpacked app that a pair of [`Stage::names`] means beside `app`; `None` for names that are not
/// ours.
pub(crate) fn staged(app: &Path, folder: &str, unpacked: &str) -> Option<(PathBuf, PathBuf)> {
    let number = folder.strip_prefix(FOLDER)?;
    let ours = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    let plain = unpacked.ends_with(".app") && !unpacked.starts_with('.') && !unpacked.contains('/');
    let folder = app.parent()?.join(folder);
    (ours && plain).then(|| (folder.clone(), folder.join(UNPACKED).join(unpacked)))
}

/// Copies, checks and unpacks the update beside the installed app. On any refusal nothing is left behind.
pub fn prepare(installed: &Installed, request: &Request, check: &dyn Check) -> Result<Stage, MacRefusal> {
    replaceable(&installed.app)?;
    if !is_version(&request.version) {
        return Err(MacRefusal::BadSignature);
    }
    let beside = installed.app.parent().ok_or(MacRefusal::NotWritable)?;
    remove_leftovers(beside);
    let mut stage = Stage::create(beside)?;

    let copy = stage.folder.join("archive");
    let mut archive = copy_archive(&request.archive, &copy)?;
    check.archive(&mut archive, &request.signature, &request.version)?;
    archive.rewind().map_err(|error| disk(&error))?;

    DirBuilder::new()
        .mode(0o700)
        .create(&stage.app)
        .map_err(|error| disk(&error))?;
    stage.app = unpack(&archive, &stage.app).map_err(|error| match error {
        Unpack::Refused(why) => {
            sys::note(&format!("archive refused: {why}"));
            MacRefusal::BadArchive
        }
        Unpack::Io(error) => disk(&error),
    })?;
    fs::remove_file(&copy).map_err(|error| disk(&error))?;
    check.bundle(&stage.app, &installed.version, &request.version)?;
    Ok(stage)
}

/// Our own copy of what the caller has open, read from its start whatever its position is: the caller can still write
/// to its file, not to this one.
fn copy_archive(from: &File, to: &Path) -> Result<File, MacRefusal> {
    let unreadable = |_: io::Error| MacRefusal::BadArchive;
    let about = from.metadata().map_err(unreadable)?;
    if !about.is_file() || about.len() == 0 || about.len() > MAX_ARCHIVE {
        return Err(MacRefusal::BadArchive);
    }
    let mut copy = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(|error| disk(&error))?;
    let mut buffer = vec![0; 1 << 20];
    let mut at = 0;
    while at <= MAX_ARCHIVE {
        match from.read_at(&mut buffer, at) {
            Ok(0) => {
                copy.rewind().map_err(|error| disk(&error))?;
                return Ok(copy);
            }
            Ok(read) => {
                copy.write_all(&buffer[..read]).map_err(|error| disk(&error))?;
                at += read as u64;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(unreadable(error)),
        }
    }
    Err(MacRefusal::BadArchive)
}

/// Removes what an earlier run left (a power cut, a new version that never reported back): folders of ours, of this
/// user, that nobody holds.
fn remove_leftovers(beside: &Path) {
    for entry in fs::read_dir(beside).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let number = name.to_str().and_then(|name| name.strip_prefix(FOLDER));
        if !number.is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        // The entry itself, not what a link of that name points at.
        let ours = entry
            .metadata()
            .is_ok_and(|about| about.is_dir() && about.uid() == sys::user());
        if ours && File::open(entry.path()).is_ok_and(|folder| sys::try_lock(&folder)) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// What a failed file operation beside the app means to the person.
pub(crate) fn disk(error: &io::Error) -> MacRefusal {
    match error.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => MacRefusal::NotWritable,
        _ => swap_failed(error),
    }
}

/// What a failed swap means to the person: a full disk is named, the rest is not.
pub(crate) fn swap_failed(error: &io::Error) -> MacRefusal {
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => MacRefusal::NoSpace,
        _ => MacRefusal::SwapFailed,
    }
}
