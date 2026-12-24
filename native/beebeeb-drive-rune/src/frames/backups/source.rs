//! `BackupsSource`: what the Backups frames ask of the engine, and the board's fixture
//! (DW-0737, DW-1411, DW-0739, DW-0741: exactly the board's sample content).

use super::mail::{self, Connection, Entry, Mail, MailState};
pub use super::view::SkippedRow;

/// What a person can try to do to a folder from the app.
/// (Backups itself only opens the root; the lane that draws the root's row in Files reads the rest.)
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootAction {
    Open,
    Rename,
    Move,
    Delete,
    Share,
}

/// The Backups root in Drive. It is protected exactly as on the web: it opens, and it cannot
/// be renamed, moved, deleted or shared. The engine sets `is_protected`; a frame draws every
/// such control absent or disabled from [`BackupsRoot::allows`] and never decides by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupsRoot {
    pub id: String,
    pub is_protected: bool,
    /// This PC's folder inside it ("Anna-Laptop": the PC's name).
    pub device_folder: String,
}

impl BackupsRoot {
    pub fn allows(&self, action: RootAction) -> bool {
        !self.is_protected || action == RootAction::Open
    }
}

/// The status card (DW-0737, DW-1411).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// "All backed up": the last backup's time and how much came from this PC.
    AllBackedUp { last: String, from_this_pc: String },
    /// "Backing up Documents": 612 of 1,820 files, about 20 min left.
    Running {
        folder: String,
        done: u32,
        total: u32,
        minutes_left: u32,
        /// The first backup of this folder ("the first backup takes longest").
        first: bool,
    },
    /// A state the engine can say in words and has no numbers for (a pass running, nothing on yet, folders that
    /// turned themselves off). `can_run`: the card offers "Back up now".
    Plain { title: String, sub: String, can_run: bool },
}

/// A folder's last completed scan: files, bytes, and the folders 127's rules skip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanFacts {
    pub files: u64,
    pub bytes: u64,
    pub skipped_folders: u64,
}

/// One folder of this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub items: u32,
    pub size: String,
    /// What the engine's last completed scan of this folder found (LD-130); `None` before the first pass.
    pub scan: Option<ScanFacts>,
    /// One of Windows' six known folders (a switch), or one the person chose (Remove).
    pub chosen_by_you: bool,
    pub on: bool,
    /// "Today, 09:30"; `None` before the first backup and while it is off. A folder that is off for a reason the
    /// person did not choose says it here ("off: ...").
    pub last_backup: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Phone,
    Tablet,
    /// A Windows PC, a Mac, a Linux computer.
    Computer,
    /// Its status file names no platform, or this PC could not read it.
    Unknown,
}

/// What a device's backup holds, as far as this PC can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backed {
    /// "12,418 photos" (the board's phones and tablets).
    Photos(u32),
    /// "2 folders": the backed-up folders listed in the device's folder (what an engine can count without reading
    /// every file).
    Folders(u32),
    /// Its status file could not be read on this PC: the row says so ("Can't read this device's backup."), never a
    /// guess.
    Unreadable,
}

/// Another device's backup, seen from this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// What the device is called in a sentence ("iPad": "Photos still on the iPad …").
    pub model: String,
    pub kind: DeviceKind,
    pub backed: Backed,
    /// "38 GB" (DW-0739); the list (DW-0737) shows the count only.
    pub size: Option<String>,
    /// "Today", "19 Oct"; `None` for a device that is not signed in (the board shows only that), or one whose
    /// status file names no time.
    pub last_backup: Option<String>,
    /// `None`: this PC cannot know (no server part says whether another device is signed in); no Status is drawn.
    pub signed_in: Option<bool>,
    /// `false`: it may be this PC's own backup (the engine says so, and refuses its delete): no "Delete this backup",
    /// its page says why.
    pub deletable: bool,
}

/// A folder that was moved on this computer (OneDrive does that), and which one is backed up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedFolder {
    pub id: String,
    /// "Documents".
    pub name: String,
    /// OneDrive moved it; else the person or a policy did.
    pub by_onedrive: bool,
    /// Where it is now, with its files.
    pub now: String,
    /// Where Windows keeps it by default.
    pub default: String,
    /// The answer: `true` the one where it is now, `false` the one in its default place. `None`: not given yet, and it is
    /// not backed up until then.
    pub answer: Option<bool>,
    /// An answer is on its way: it is not asked again.
    pub asked: bool,
}

/// An item Beebeeb stopped trying, or one it never backs up (DW-0741). Never a raw error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotBackedUp {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub why: String,
    /// By design (a file larger than 4 GB): listed apart, without Try again.
    pub excluded: bool,
    /// Which glyph its tile carries.
    pub kind: FileKind,
}

/// The kind of file, for its glyph (neutral ink, as the board draws file types here).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Video,
    Document,
    Sheet,
    Image,
    /// A whole folder that could not be backed up.
    Folder,
}

/// One part of the section a source may or may not answer for (an engine-backed source binds part of it).
#[cfg_attr(not(test), allow(dead_code))] // read by the view lane that draws the unbound parts (PR body)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Root,
    Folders,
    Status,
    Devices,
    NotBackedUp,
    MailBackup,
    BackUpNow,
    AddFolder,
    RemoveFolder,
    Retry,
    DeleteDevice,
    /// A device page's "Open in Photos" and "Open in Files" (the shell must take Backups' intents).
    OpenDevice,
}

/// What [`BackupsSource::pump`] found.
#[cfg_attr(not(test), allow(dead_code))] // read by the view lane's poll (PR body)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pumped {
    /// Something the section draws changed: draw again.
    pub changed: bool,
    /// An answer is still out: look again soon.
    pub busy: bool,
    /// A change the person asked for was refused: the window says so (a fixed sentence).
    pub refusal: Option<&'static str>,
    /// The answer to "Delete this backup" (a source that answers late): done, or refused with a fixed sentence.
    /// Nothing was deleted in a refusal.
    pub deleted: Option<Result<(), &'static str>>,
    /// The answer to "Stop and move the backup to Trash" with the account password (DW-1410's second step).
    pub stopped: Option<Stopped>,
}

/// What became of a "Stop and move the backup to Trash" a source answered late. Each refusal is a fixed sentence that
/// says whether anything changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum Stopped {
    /// The folder is no longer backed up and its backup is in Trash.
    Done,
    /// Nothing changed (the password was not accepted, the session ended, ...): said under the password field.
    Refused(&'static str),
    /// The folder is no longer backed up, but the move to Trash was not confirmed: said in the section.
    StoppedOnly(&'static str),
}

/// What "Other devices" says when its list could not be read (an older list, if any, stays).
pub const DEVICES_NOT_READ: &str = "Couldn't read your other devices. Try again in a moment.";

#[cfg_attr(not(test), allow(dead_code))] // the defaulted methods are for the view lane's poll (PR body)
pub trait BackupsSource {
    /// Beebeeb was reached (`shell::ask_again`): what failed to load for want of a connection is asked again, once.
    /// `true`: something was asked.
    fn ask_again(&mut self) -> bool {
        false
    }
    /// Whether this source answers for `part` (`false`: the view draws that part's "not built yet" state, never a
    /// value). The fixture answers for everything.
    fn wired(&self, _part: Part) -> bool {
        true
    }
    /// Drain what a source that answers late has received. The window calls it on its poll.
    fn pump(&mut self) -> Pumped {
        Pumped::default()
    }
    /// The section opened: a source that reads late reads again when what it holds is old.
    fn opened(&mut self) {}
    /// "Try again": read now, even when what is held is fresh.
    fn read_again(&mut self) {
        self.opened();
    }
    /// Nothing is held yet and a read is out: the section's loading state.
    fn loading(&self) -> bool {
        false
    }
    /// Why the section shows nothing of this PC (another account's data on it, or it could not be read), in a
    /// fixed sentence the view draws. `None`: nothing to say.
    fn refusal(&self) -> Option<&'static str> {
        None
    }
    /// What the "Other devices" list says beside (or instead of) its rows: still reading, could not be read, not
    /// every device listed. A fixed sentence; `None`: nothing to say.
    fn devices_note(&self) -> Option<&'static str> {
        None
    }
    /// Beebeeb cannot be reached, so nothing is backed up until the connection is back.
    fn offline(&self) -> bool {
        false
    }
    /// The "Other devices" list could not be read: the section draws the failed state with Try again
    /// ([`BackupsSource::read_again`]) in the list's place, or Try again under an older list.
    fn devices_failed(&self) -> bool {
        self.devices_note() == Some(DEVICES_NOT_READ)
    }
    /// A "Delete this backup" is on its way (a source that answers late): the dialog says so and sends nothing more.
    fn deleting(&self) -> bool {
        false
    }
    fn root(&self) -> BackupsRoot;
    fn status(&self) -> Status;
    fn folders(&self) -> Vec<Folder>;
    fn devices(&self) -> Vec<Device>;
    fn not_backed_up(&self) -> Vec<NotBackedUp>;
    /// How many could not be backed up in all, exclusions apart (a source may name only the first of them).
    fn not_backed_up_count(&self) -> u64 {
        self.not_backed_up().iter().filter(|f| !f.excluded).count() as u64
    }
    /// Beside what [`BackupsSource::not_backed_up`] lists, everything is backed up.
    fn all_else_backed_up(&self) -> bool {
        true
    }
    /// The line under "Couldn't back up" (DW-0741's by default).
    fn not_backed_up_words(&self) -> &'static str {
        "Beebeeb stopped trying these after several tries. Everything else is backed up."
    }
    /// The folders that were moved and are switched on. One with no answer yet is not backed up until then.
    fn moved_folders(&self) -> Vec<MovedFolder> {
        Vec::new()
    }
    /// The answer: back up the folder where it is now, or the one in its default place.
    fn choose_moved(&mut self, _id: &str, _where_it_is_now: bool) {}
    /// The section is drawn: called on every poll while it is open.
    fn shown(&mut self) {}
    fn mail_backup_on(&self) -> bool;
    /// `true` where the section lists Mail Backup. `false` (the default): no mail engine runs in this build, so
    /// the "Beebeeb services" list is not drawn at all (the page's code stays).
    fn mail_backup_offered(&self) -> bool {
        false
    }
    /// OneDrive's folder backup is on for this PC's known folders. false (the default): the engine does not say, so
    /// the OneDrive hint is not drawn.
    fn onedrive_folder_backup_on(&self) -> bool {
        false
    }
    /// The folders a backup skips by rule, with the rule (LD-141). Empty: nothing is skipped, or the source does not say.
    fn skipped(&self) -> Vec<SkippedRow> {
        Vec::new()
    }
    /// "Back this up anyway": stop skipping this one folder (its path, as [`BackupsSource::skipped`] gave it).
    fn allow_skipped(&mut self, _path: &str) {}
    fn back_up_now(&mut self);
    /// Start or stop backing up one of the six known folders.
    fn set_folder(&mut self, id: &str, on: bool);
    /// Add a chosen folder. `false`: Beebeeb's own folder, or one inside it, cannot be chosen.
    fn add_folder(&mut self, path: &str) -> bool;
    /// Stop backing up a chosen folder; its copy stays (read-only) or goes to Trash.
    fn remove_folder(&mut self, id: &str, move_copy_to_trash: bool);
    /// `true` where moving a chosen folder's backup to Trash proves the ACCOUNT PASSWORD first (the engine: lead ruling
    /// 2026-11-15, a flagged deviation from DW-1410, which draws no password). Then "Stop and move the backup to Trash"
    /// asks for it and calls [`BackupsSource::remove_folder_to_trash`]; the fixture (the board) moves at once.
    fn trash_needs_password(&self) -> bool {
        false
    }
    /// Stop backing up a chosen folder and move its backup to Trash once `password` is proven. `true`: sent (the answer
    /// comes through [`Pumped::stopped`]); `false`: nothing sent.
    fn remove_folder_to_trash(&mut self, _id: &str, _password: &str) -> bool {
        false
    }
    /// A "Stop and move the backup to Trash" is on its way (a source that answers late): the dialog says so and sends
    /// nothing more.
    fn stopping(&self) -> bool {
        false
    }
    fn retry(&mut self, id: &str);
    fn retry_all(&mut self);
    /// Move another device's backup to Trash. It is a risky action: the engine proves the ACCOUNT PASSWORD
    /// (`code` carries it; owner ruling Q4). `false`: it was not accepted, nothing changed. A source that answers
    /// late returns `true` for "sent" and says so with [`BackupsSource::deleting`]; its answer comes through
    /// [`Pumped::deleted`].
    fn delete_device_backup(&mut self, id: &str, code: &str) -> bool;

    // Mail Backup (the board's proposal, DW-0740 to DW-0743b). Every default is the answer of a
    // source with no mail engine behind it: nothing to show, nothing done.

    /// Mail Backup as its page draws it. `None`: nothing answers for it; the section draws no
    /// page and asks the shell instead (`Intent::MailBackup`).
    fn mail(&self) -> Option<Mail> {
        None
    }
    /// Sign in to a mail server with what was typed. The answer is read from
    /// [`BackupsSource::mail_connection`]; nothing is saved before the server accepts.
    fn mail_connect(&mut self, _entry: &Entry<'_>) {}
    /// Where that sign-in stands.
    fn mail_connection(&self) -> Connection {
        Connection::Idle
    }
    /// The dialog closed: drop the sign-in and what it listed.
    fn mail_forget_connection(&mut self) {}
    /// Start archiving these folders (by name) of the mailbox that just signed in. `false`:
    /// nothing started.
    fn mail_start(&mut self, _folders: &[String]) -> bool {
        false
    }
    /// Pause or carry on with the first archive.
    fn mail_pause(&mut self, _paused: bool) {}
    /// Turn Mail Backup off. A risky action: the engine checks the second-factor `code` first.
    /// `false`: the code was not accepted, nothing changed. Its files stay, read-only.
    fn mail_turn_off(&mut self, _code: &str) -> bool {
        false
    }
    /// After turning it off: move its kept files to Trash. `false`: nothing moved.
    fn mail_files_to_trash(&mut self) -> bool {
        false
    }
}

/// What stands in for the engine in a build that ships before the engine lane wires Backups:
/// nothing to show (the view draws the shell's "not built yet" frame, never sample values).
pub fn first(dev_build: bool) -> Option<Box<dyn BackupsSource>> {
    dev_build.then(|| Box::new(FixtureSource::board()) as Box<dyn BackupsSource>)
}

pub struct FixtureSource {
    status: Status,
    folders: Vec<Folder>,
    devices: Vec<Device>,
    failures: Vec<NotBackedUp>,
    /// What the sample PC's backup skips by rule (DW-0737 shows the list).
    skipped: Vec<SkippedRow>,
    /// Mail Backup's sample state; `None` in the frames that are not about it.
    mail: Option<Mail>,
    connection: Connection,
}

impl FixtureSource {
    /// The board's sample PC with Mail Backup answering (DW-0740 and its neighbours).
    pub fn with_mail(mail: Mail) -> FixtureSource {
        FixtureSource {
            mail: Some(mail),
            ..Self::board()
        }
    }

    /// DW-0737.
    pub fn board() -> FixtureSource {
        let folder = |name: &str, items, size: &str, on: bool, chosen: bool, last: Option<&str>| Folder {
            id: name.to_lowercase(),
            name: name.into(),
            items,
            size: size.into(),
            scan: None,
            chosen_by_you: chosen,
            on,
            last_backup: last.map(str::to_string),
        };
        let today = Some("Today, 09:30");
        let failure = |id: &str, name: &str, folder: &str, why: &str, excluded, kind| NotBackedUp {
            kind,
            id: id.into(),
            name: name.into(),
            folder: folder.into(),
            why: why.into(),
            excluded,
        };
        let device = |id: &str, name: &str, kind, photos, size: Option<&str>, last: Option<&str>, signed_in| Device {
            id: id.into(),
            name: name.into(),
            model: if kind == DeviceKind::Tablet { "iPad" } else { "iPhone" }.into(),
            kind,
            backed: Backed::Photos(photos),
            size: size.map(str::to_string),
            last_backup: last.map(str::to_string),
            signed_in: Some(signed_in),
            deletable: true,
        };
        let devices = vec![
            device(
                "iphone",
                "Anna's iPhone",
                DeviceKind::Phone,
                12_418,
                None,
                Some("Today"),
                true,
            ),
            device(
                "ipad",
                "Anna's iPad",
                DeviceKind::Tablet,
                4_120,
                Some("38 GB"),
                Some("19 Oct"),
                true,
            ),
            device("old-iphone", "Old iPhone", DeviceKind::Phone, 8_204, None, None, false),
        ];
        let skip = |path: &str, rule: &str| SkippedRow { path: path.into(), rule: rule.into() };
        FixtureSource {
            mail: None,
            skipped: vec![
                skip("~/Projects/app/node_modules", "node_modules"),
                skip("~/Projects/app/ios/Pods", "Pods"),
                skip("~/Projects/tool/target", "target beside Cargo.toml"),
                skip("~/Projects/site/.git", ".git"),
            ],
            connection: Connection::Idle,
            devices,
            status: Status::AllBackedUp {
                last: "09:30".into(),
                from_this_pc: "27.8 GB".into(),
            },
            folders: vec![
                folder("Desktop", 214, "3.1 GB", true, false, today),
                folder("Documents", 1_820, "5.9 GB", true, false, today),
                folder("Pictures", 3_412, "18.2 GB", true, false, today),
                folder("Music", 1_106, "7.4 GB", false, false, None),
                folder("Videos", 38, "21.6 GB", false, false, None),
                folder("Downloads", 642, "4.8 GB", false, false, None),
                folder("Projects", 46, "640 MB", true, true, Some("Today, 09:28")),
            ],
            failures: vec![
                failure(
                    "f-render",
                    "Render final.mov",
                    "Documents",
                    "the file is open in another app",
                    false,
                    FileKind::Video,
                ),
                failure(
                    "f-invoice",
                    "Invoice scan.pdf",
                    "Desktop",
                    "this file is damaged",
                    false,
                    FileKind::Document,
                ),
                failure(
                    "f-budget",
                    "Budget 2025.xlsx",
                    "Documents",
                    "it kept changing while it was backing up",
                    false,
                    FileKind::Sheet,
                ),
                failure(
                    "x-site",
                    "Site walkthrough.mkv",
                    "Desktop",
                    concat!("files larger than 4 GB are not backed up from ", beebeeb_engine::device_word!()),
                    true,
                    FileKind::Image,
                ),
            ],
        }
    }

    /// DW-1411: the first backup of Documents is running. The board draws only Documents'
    /// switch on here, nothing that could not back up, and the rows' words as in DW-0737.
    pub fn first_backup() -> FixtureSource {
        let mut source = FixtureSource {
            status: Status::Running {
                folder: "Documents".into(),
                done: 612,
                total: 1_820,
                minutes_left: 20,
                first: true,
            },
            failures: Vec::new(),
            skipped: Vec::new(),
            ..Self::board()
        };
        for folder in &mut source.folders {
            if !folder.chosen_by_you {
                folder.on = folder.id == "documents";
            }
        }
        source
    }
}

impl BackupsSource for FixtureSource {
    fn root(&self) -> BackupsRoot {
        BackupsRoot {
            id: "backups".into(),
            is_protected: true,
            device_folder: "Anna-Laptop".into(),
        }
    }

    fn status(&self) -> Status {
        self.status.clone()
    }

    fn folders(&self) -> Vec<Folder> {
        self.folders.clone()
    }

    fn devices(&self) -> Vec<Device> {
        self.devices.clone()
    }

    fn not_backed_up(&self) -> Vec<NotBackedUp> {
        self.failures.clone()
    }

    fn mail_backup_offered(&self) -> bool {
        true
    }

    fn onedrive_folder_backup_on(&self) -> bool {
        true
    }

    fn mail_backup_on(&self) -> bool {
        self.mail.as_ref().is_none_or(|m| m.state != MailState::Off)
    }

    fn mail(&self) -> Option<Mail> {
        self.mail.clone()
    }

    fn mail_connect(&mut self, entry: &Entry<'_>) {
        // The fixture's mail server: it accepts the board's sample password and nothing else.
        self.connection = if entry.password == mail::board::APP_PASSWORD {
            Connection::Folders {
                address: entry.address.to_string(),
                folders: mail::board::folders(),
                size: mail::board::SIZE.into(),
            }
        } else {
            Connection::Refused {
                server: entry.server.to_string(),
            }
        };
    }

    fn mail_connection(&self) -> Connection {
        self.connection.clone()
    }

    fn mail_forget_connection(&mut self) {
        self.connection = Connection::Idle;
    }

    fn mail_start(&mut self, folders: &[String]) -> bool {
        let Connection::Folders { address, .. } = &self.connection else {
            return false;
        };
        if self.mail.is_none() {
            return false;
        }
        let mut first = mail::board::first();
        first.accounts[0].address = address.clone();
        first.accounts[0].folders = folders.len() as u32;
        self.mail = Some(first);
        self.connection = Connection::Idle;
        true
    }

    fn mail_pause(&mut self, now_paused: bool) {
        if let Some(Mail {
            state: MailState::First { paused, .. },
            ..
        }) = &mut self.mail
        {
            *paused = now_paused;
        }
    }

    fn mail_turn_off(&mut self, code: &str) -> bool {
        // The fixture's authenticator, as `delete_device_backup`'s.
        let accepted = code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) && code != "000000";
        if accepted && let Some(mail) = &mut self.mail {
            *mail = Mail {
                used: mail.used.clone(),
                ..mail::board::off()
            };
        }
        accepted && self.mail.is_some()
    }

    fn mail_files_to_trash(&mut self) -> bool {
        match &mut self.mail {
            Some(mail) if mail.state == MailState::Off && mail.used.is_some() => {
                mail.used = None;
                mail.last_backup = None;
                true
            }
            _ => false,
        }
    }

    fn back_up_now(&mut self) {
        self.status = FixtureSource::first_backup().status;
    }

    fn delete_device_backup(&mut self, id: &str, code: &str) -> bool {
        // The fixture's account password: any password passes, except "wrong password" (so a refusal can be seen).
        let accepted = !code.is_empty() && code != "wrong password";
        if accepted {
            self.devices.retain(|d| d.id != id);
        }
        accepted
    }

    fn set_folder(&mut self, id: &str, on: bool) {
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == id && !f.chosen_by_you) {
            folder.on = on;
        }
    }

    fn add_folder(&mut self, path: &str) -> bool {
        // Beebeeb's own folder in File Explorer already is Beebeeb (DW-0738's rule).
        !path.split(['\\', '/']).any(|part| part.eq_ignore_ascii_case("Beebeeb"))
    }

    fn remove_folder(&mut self, id: &str, _move_copy_to_trash: bool) {
        self.folders.retain(|f| !(f.id == id && f.chosen_by_you));
    }

    fn skipped(&self) -> Vec<SkippedRow> {
        self.skipped.clone()
    }

    fn allow_skipped(&mut self, path: &str) {
        self.skipped.retain(|r| r.path != path);
    }

    fn retry(&mut self, id: &str) {
        self.failures.retain(|f| f.id != id || f.excluded);
    }

    fn retry_all(&mut self) {
        self.failures.retain(|f| f.excluded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_protected_root_opens_and_refuses_rename_move_delete_and_share() {
        let root = FixtureSource::board().root();
        assert!(root.is_protected);
        assert!(root.allows(RootAction::Open));
        for action in [
            RootAction::Rename,
            RootAction::Move,
            RootAction::Delete,
            RootAction::Share,
        ] {
            assert!(!root.allows(action), "{action:?} on the protected Backups root");
        }
        // The rule follows the engine's flag, never the folder's name.
        let plain = BackupsRoot {
            is_protected: false,
            ..root
        };
        assert!(plain.allows(RootAction::Rename));
    }

    #[test]
    fn the_board_fixture_holds_7_folders_3_devices_3_failures_and_1_exclusion() {
        let source = FixtureSource::board();
        assert_eq!(source.folders().len(), 7);
        assert_eq!(source.folders().iter().filter(|f| f.on && !f.chosen_by_you).count(), 3);
        assert_eq!(source.devices().len(), 3);
        assert!(source.mail_backup_on());
        let mut running = FixtureSource::board();
        running.back_up_now();
        assert!(matches!(running.status(), Status::Running { .. }));
        assert_eq!(source.not_backed_up().iter().filter(|f| !f.excluded).count(), 3);
        assert_eq!(source.not_backed_up().iter().filter(|f| f.excluded).count(), 1);
        assert!(matches!(
            FixtureSource::first_backup().status(),
            Status::Running {
                done: 612,
                total: 1_820,
                ..
            }
        ));
    }

    #[test]
    fn try_again_never_retries_an_exclusion_and_a_switch_never_removes_a_chosen_folder() {
        let mut source = FixtureSource::board();
        source.retry("x-site");
        assert_eq!(source.not_backed_up().len(), 4, "an exclusion is not a failure");
        source.retry_all();
        assert_eq!(source.not_backed_up().len(), 1);
        source.set_folder("music", true);
        assert!(source.folders().iter().any(|f| f.id == "music" && f.on));
        source.set_folder("projects", false);
        assert!(source.folders().iter().any(|f| f.id == "projects" && f.on));
        source.remove_folder("projects", false);
        assert_eq!(source.folders().len(), 6);
        assert!(!source.add_folder(r"C:\Users\Anna\Beebeeb\Work"));
        assert!(source.add_folder(r"C:\Users\Anna\Projects"));
    }
}
