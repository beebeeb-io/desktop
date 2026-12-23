//! Whether a new Mac app may be installed. The only home of those trust decisions: the install service asks, and
//! writes nothing it was not told it may. No words for people here; each refusal has a stable code.
//!
//! In order: [`check_archive`] (the downloaded archive is the one our updater key signed), then, on the unpacked
//! app, [`check_bundle`] and [`CheckedBundle::as_offered`]. The bundle rules must judge the copy that will be
//! installed, never an earlier one: unpack into a folder only the installer writes, check there, and move exactly
//! [`CheckedBundle::path`] into place.

// Off a Mac the bundle rules are reached by the tests only.
#![cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]

use std::fs::{self, File};
use std::io::{Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use crate::signature::{PublicKey, Signature};
use crate::version::Version;

/// The Apple team every part of the app is signed by.
const TEAM: &str = "R8352WDJJR";
const APP_IDENTIFIER: &str = "io.beebeeb.app";
const EXTENSION_IDENTIFIER: &str = "io.beebeeb.app.FileProvider";
/// The File Provider extension, inside the app.
const EXTENSION_PATH: &str = "Contents/PlugIns/BeebeebFileProvider.appex";

/// Why a new app is not installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacRefusal {
    /// The archive is not the signed one (changed, another key, not a Mac archive), or what it unpacks to is not
    /// the offered app: a part is missing or is a link, or its version is not the offered one.
    BadArchive,
    /// The app or its extension has no intact Developer ID signature: unsigned, changed, ad hoc, or a development one.
    BadSignature,
    WrongTeam,
    WrongIdentifier,
    NotNotarised,
    /// Not newer than the installed app.
    NotNewer,
    NotWritable,
    Translocated,
    DiskImage,
    SwapFailed,
    /// The disk is full.
    NoSpace,
    /// The old version could not be put back in its place, or nobody knows whether the new one runs: the old one is
    /// started from beside the app.
    Stuck,
    ServiceUnavailable,
}

impl MacRefusal {
    pub const ALL: [MacRefusal; 13] = [
        Self::BadArchive,
        Self::BadSignature,
        Self::WrongTeam,
        Self::WrongIdentifier,
        Self::NotNotarised,
        Self::NotNewer,
        Self::NotWritable,
        Self::Translocated,
        Self::DiskImage,
        Self::SwapFailed,
        Self::NoSpace,
        Self::Stuck,
        Self::ServiceUnavailable,
    ];

    /// The stable code: what crosses to the service and back, and follows `--update-refused`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::BadArchive => "bad_archive",
            Self::BadSignature => "bad_signature",
            Self::WrongTeam => "wrong_team",
            Self::WrongIdentifier => "wrong_identifier",
            Self::NotNotarised => "not_notarised",
            Self::NotNewer => "not_newer",
            Self::NotWritable => "not_writable",
            Self::Translocated => "translocated",
            Self::DiskImage => "disk_image",
            Self::SwapFailed => "swap_failed",
            Self::NoSpace => "no_space",
            Self::Stuck => "stuck",
            Self::ServiceUnavailable => "service_unavailable",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|refusal| refusal.code() == code)
    }
}

/// The archive's minisign signature (a manifest's `signature` field) against the trusted key, over the whole of the
/// open file, and it must be a signature of a Mac archive. The file's position is moved.
pub fn check_archive(mut file: &File, signature: &str, key: &PublicKey) -> Result<(), MacRefusal> {
    let refused = |_| MacRefusal::BadArchive;
    let signature = Signature::from_base64(signature).map_err(refused)?;
    file.seek(SeekFrom::Start(0)).map_err(|_| MacRefusal::BadArchive)?;
    signature.verify_reader(key, file).map_err(refused)?;
    // The signed name, trusted only now that it verified: a signed Windows installer or manifest is not an app.
    if signature.file.ends_with(".app.tar.gz") {
        Ok(())
    } else {
        Err(MacRefusal::BadArchive)
    }
}

/// An app that passed every rule of [`check_bundle`]. Only this module makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedBundle {
    path: PathBuf,
    version: Version,
}

impl CheckedBundle {
    /// The copy that was judged, and so the one to install.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn version(&self) -> Version {
        self.version
    }

    /// The last rule: the app is the version that was offered. Call it before installing.
    pub fn as_offered(self, offered: Version) -> Result<Self, MacRefusal> {
        if self.version == offered {
            Ok(self)
        } else {
            Err(MacRefusal::BadArchive)
        }
    }
}

/// Every rule an unpacked app passes before it replaces the installed one, except that it is the offered version
/// ([`CheckedBundle::as_offered`]). Off a Mac nothing can be asked, so nothing passes.
pub fn check_bundle(app_dir: &Path, installed_version: Version) -> Result<CheckedBundle, MacRefusal> {
    #[cfg(target_os = "macos")]
    {
        check_bundle_with(&system::System, app_dir, installed_version)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app_dir, installed_version);
        Err(MacRefusal::ServiceUnavailable)
    }
}

/// One question about the code signature of a bundle. Each holds only for a signature that is also intact,
/// nested code included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    DeveloperId,
    Team,
    Identifier(&'static str),
    Notarised,
}

/// The question in Apple's code requirement language.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn requirement_text(check: Check) -> String {
    match check {
        // Apple's chain, the Developer ID intermediate and the Developer ID Application leaf.
        Check::DeveloperId => "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
                               and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
            .to_string(),
        Check::Team => format!("certificate leaf[subject.OU] = \"{TEAM}\""),
        Check::Identifier(identifier) => format!("identifier \"{identifier}\""),
        Check::Notarised => "notarized".to_string(),
    }
}

/// What the app's `Info.plist` says.
pub(crate) struct BundleInfo {
    pub identifier: String,
    pub version: String,
}

/// What the rules need to know about a bundle: the Mac's answers, or a test's.
pub(crate) trait Inspect {
    fn passes(&self, bundle: &Path, check: Check) -> bool;
    fn info(&self, app: &Path) -> Option<BundleInfo>;
}

/// A real directory, not a link to one.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn check_signature(system: &impl Inspect, bundle: &Path, identifier: &'static str) -> Result<(), MacRefusal> {
    for (check, refusal) in [
        (Check::DeveloperId, MacRefusal::BadSignature),
        (Check::Team, MacRefusal::WrongTeam),
        (Check::Identifier(identifier), MacRefusal::WrongIdentifier),
    ] {
        if !system.passes(bundle, check) {
            return Err(refusal);
        }
    }
    Ok(())
}

pub(crate) fn check_bundle_with(
    system: &impl Inspect,
    app_dir: &Path,
    installed_version: Version,
) -> Result<CheckedBundle, MacRefusal> {
    // Presence first: a removed extension also breaks the app's seal, and would be reported as that.
    let extension = app_dir.join(EXTENSION_PATH);
    let parents = extension.ancestors().take_while(|dir| *dir != app_dir);
    if !is_real_dir(app_dir) || !parents.into_iter().all(is_real_dir) {
        return Err(MacRefusal::BadArchive);
    }
    check_signature(system, app_dir, APP_IDENTIFIER)?;
    check_signature(system, &extension, EXTENSION_IDENTIFIER)?;
    if !system.passes(app_dir, Check::Notarised) {
        return Err(MacRefusal::NotNotarised);
    }
    // Read after the signature held: the signature covers Info.plist.
    let info = system.info(app_dir).ok_or(MacRefusal::BadArchive)?;
    if info.identifier != APP_IDENTIFIER {
        return Err(MacRefusal::WrongIdentifier);
    }
    let version = Version::parse(&info.version).ok_or(MacRefusal::BadArchive)?;
    if version <= installed_version {
        return Err(MacRefusal::NotNewer);
    }
    Ok(CheckedBundle {
        path: app_dir.to_path_buf(),
        version,
    })
}

/// Security.framework and the bundle's `Info.plist`. Every failure to ask is a "no".
#[cfg(target_os = "macos")]
mod system {
    use std::path::Path;

    use core_foundation::url::CFURL;
    use security_framework::os::macos::code_signing::{Flags, SecRequirement, SecStaticCode};

    use super::{BundleInfo, Check, Inspect, requirement_text};

    pub(super) struct System;

    impl Inspect for System {
        fn passes(&self, bundle: &Path, check: Check) -> bool {
            let Some(url) = CFURL::from_path(bundle, true) else {
                return false;
            };
            let Ok(code) = SecStaticCode::from_path(&url, Flags::NONE) else {
                return false;
            };
            let Ok(requirement) = requirement_text(check).parse::<SecRequirement>() else {
                return false;
            };
            // What `codesign --verify --deep --strict --all-architectures` checks.
            let flags = Flags::CHECK_ALL_ARCHITECTURES | Flags::CHECK_NESTED_CODE | Flags::STRICT_VALIDATE;
            code.check_validity(flags, &requirement).is_ok()
        }

        fn info(&self, app: &Path) -> Option<BundleInfo> {
            let plist = plist::Value::from_file(app.join("Contents/Info.plist")).ok()?;
            let text = |key: &str| Some(plist.as_dictionary()?.get(key)?.as_string()?.to_string());
            Some(BundleInfo {
                identifier: text("CFBundleIdentifier")?,
                version: text("CFBundleShortVersionString")?,
            })
        }
    }
}
