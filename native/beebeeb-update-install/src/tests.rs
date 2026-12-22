//! What must never go wrong: a refusal changes nothing on disk, a failed swap or start leaves the old app, and an archive
//! writes nowhere but in its own folder. The app here is a small folder in a temporary place.

use std::cell::{Cell, RefCell};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, EntryType, Header};

use crate::finish::{Host, Outcome, Plan, Started, finish};
use crate::stage::{Installed, enclosing_app, prepare, replaceable, staged};
use crate::{Check, MacRefusal, RefuseAll, Request, shipped_check};

struct Allow;
impl Check for Allow {
    fn archive(&self, _: &mut File, _: &str, _: &str) -> Result<(), MacRefusal> {
        Ok(())
    }
    fn bundle(&self, app: &Path, installed: &str, offered: &str) -> Result<(), MacRefusal> {
        assert_eq!((installed, offered), ("1.0.0", "1.1.0"));
        assert!(app.join("Contents/MacOS/app").is_file());
        Ok(())
    }
}

/// Lets the archive through and refuses what was in it.
struct RefuseBundle;
impl Check for RefuseBundle {
    fn archive(&self, _: &mut File, _: &str, _: &str) -> Result<(), MacRefusal> {
        Ok(())
    }
    fn bundle(&self, app: &Path, _: &str, _: &str) -> Result<(), MacRefusal> {
        assert_eq!(fs::read(app.join("Contents/MacOS/app")).unwrap(), b"new");
        Err(MacRefusal::WrongTeam)
    }
}

struct Place {
    root: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let macos = root.path().join("Applications/Beebeeb.app/Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        fs::write(macos.join("app"), "old").unwrap();
        Self { root }
    }
    fn installed(&self) -> Installed {
        Installed {
            app: self.root.path().join("Applications/Beebeeb.app"),
            version: "1.0.0".into(),
        }
    }
    fn request(&self, archive: &[u8]) -> Request {
        let path = self.root.path().join("download");
        fs::write(&path, archive).unwrap();
        Request {
            archive: File::open(path).unwrap(),
            signature: "signature".into(),
            version: "1.1.0".into(),
        }
    }
    fn prepare(&self, archive: &[u8], check: &dyn Check) -> Result<crate::stage::Stage, MacRefusal> {
        prepare(&self.installed(), &self.request(archive), check)
    }
    /// The bytes of the installed app's program.
    fn program(&self) -> String {
        fs::read_to_string(self.installed().app.join("Contents/MacOS/app")).unwrap()
    }
    /// Every path under the applications folder, with its inode: equal before and after means nothing happened there.
    fn everything(&self) -> Vec<(PathBuf, u64)> {
        let mut found = Vec::new();
        let mut open = vec![self.root.path().join("Applications")];
        while let Some(folder) = open.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let about = entry.metadata().unwrap();
                if about.is_dir() {
                    open.push(entry.path());
                }
                found.push((entry.path(), about.ino()));
            }
        }
        found.sort();
        found
    }
}

/// One tar entry written as is: the names are put in the header raw, as a hostile archive has them.
fn add(tar: &mut Builder<GzEncoder<Vec<u8>>>, kind: EntryType, name: &str, link: &str, content: &[u8]) {
    let mut header = Header::new_ustar();
    header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
    header.as_mut_bytes()[157..157 + link.len()].copy_from_slice(link.as_bytes());
    header.set_entry_type(kind);
    header.set_mode(0o4755);
    header.set_size(content.len() as u64);
    header.set_cksum();
    tar.append(&header, content).unwrap();
}

/// Kind, name, link target.
type Entry<'a> = (EntryType, &'a str, &'a str);

fn archive(entries: &[Entry]) -> Vec<u8> {
    let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (kind, name, link) in entries {
        add(
            &mut tar,
            *kind,
            name,
            link,
            if *kind == EntryType::Regular { b"new" } else { b"" },
        );
    }
    tar.into_inner().unwrap().finish().unwrap()
}

const FOLDER: EntryType = EntryType::Directory;
const FILE: EntryType = EntryType::Regular;
const LINK: EntryType = EntryType::Symlink;

fn good() -> Vec<u8> {
    archive(&[
        (FOLDER, "Beebeeb.app/", ""),
        (FOLDER, "Beebeeb.app/Contents/", ""),
        (FILE, "Beebeeb.app/Contents/MacOS/app", ""),
        (LINK, "Beebeeb.app/Contents/current", "MacOS/app"),
        (LINK, "Beebeeb.app/Contents/MacOS/up", "../MacOS/app"),
    ])
}

#[test]
fn a_refusing_check_changes_nothing_on_disk() {
    let place = Place::new();
    let before = place.everything();
    let refused = |check: &dyn Check| place.prepare(&good(), check).map(drop).unwrap_err();
    assert_eq!(refused(&RefuseAll), MacRefusal::ServiceUnavailable);
    assert_eq!(refused(&RefuseBundle), MacRefusal::WrongTeam);
    assert_eq!(place.everything(), before);
    // The same archive with a check that allows it is staged beside the app, and the app is still untouched.
    let stage = place.prepare(&good(), &Allow).unwrap();
    assert!(place.everything().len() > before.len());
    assert_eq!(place.program(), "old");
    drop(stage);
    assert_eq!(place.everything(), before);
}

#[test]
fn what_ships_refuses_every_update() {
    let place = Place::new();
    assert_eq!(
        place.prepare(&good(), &shipped_check()).map(drop),
        Err(MacRefusal::ServiceUnavailable)
    );
    let bundle = shipped_check().bundle(&place.installed().app, "1.0.0", "1.1.0");
    assert_eq!(bundle, Err(MacRefusal::ServiceUnavailable));
}

#[test]
fn an_archive_that_reaches_outside_its_app_is_refused() {
    let app = (FOLDER, "Beebeeb.app/", "");
    let cases: &[(&str, &[Entry])] = &[
        ("up", &[app, (FILE, "Beebeeb.app/../../escaped", "")]),
        ("absolute", &[app, (FILE, "/tmp/escaped", "")]),
        ("a second top folder", &[app, (FILE, "other/escaped", "")]),
        ("a second app", &[app, (FOLDER, "Other.app/", "")]),
        ("no app", &[(FILE, "Beebeeb.app", "")]),
        ("nothing", &[]),
        ("absolute link", &[app, (LINK, "Beebeeb.app/l", "/etc")]),
        ("link to the staging folder", &[app, (LINK, "Beebeeb.app/l", "..")]),
        ("link up and out", &[app, (LINK, "Beebeeb.app/a/l", "../../x")]),
        ("link down and up", &[app, (LINK, "Beebeeb.app/l", "a/../../x")]),
        ("link as the app", &[(LINK, "Beebeeb.app", "/Applications")]),
        (
            "a file through a link",
            &[app, (LINK, "Beebeeb.app/l", "a"), (FILE, "Beebeeb.app/l/escaped", "")],
        ),
        ("hard link", &[app, (EntryType::Link, "Beebeeb.app/l", "/etc/passwd")]),
        ("device", &[app, (EntryType::Char, "Beebeeb.app/l", "")]),
        ("fifo", &[app, (EntryType::Fifo, "Beebeeb.app/l", "")]),
        (
            "a file twice",
            &[app, (FILE, "Beebeeb.app/f", ""), (FILE, "Beebeeb.app/f", "")],
        ),
    ];
    for (what, entries) in cases {
        let place = Place::new();
        let before = place.everything();
        let refused = place.prepare(&archive(entries), &Allow).map(drop);
        assert_eq!(refused, Err(MacRefusal::BadArchive), "{what}");
        assert_eq!(place.everything(), before, "{what}");
        let mut beside: Vec<_> = fs::read_dir(place.root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        beside.sort();
        assert_eq!(beside, ["Applications", "download"], "{what}");
    }
}

#[test]
fn a_damaged_archive_is_refused() {
    let place = Place::new();
    let whole = good();
    for broken in [&b""[..], b"not an archive", &whole[..whole.len() / 2]] {
        assert_eq!(place.prepare(broken, &Allow).map(drop), Err(MacRefusal::BadArchive));
    }
}

#[test]
fn an_unpacked_file_keeps_only_its_executable_bit() {
    let place = Place::new();
    let stage = place.prepare(&good(), &Allow).unwrap();
    let (folder, unpacked) = stage.names().unwrap();
    let (_, app) = staged(&place.installed().app, folder, unpacked).unwrap();
    let mode = fs::metadata(app.join("Contents/MacOS/app"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7777, 0o755, "no set-user-id bit");
    assert_eq!(
        fs::read_link(app.join("Contents/current")).unwrap(),
        Path::new("MacOS/app")
    );
}

#[test]
fn a_leftover_is_removed_unless_someone_holds_it() {
    let place = Place::new();
    let apps = place.root.path().join("Applications");
    let held = place.prepare(&good(), &Allow).unwrap();
    let old = apps.join(".beebeeb-update-1");
    let not_ours = apps.join(".beebeeb-update-notes");
    fs::create_dir_all(old.join("new")).unwrap();
    fs::create_dir(&not_ours).unwrap();
    drop(place.prepare(&good(), &Allow).unwrap());
    assert!(!old.exists());
    assert!(not_ours.exists());
    assert!(apps.join(held.names().unwrap().0).exists());
}

/// Swaps folders as the system does, unless told to fail, and notes what it was asked to start.
struct Fake {
    quits: bool,
    swaps: Cell<u32>,
    starts: RefCell<Vec<(String, String, String)>>,
    answers: RefCell<Vec<Started>>,
}

impl Fake {
    fn new(quits: bool, swaps: u32, answers: &[Started]) -> Self {
        let answers = RefCell::new(answers.iter().rev().copied().collect());
        Self {
            quits,
            swaps: Cell::new(swaps),
            starts: RefCell::default(),
            answers,
        }
    }
}

impl Host for Fake {
    fn wait_for_quit(&self) -> bool {
        self.quits
    }
    fn swap(&self, staged: &Path, installed: &Path) -> io::Result<()> {
        if self.swaps.get() == 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.swaps.set(self.swaps.get() - 1);
        #[cfg(target_os = "macos")]
        return crate::sys::exchange(staged, installed);
        #[cfg(not(target_os = "macos"))]
        {
            let aside = installed.with_extension("aside");
            fs::rename(installed, &aside)?;
            fs::rename(staged, installed)?;
            fs::rename(&aside, staged)
        }
    }
    fn start(&self, app: &Path, arguments: [&str; 2]) -> Started {
        let program = fs::read_to_string(app.join("Contents/MacOS/app")).unwrap();
        self.starts
            .borrow_mut()
            .push((program, arguments[0].into(), arguments[1].into()));
        self.answers.borrow_mut().pop().unwrap()
    }
}

/// Prepares the good update and carries it out with `host`; true when our folder is gone afterwards.
fn carry_out(place: &Place, host: &Fake) -> (Outcome, bool) {
    let stage = place.prepare(&good(), &Allow).unwrap();
    let (folder, unpacked) = stage.names().unwrap();
    let plan = Plan {
        caller: 2,
        folder: folder.into(),
        unpacked: unpacked.into(),
        from: "1.0.0".into(),
    };
    let ours = place.root.path().join("Applications").join(folder);
    stage.hand_over();
    assert!(ours.is_dir());
    let plan = Plan::decode(&plan.encode()).unwrap();
    (finish(&place.installed().app, &plan, host), !ours.exists())
}

fn start(program: &str, argument: &str, value: &str) -> (String, String, String) {
    (program.into(), argument.into(), value.into())
}

#[test]
fn an_update_replaces_the_app_and_starts_it() {
    let place = Place::new();
    let host = Fake::new(true, 1, &[Started::Yes]);
    assert_eq!(carry_out(&place, &host), (Outcome::Updated, true));
    assert_eq!(place.program(), "new");
    assert_eq!(*host.starts.borrow(), [start("new", "--updated-from", "1.0.0")]);
}

#[test]
fn a_failed_swap_leaves_the_old_app_and_starts_it() {
    let place = Place::new();
    let before = place.everything();
    let host = Fake::new(true, 0, &[Started::Yes]);
    assert_eq!(carry_out(&place, &host), (Outcome::KeptOld, true));
    assert_eq!(place.everything(), before);
    assert_eq!(*host.starts.borrow(), [start("old", "--update-refused", "swap_failed")]);
}

#[test]
fn a_new_version_that_does_not_start_is_swapped_back() {
    let place = Place::new();
    let before = place.everything();
    let host = Fake::new(true, 2, &[Started::No, Started::Yes]);
    assert_eq!(carry_out(&place, &host), (Outcome::KeptOld, true));
    assert_eq!(place.everything(), before);
    let refused = start("old", "--update-refused", "swap_failed");
    assert_eq!(
        *host.starts.borrow(),
        [start("new", "--updated-from", "1.0.0"), refused]
    );
}

#[test]
fn the_old_copy_stays_while_nobody_knows_whether_the_new_version_runs() {
    let place = Place::new();
    assert_eq!(
        carry_out(&place, &Fake::new(true, 1, &[Started::Unknown])),
        (Outcome::Unconfirmed, false)
    );
    assert_eq!(place.program(), "new");
}

#[test]
fn an_app_that_never_quits_is_left_alone() {
    let place = Place::new();
    let before = place.everything();
    let host = Fake::new(false, 1, &[]);
    assert_eq!(carry_out(&place, &host), (Outcome::AppStayed, true));
    assert_eq!(place.everything(), before);
}

#[test]
fn a_plan_can_only_name_a_folder_of_ours() {
    let app = Path::new("/Applications/Beebeeb.app");
    assert!(staged(app, ".beebeeb-update-12", "Beebeeb.app").is_some());
    let bad = [
        ("", "a.app"),
        (".beebeeb-update-", "a.app"),
        (".beebeeb-update-1/../x", "a.app"),
        ("Pages.app", "a.app"),
    ];
    for (folder, unpacked) in bad
        .into_iter()
        .chain([(".beebeeb-update-1", "../a.app"), (".beebeeb-update-1", "a")])
    {
        assert!(staged(app, folder, unpacked).is_none(), "{folder} {unpacked}");
    }
    for text in [
        "",
        "2\n",
        "0\na\nb\n1.0\n",
        "2\na\nb\n--x\n",
        "2\na\nb\n1.0\nmore\n",
        "2\na\nb\n1.0",
    ] {
        assert!(Plan::decode(text).is_none(), "{text:?}");
    }
}

#[test]
fn an_app_that_cannot_be_replaced_says_why() {
    let place = Place::new();
    let app = place.installed().app;
    assert_eq!(replaceable(&app), Ok(()));
    let moved = Path::new("/private/var/folders/x/T/AppTranslocation/1-2/d/Beebeeb.app");
    assert_eq!(replaceable(moved), Err(MacRefusal::Translocated));
    if crate::sys::user() == 0 {
        return; // root may write anywhere: the rest cannot be shown
    }
    let folder = app.parent().unwrap();
    for locked in [folder, app.as_path()] {
        fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(place.prepare(&good(), &Allow).map(drop), Err(MacRefusal::NotWritable));
        fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(place.program(), "old");
}

#[test]
fn the_app_to_replace_is_the_one_around_the_service() {
    let at = |path: &str| enclosing_app(Path::new(path));
    let service = "/A/Beebeeb.app/Contents/XPCServices/io.beebeeb.app.update-install.xpc/Contents/MacOS/x";
    assert_eq!(at(service), Some(("/A/Beebeeb.app".into(), "io.beebeeb.app".into())));
    for path in [
        "/A/Beebeeb.app/Contents/MacOS/x",
        "/A/Beebeeb.app/Contents/XPCServices/io.beebeeb.app.office-render.xpc/Contents/MacOS/x",
        "/A/Beebeeb.app/Contents/XPCServices/.update-install.xpc/Contents/MacOS/x",
        "/A/Beebeeb.app/Contents/XPCServices/a\" or true.update-install.xpc/Contents/MacOS/x",
        "/A/Beebeeb/Contents/XPCServices/io.beebeeb.app.update-install.xpc/Contents/MacOS/x",
        "/usr/local/bin/x",
    ] {
        assert_eq!(at(path), None, "{path}");
    }
}

#[test]
fn every_refusal_has_its_own_code() {
    for refusal in MacRefusal::ALL {
        assert_eq!(MacRefusal::from_code(refusal.code()), Some(refusal));
    }
    assert_eq!(MacRefusal::from_code("accepted"), None);
}

#[test]
fn the_callers_file_can_change_after_the_copy_was_made() {
    struct Rewrite(PathBuf);
    impl Check for Rewrite {
        fn archive(&self, _: &mut File, _: &str, _: &str) -> Result<(), MacRefusal> {
            let mut callers = File::options().write(true).truncate(true).open(&self.0).unwrap();
            callers.write_all(b"something else").map_err(|_| MacRefusal::BadArchive)
        }
        fn bundle(&self, app: &Path, _: &str, _: &str) -> Result<(), MacRefusal> {
            assert_eq!(fs::read(app.join("Contents/MacOS/app")).unwrap(), b"new");
            Ok(())
        }
    }
    let place = Place::new();
    let check = Rewrite(place.root.path().join("download"));
    assert!(place.prepare(&good(), &check).is_ok());
}
