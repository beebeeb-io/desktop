//! The Mac app's install service: it replaces the installed app with an update, which the sandboxed app cannot.
//!
//! Bundled as the app's XPC service `Contents/XPCServices/<app id>.update-install.xpc`, without sandbox and without
//! entitlements. The app calls [`client::install`]; the service's `main` calls [`serve`] with the check that decides
//! whether an update may be trusted. This crate makes no trust decision of its own: what ships is given
//! [`shipped_check`], the updater crate's rules (`beebeeb_updater::mac_bundle`) with the key built into the service.
//! The service asks them itself, whatever the app checked before.
//!
//! What happens, and who does it:
//!
//! 1. The app sends the archive as an open file, its signature text and the offered version. Never a path or a target:
//!    the service replaces the app it sits in. Only that app, signed by our team, is answered.
//! 2. The service copies the archive into a private folder beside the installed app, has the copy checked, unpacks it
//!    there and has the unpacked app checked ([`stage`]). Any refusal goes back to the app, which still runs; the
//!    folder is removed and nothing else was touched.
//! 3. It starts itself once more in a session of its own (the finisher), answers [`Accepted`], and the app quits.
//! 4. The finisher waits for that, swaps the two apps in one step and starts the new one with `--updated-from`
//!    ([`finish`]). A copy the person opened in the meantime counts as that start. The old copy goes only once the new
//!    one runs; if it does not, what still runs of it is ended, and the old one is swapped back and started with
//!    `--update-refused`. When it cannot be swapped back, or the system does not say whether the new one runs, the old
//!    one is started from the folder beside the app, which then stays until the installed app's next update.
//!
//! Why a finisher: measured on macOS 26.6.2 (board/evidence/drive-mac-093/service-proof.md in the workspace), an app's
//! service gets SIGTERM about a second after the app has gone and is killed 5 s after that, open transaction or not.
//! Starting an app took up to 11 s there. A child in its own session is left alone.

mod archive;
pub mod finish;
#[cfg(target_os = "macos")]
mod mac;
pub mod stage;
mod sys;

pub use beebeeb_updater::MacRefusal;
#[cfg(target_os = "macos")]
pub use mac::{client, serve};

use std::fs::File;
use std::path::Path;

use beebeeb_updater::{PublicKey, Version, check_archive, check_bundle};

/// Our Apple Developer team: the only one whose app the service answers, and whose service the app asks.
pub const TEAM_ID: &str = "R8352WDJJR";

/// What the service's identifier adds to its app's.
pub const SERVICE_SUFFIX: &str = ".update-install";

/// The launch arguments the app is started with afterwards.
pub const UPDATED_FROM: &str = "--updated-from";
pub const UPDATE_REFUSED: &str = "--update-refused";

/// What the app asks for.
#[derive(Debug)]
pub struct Request {
    /// The downloaded archive (`.tar.gz` holding the one app), open for reading.
    pub archive: File,
    /// The archive's signature, as the manifest gives it.
    pub signature: String,
    /// The version the manifest offered.
    pub version: String,
}

/// The update is checked and ready. It is installed as soon as the app has quit, which it has to do within
/// [`finish::QUIT_BOUND`]; after that the update is dropped and the installed app stays as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub version: String,
}

/// The trust decision, handed to [`serve`]. Both questions are asked about the service's own private copy, never about
/// something the app can still change.
pub trait Check: Send + Sync {
    /// Asked before a byte is unpacked: is this archive the one the signature covers, for this version?
    fn archive(&self, archive: &mut File, signature: &str, offered: &str) -> Result<(), MacRefusal>;
    /// Asked before anything is replaced: may `app` take the place of the installed version, and is it `offered`?
    fn bundle(&self, app: &Path, installed: &str, offered: &str) -> Result<(), MacRefusal>;
}

/// The check of the binary that ships.
pub fn shipped_check() -> impl Check + 'static {
    UpdaterRules
}

/// The updater crate's rules, in the order it gives them.
struct UpdaterRules;

impl Check for UpdaterRules {
    fn archive(&self, archive: &mut File, signature: &str, _: &str) -> Result<(), MacRefusal> {
        // The signature does not name the version: `bundle` holds the unpacked app to the offered one.
        let key = PublicKey::updater_v2().map_err(|_| MacRefusal::ServiceUnavailable)?;
        check_archive(archive, signature, &key)
    }
    fn bundle(&self, app: &Path, installed: &str, offered: &str) -> Result<(), MacRefusal> {
        let installed = Version::parse(installed).ok_or(MacRefusal::ServiceUnavailable)?;
        let offered = Version::parse(offered).ok_or(MacRefusal::BadArchive)?;
        check_bundle(app, installed)?.as_offered(offered).map(drop)
    }
}

/// A version as it may stand in a launch argument and a message: nothing but the characters a version has.
pub(crate) fn is_version(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_digit())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}

#[cfg(test)]
mod tests;
