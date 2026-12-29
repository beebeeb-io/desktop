//! The Mac rules against a signing inspector that is told what is wrong with each bundle: the refusals, each with
//! its own code. What only a really signed and notarised app can show (the requirement texts against Security.framework)
//! is not shown here.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use crate::mac_bundle::{BundleInfo, Check, Inspect, MacRefusal, check_archive, check_bundle_with, requirement_text};
use crate::testkit::{TestKey, darwin_artifact_name, version};

const APP: &str = "io.beebeeb.app";
const APPEX: &str = "io.beebeeb.app.FileProvider";

/// A signed Mac archive on disk and its signature.
fn archive(key: &TestKey, bytes: &[u8], file: &str) -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("Beebeeb.app.tar.gz");
    fs::write(&path, bytes).expect("archive");
    let signature = key.sign(bytes, 1_800_000_000, file);
    (dir, path, signature)
}

#[test]
fn a_changed_archive_another_key_and_another_artefact_are_bad_archive() {
    let (key, other) = (TestKey::generate(), TestKey::generate());
    let (_dir, path, signature) = archive(&key, b"archive bytes", &darwin_artifact_name("0.9.3"));
    let open = || File::open(&path).expect("open");
    // The control, so that the refusals below are of the change alone.
    assert_eq!(check_archive(&open(), &signature, &key.public()), Ok(()));
    assert_eq!(
        check_archive(&open(), &signature, &other.public()),
        Err(MacRefusal::BadArchive)
    );
    assert_eq!(
        check_archive(&open(), "not a signature", &key.public()),
        Err(MacRefusal::BadArchive)
    );
    // A really signed file that is not a Mac archive.
    let windows = key.sign(b"archive bytes", 1_800_000_000, "Beebeeb_0.9.3_x64-setup.exe");
    assert_eq!(
        check_archive(&open(), &windows, &key.public()),
        Err(MacRefusal::BadArchive)
    );
    fs::write(&path, b"archive bytez").expect("change");
    assert_eq!(
        check_archive(&open(), &signature, &key.public()),
        Err(MacRefusal::BadArchive)
    );
}

/// The whole file is judged, wherever the handle's cursor was left.
#[test]
fn a_read_handle_is_judged_from_the_start() {
    use std::io::Read as _;
    let key = TestKey::generate();
    let (_dir, path, signature) = archive(&key, b"archive bytes", &darwin_artifact_name("0.9.3"));
    let mut file = File::open(&path).expect("open");
    file.read_to_end(&mut Vec::new()).expect("read");
    assert_eq!(check_archive(&file, &signature, &key.public()), Ok(()));
}

/// An unpacked app, and what the system would say about it: everything holds except what `fails` lists.
struct Unpacked {
    dir: tempfile::TempDir,
    fails: Vec<(&'static str, Check)>,
    identifier: &'static str,
    offered: &'static str,
}

impl Unpacked {
    fn honest() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::create_dir_all(
            dir.path()
                .join("Beebeeb.app/Contents/PlugIns/BeebeebFileProvider.appex"),
        )
        .expect("app");
        Self {
            dir,
            fails: Vec::new(),
            identifier: APP,
            offered: "0.9.3",
        }
    }

    fn app(&self) -> PathBuf {
        self.dir.path().join("Beebeeb.app")
    }

    fn judge(&self, installed: &str) -> Result<(), MacRefusal> {
        check_bundle_with(self, &self.app(), version(installed))?
            .as_offered(version("0.9.3"))
            .map(|_| ())
    }
}

impl Inspect for Unpacked {
    fn passes(&self, bundle: &Path, check: Check) -> bool {
        let which = if bundle.ends_with("Beebeeb.app") {
            "app"
        } else {
            "appex"
        };
        !self.fails.contains(&(which, check))
    }

    fn info(&self, _app: &Path) -> Option<BundleInfo> {
        Some(BundleInfo {
            identifier: self.identifier.to_string(),
            version: self.offered.to_string(),
        })
    }
}

fn refused_when(fails: &[(&'static str, Check)]) -> Result<(), MacRefusal> {
    let mut app = Unpacked::honest();
    app.fails = fails.to_vec();
    app.judge("0.9.2")
}

#[test]
fn the_honest_app_passes_and_is_the_one_named() {
    let app = Unpacked::honest();
    let checked = check_bundle_with(&app, &app.app(), version("0.9.2")).expect("passes");
    assert_eq!(
        (checked.path(), checked.version()),
        (app.app().as_path(), version("0.9.3"))
    );
}

#[test]
fn an_unsigned_or_changed_app_or_extension_is_bad_signature() {
    // Unsigned, changed, ad hoc and development-signed code all fail the Developer ID requirement.
    for which in ["app", "appex"] {
        assert_eq!(
            refused_when(&[
                (which, Check::DeveloperId),
                (which, Check::Team),
                (which, Check::Notarised)
            ]),
            Err(MacRefusal::BadSignature),
            "{which}"
        );
    }
}

#[test]
fn another_team_on_the_app_or_the_extension_is_wrong_team() {
    for which in ["app", "appex"] {
        assert_eq!(
            refused_when(&[(which, Check::Team)]),
            Err(MacRefusal::WrongTeam),
            "{which}"
        );
    }
}

#[test]
fn another_identifier_is_wrong_identifier() {
    assert_eq!(
        refused_when(&[("app", Check::Identifier(APP))]),
        Err(MacRefusal::WrongIdentifier),
        "signed as another"
    );
    assert_eq!(
        refused_when(&[("appex", Check::Identifier(APPEX))]),
        Err(MacRefusal::WrongIdentifier)
    );
    let mut app = Unpacked::honest();
    app.identifier = "io.beebeeb.app.test";
    assert_eq!(
        app.judge("0.9.2"),
        Err(MacRefusal::WrongIdentifier),
        "Info.plist says another"
    );
}

#[test]
fn an_app_that_is_not_notarised_is_refused() {
    assert_eq!(
        refused_when(&[("app", Check::Notarised)]),
        Err(MacRefusal::NotNotarised)
    );
}

#[test]
fn a_same_or_older_version_is_not_newer() {
    let app = Unpacked::honest();
    assert_eq!(app.judge("0.9.3"), Err(MacRefusal::NotNewer), "same");
    assert_eq!(app.judge("0.10.0"), Err(MacRefusal::NotNewer), "older");
}

#[test]
fn ten_comes_after_nine() {
    let over = |offered: &'static str, installed: &str| {
        let mut app = Unpacked::honest();
        app.offered = offered;
        check_bundle_with(&app, &app.app(), version(installed)).map(|checked| checked.version())
    };
    assert_eq!(over("0.9.10", "0.9.9"), Ok(version("0.9.10")));
    assert_eq!(over("0.9.9", "0.9.10"), Err(MacRefusal::NotNewer));
}

#[test]
fn a_version_that_is_not_the_offered_one_or_is_unreadable_is_refused() {
    let mut app = Unpacked::honest();
    app.offered = "0.9.4";
    assert_eq!(
        app.judge("0.9.2"),
        Err(MacRefusal::BadArchive),
        "newer, but not what was offered"
    );
    app.offered = "0.9";
    assert_eq!(app.judge("0.9.2"), Err(MacRefusal::BadArchive));
}

#[test]
fn a_missing_extension_is_refused_even_though_it_also_breaks_the_seal() {
    let mut app = Unpacked::honest();
    fs::remove_dir(app.app().join("Contents/PlugIns/BeebeebFileProvider.appex")).expect("remove");
    app.fails = vec![("app", Check::DeveloperId)];
    assert_eq!(app.judge("0.9.2"), Err(MacRefusal::BadArchive));
}

/// A link is not the copy that would be installed: what it points at can change after it was judged.
#[cfg(unix)]
#[test]
fn a_linked_app_or_extension_is_bad_archive() {
    let app = Unpacked::honest();
    let link = app.dir.path().join("Linked.app");
    std::os::unix::fs::symlink(app.app(), &link).expect("link");
    assert_eq!(
        check_bundle_with(&app, &link, version("0.9.2")).map(|_| ()),
        Err(MacRefusal::BadArchive)
    );
    let appex = app.app().join("Contents/PlugIns/BeebeebFileProvider.appex");
    fs::rename(&appex, app.dir.path().join("elsewhere.appex")).expect("move");
    std::os::unix::fs::symlink(app.dir.path().join("elsewhere.appex"), &appex).expect("link");
    assert_eq!(app.judge("0.9.2"), Err(MacRefusal::BadArchive));
}

/// Off a Mac there is nothing to ask: the public check refuses.
#[cfg(not(target_os = "macos"))]
#[test]
fn without_a_mac_nothing_passes() {
    let app = Unpacked::honest();
    assert_eq!(
        crate::mac_bundle::check_bundle(&app.app(), version("0.9.2")).map(|_| ()),
        Err(MacRefusal::ServiceUnavailable)
    );
}

#[test]
fn the_requirements_name_our_team_and_identifiers() {
    assert_eq!(
        requirement_text(Check::Team),
        "certificate leaf[subject.OU] = \"R8352WDJJR\""
    );
    assert_eq!(
        requirement_text(Check::Identifier(APP)),
        "identifier \"io.beebeeb.app\""
    );
    assert_eq!(requirement_text(Check::Notarised), "notarized");
    assert_eq!(
        requirement_text(Check::DeveloperId),
        "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
         and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
    );
}

#[test]
fn every_refusal_has_its_own_stable_code() {
    let codes = [
        "bad_archive",
        "bad_signature",
        "wrong_team",
        "wrong_identifier",
        "not_notarised",
        "not_newer",
        "not_writable",
        "translocated",
        "disk_image",
        "swap_failed",
        "no_space",
        "stuck",
        "service_unavailable",
    ];
    assert_eq!(MacRefusal::ALL.map(MacRefusal::code), codes);
    for refusal in MacRefusal::ALL {
        assert_eq!(MacRefusal::from_code(refusal.code()), Some(refusal));
    }
    assert_eq!(MacRefusal::from_code("ok"), None);
}
