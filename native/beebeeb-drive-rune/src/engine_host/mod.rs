//! The bridge between the engine crate and the native shell's trait system.
//!
//! [`open::open`] is the start path: it makes the one engine handle of this process, for the identity this
//! binary was built as (`shell::identity::engine_identity`, the only place the native app asks for it).
//! `LiveEngine` wraps that handle and implements `EngineActions`. `EngineSignInSource` ([`signin`]) implements
//! `SignInSource`: one worker runs the blocking engine calls and delivers results through a channel. `EngineDriveSource` implements `DriveSource` on the handle's local state, with the engine's own
//! view models. `EngineTraySource` ([`tray`]) is the flyout's. Every type is generic over the credential
//! stores, so a test runs the same code on stores in memory; the app uses the platform's.
//!
//! No per-app name is spelled here: the sync folder, the settings file and the state folder come from the
//! identity the handle was opened with.
//!
//! Secrets: the password, codes and master key arrive as `&str` from a secure `TextEdit`
//! (wiped on drop) and go into the engine call as `Zeroizing<String>`, then nowhere else: not
//! into the element tree, not into a label, not into a log line, not into the feedback mode's
//! capture. The engine events that cross to the UI use the redacting `Debug`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use beebeeb_engine::app::{CredentialStores, Engine, LocalStateRefused};
use beebeeb_engine::drive_v2::DriveError;
use beebeeb_engine::drive_v2::model;
use beebeeb_engine::engine_status::EngineStatusView;
use beebeeb_engine::file_ops;
use beebeeb_engine::host::{EngineEvent, HostMessage, PauseState};
use beebeeb_engine::identity::EngineIdentity;
use beebeeb_engine::signin::gate::{
    GateState as EngineGate, NextAfterSignIn as EngineNext, SignInProblem as EngineProblem,
};
use beebeeb_engine::state_db::StateDb;
use beebeeb_engine::sync_view::Start;

use crate::frames::files::source::{
    self as files_source, Account, ActionError, Change, Counts, Details, FilesSource, StorageSplit,
};
use crate::frames::signin::source::{GateState, NextAfterSignIn, PhraseProblem, SignInProblem, TwoFactorProblem};
use crate::shell::actions::{self, EngineActions};
use crate::shell::app::{GateState as ShellGate, Session};
use crate::shell::instance::ProfileHolder;
use crate::shell::tray::TrayInputs;
use crate::source::{DriveItem, DriveSource, Listing, SourceError, StorageSummary};

pub mod account;
mod app_lock;
mod away;
pub(crate) mod lock_log;
pub mod finder_prompt;
pub mod finder_setup;
mod drive_errors;
use drive_errors::{map_drive_err, map_new_file_err};
pub mod backups;
// Backups' "Other devices" and "Delete this backup" (`backups::EngineBackupsSource` delegates to it).
pub mod backups_devices;
#[cfg(test)]
mod binding_tests;
pub mod drive_previews;
pub mod drive_settings;
pub(crate) mod macos_downloaded;
pub mod files;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(test), allow(dead_code))] // the card is not wired into the Windows app yet
pub mod found_while_paused;
#[cfg(any(target_os = "macos", test))]
pub mod kept_folders;
#[cfg(test)]
mod files_case_twins_tests;
#[cfg(all(test, target_os = "macos"))]
mod files_edits_mac_tests;
mod files_conflicts;
mod files_downloads;
mod files_facts;
mod files_item_of;
mod files_pins;
#[cfg(test)]
mod files_item_of_tests;
mod files_launch;
mod files_link;
#[cfg(test)]
mod files_open_with_tests;
mod files_places;
mod files_preview;
mod files_trash;
mod files_uploads;
mod files_versions;
#[cfg(test)]
mod files_window_support;
pub mod guide;
mod launcher;
mod open_folder;
// The Windows Hello prompt of the lock screen, behind one seam.
pub mod hello;
// An item's read-only Preview over Trash (from Beebeeb only) and Shared (`item_preview`).
pub mod item_preview;
// The player's bytes: the engine's range reader for the session of the press (`media`).
pub mod media;
// Files only you can open in a shared folder: the one notice per batch (DW-0531) and its click.
pub mod notifications;
mod new_app_note;
// An Office document's confined renderer: one helper per document, every answer checked (`office_host`).
pub mod office_host;
#[cfg(test)]
mod office_host_tests;
pub mod open;
// The copies Open made for other apps go after 7 days (`open_copies`); a Mac makes none.
#[cfg(not(target_os = "macos"))]
mod open_copies;
// DW-1562's Open With: one lock around every process the app starts (#460 F11), and the apps Windows reports.
pub(crate) mod launch;
#[cfg(test)]
mod launch_tests;
pub(crate) mod open_with_apps;
pub mod passkeys;
pub mod photos;
#[allow(dead_code)]
mod preview_upgrade;
pub mod search;
pub mod settings;
pub mod shared;
pub mod signin;
mod stamp;
pub mod sync;
#[cfg(test)]
pub(crate) mod tests;
pub mod this_pc;
pub mod thumb_repair;
pub mod thumbs;
pub mod trash;
// The first run's steps that have an engine function behind them (`setup`).
pub mod setup;
pub mod tray;
// An open file: its facts from the local state, its content decrypted in memory (`viewer`).
pub mod viewer;
// "Save a copy…" and "Download to…": a copy of one file at a place the person chose (`shell::viewer_save`; Photos reuses it).
pub mod save_copy;

pub use signin::EngineSignInSource;
pub use sync::EngineGlobalSource;
pub use tray::EngineTraySource;

// ---------------------------------------------------------------------------
// Gate / type mapping (one place, never a name or a path)
// ---------------------------------------------------------------------------

fn map_gate_shell(g: EngineGate) -> ShellGate {
    match g {
        EngineGate::Ready => ShellGate::Ready,
        EngineGate::SignedOut => ShellGate::SignedOut,
        // Both lock levels close the window's gate; which one holds is the sign-in source's word
        // (`map_gate_signin`), and the lock screens are drawn from it (`frames::signin::lock`).
        EngineGate::ScreenLocked | EngineGate::Locked => ShellGate::Locked,
        EngineGate::NeedsRecoveryPhrase => ShellGate::NeedsRecoveryPhrase,
        EngineGate::NoPlan => ShellGate::NoPlan,
        EngineGate::KeyStoreUnavailable => ShellGate::KeyStoreUnavailable,
    }
}

fn map_gate_signin(g: EngineGate) -> GateState {
    match g {
        EngineGate::Ready => GateState::Ready,
        EngineGate::SignedOut => GateState::SignedOut,
        EngineGate::ScreenLocked => GateState::Locked,
        EngineGate::Locked => GateState::VaultClosed,
        EngineGate::NeedsRecoveryPhrase => GateState::NeedsRecoveryPhrase,
        EngineGate::NoPlan => GateState::NoPlan,
        EngineGate::KeyStoreUnavailable => GateState::KeyStoreUnavailable,
    }
}

fn map_next(n: EngineNext) -> NextAfterSignIn {
    match n {
        EngineNext::Drive => NextAfterSignIn::Drive,
        EngineNext::RecoveryPhrase => NextAfterSignIn::RecoveryPhrase,
        EngineNext::TwoFactor => NextAfterSignIn::TwoFactor,
        EngineNext::Reauthenticated => NextAfterSignIn::Reauthenticated,
        EngineNext::AccountMismatch => NextAfterSignIn::AccountMismatch,
    }
}

fn map_problem(p: EngineProblem) -> SignInProblem {
    match p {
        EngineProblem::Invalid => SignInProblem::Invalid,
        EngineProblem::LockedHint => SignInProblem::LockedHint,
        EngineProblem::Offline => SignInProblem::Offline,
        EngineProblem::Unreachable => SignInProblem::Unreachable,
        EngineProblem::RateLimited { seconds } => SignInProblem::RateLimited { seconds },
        EngineProblem::StaleKey => SignInProblem::StaleKey,
        EngineProblem::Other => SignInProblem::Other,
    }
}

/// The engine answers a failed second factor with one of its own sentences (`gate::two_factor_error`); the
/// screen wants the kind. By the exact sentence: an answer this does not know is `Other`, never "wrong code".
fn two_factor_problem(words: &str) -> TwoFactorProblem {
    use beebeeb_engine::signin::gate;
    if words == gate::WRONG_2FA_CODE {
        TwoFactorProblem::WrongCode
    } else if words == gate::TWO_FACTOR_EXPIRED {
        TwoFactorProblem::Expired
    } else if words == gate::two_factor_error("offline") {
        TwoFactorProblem::Offline
    } else if words == gate::two_factor_error("unreachable") {
        TwoFactorProblem::Unreachable
    } else if words == gate::two_factor_error("rate_limited") {
        TwoFactorProblem::RateLimited
    } else {
        TwoFactorProblem::Other
    }
}

/// The same for the twelve words (`gate::phrase_error`). "The phrase is right, sync did not start" is not a
/// wrong phrase.
fn phrase_problem(words: &str) -> PhraseProblem {
    use beebeeb_engine::signin::gate;
    if words == gate::WRONG_PHRASE {
        PhraseProblem::WrongPhrase { bad_word: None }
    } else if words == gate::TOO_MANY_PHRASE_TRIES {
        PhraseProblem::TooManyTries
    } else if words == gate::phrase_error("offline") {
        PhraseProblem::Offline
    } else if words == gate::phrase_error("unreachable") {
        PhraseProblem::Unreachable
    } else {
        PhraseProblem::Other
    }
}

fn log(message: impl AsRef<str>) {
    eprintln!("beebeeb engine_host: {}", message.as_ref());
    tracing::info!("{}", message.as_ref());
}

// ---------------------------------------------------------------------------
// OS integration: open a file or folder, reveal in Explorer/Finder
//
// SECURITY: file names are ATTACKER-controlled (a shared folder's owner names
// the files). Nothing here routes a path through cmd.exe, PowerShell, bash or
// any shell. On Windows, `ShellExecuteW` takes the path as one wide string,
// never a command line. On macOS/Linux, `Command::new("open"/"xdg-open").arg`
// passes it as a single argv entry, never through a shell. The app chooser (`choose_app`) takes the path as one
// wide string in a struct field, the same way.
//
// Every start below holds the launch lock (`launch`, #460 F11): no other start can inherit a helper's pipe ends.
// ---------------------------------------------------------------------------

/// Open a file or folder with the OS's default handler. Never passes the path
/// through a shell interpreter. `still` is asked inside the launch lock, right before the start: `false` (the
/// press's session moved on) starts nothing.
fn open_path(path: &std::path::Path, still: &dyn Fn() -> bool) -> Result<(), files_source::ActionError> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        // SAFETY: ShellExecuteW is called with valid null-terminated wide strings. The function
        // returns a value > 32 on success. No shell interpretation of the path occurs.
        let result = launch::locked(|| {
            still().then(|| unsafe {
                windows_sys::Win32::UI::Shell::ShellExecuteW(
                    std::ptr::null_mut(),
                    verb.as_ptr(),
                    wide.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                )
            })
        })
        .ok_or(files_source::ActionError::Unavailable)?;
        if (result as usize) <= 32 {
            return Err(files_source::ActionError::Failed);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // No child `open` on a Mac (a child loses the URL's scope): the bridge's NSWorkspace opens the Finder
        // location the press registered for this path (`macos_fp::open`). Dm-87: Finder setup is waited for first,
        // outside the launch lock.
        macos_wait_for_setup(still)?;
        launch::locked(|| still().then(|| macos_start(path))).ok_or(files_source::ActionError::Unavailable)??;
    }
    #[cfg(target_os = "linux")]
    {
        // `xdg-open` on Linux: the path is passed as a single argv element, not through a shell.
        launch::locked(|| still().then(|| std::process::Command::new("xdg-open").arg(path).spawn()))
            .ok_or(files_source::ActionError::Unavailable)?
            .map_err(|_| files_source::ActionError::Failed)?;
    }
    Ok(())
}

/// Whether the system has an app for the kind of this file (`open_file` step 2). Windows asks the file association
/// of the extension; the other systems cannot say cheaply, and their `open` / `xdg-open` handles the rest.
fn has_default_app(path: &std::path::Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        let Some(ext) = path.extension() else { return false };
        let dotted: Vec<u16> = std::ffi::OsStr::new(".")
            .encode_wide()
            .chain(ext.encode_wide())
            .chain(std::iter::once(0))
            .collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let mut out = [0u16; 520];
        let mut len = out.len() as u32;
        // SAFETY: valid null-terminated wide strings and a buffer of `len` u16s; the call writes at most `len`.
        // ASSOCF_INIT_IGNOREUNKNOWN (0x400): no answer for a kind Windows does not know. ASSOCSTR_EXECUTABLE (2).
        let hr = unsafe {
            windows_sys::Win32::UI::Shell::AssocQueryStringW(
                0x400,
                2,
                dotted.as_ptr(),
                verb.as_ptr(),
                out.as_mut_ptr(),
                &mut len,
            )
        };
        hr == 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.extension().is_some()
    }
}

/// Windows' "Open with" chooser for this file, on a thread of its own (the dialog is modal for the thread that
/// shows it: never the window's). `OAIF_EXEC`: the app picked opens the file; no `OAIF_ALLOW_REGISTRATION`, so
/// the chooser cannot change the PC's default app. `Ok`: the thread started. Every other system: not there.
///
/// The launch lock is held for the whole call: the chooser starts the app picked INSIDE `SHOpenWithDialog`, and the
/// call has no point between "picked" and "started" where the lock could be taken. So while the chooser is open,
/// every other start of the app (a helper, Open, Show in File Explorer) waits until it closes. A chooser that waited
/// for another one opens only while `still()` holds once the lock is taken (the press's session).
fn choose_app(
    path: &std::path::Path,
    still: impl Fn() -> bool + Send + 'static,
) -> Result<(), files_source::ActionError> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        use windows_sys::Win32::UI::Shell::{OAIF_EXEC, OPENASINFO, SHOpenWithDialog};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        std::thread::Builder::new()
            .name("files-open-with".into())
            .spawn(move || {
                // SAFETY: COM is initialised on this thread and uninitialised before it ends (only when the
                // initialisation succeeded); `wide` is NUL-ended and outlives the call, `pcszClass` is null.
                unsafe {
                    let com = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
                    let info = OPENASINFO {
                        pcszFile: wide.as_ptr(),
                        pcszClass: std::ptr::null(),
                        oaifInFlags: OAIF_EXEC,
                    };
                    let _ = launch::locked(|| still().then(|| SHOpenWithDialog(std::ptr::null_mut(), &info)));
                    if com >= 0 {
                        CoUninitialize();
                    }
                }
            })
            .map(|_| ())
            .map_err(|_| files_source::ActionError::Failed)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (path, still);
        Err(files_source::ActionError::NotOnThisSystem)
    }
}

/// The one raw argument explorer.exe is given to select `path`: `/select,"<path>"`, the path always quoted.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn explorer_select_arg(path: &std::path::Path) -> String {
    format!("/select,\"{}\"", path.display())
}

#[cfg(test)]
mod explorer_select_tests {
    use super::explorer_select_arg;
    use std::path::Path;

    #[test]
    fn the_path_is_quoted_inside_the_select_argument() {
        assert_eq!(
            explorer_select_arg(Path::new("C:\\Users\\Jo Doe\\Beebeeb\\my folder\\r\u{e9}sum\u{e9} \u{4e2d}.pdf")),
            "/select,\"C:\\Users\\Jo Doe\\Beebeeb\\my folder\\r\u{e9}sum\u{e9} \u{4e2d}.pdf\""
        );
        assert_eq!(explorer_select_arg(Path::new(r"C:\a\b.txt")), "/select,\"C:\\a\\b.txt\"");
    }
}

/// macOS: opens or reveals the Finder location the press registered for `path` (the File Provider's URL, never the
/// path). The launch lock is held, the bridge gate is not.
#[cfg(target_os = "macos")]
fn macos_start(path: &std::path::Path) -> Result<(), files_source::ActionError> {
    // 12-14: a place no press registered is not the File Provider's: an address, or a local folder or file of the
    // app's own (a kept folder, the licence notice). It ended as "macOS reports no location" and nothing opened.
    if !crate::shell::platform::macos::macos_fp::open::is_registered(path) {
        return macos_start_plain(path);
    }
    crate::shell::platform::macos::macos_fp::open::start_registered(path).map_err(|failure| {
        // Dm-84: the system's domain and code go to the log (RC15 dropped them: "Couldn't open" with nothing to read).
        tracing::warn!("{}", macos_start_failure_line(&failure));
        files_source::ActionError::Failed
    })
}

/// A place that is not a Finder (File Provider) item, through `NSWorkspace` (no child process, sandbox-safe): one of
/// the app's own addresses opens in its app; a folder opens in Finder; a file is shown in Finder, selected (it is
/// never started: only the Files list's own open, which checks the kind first, starts a file). Anything else is
/// refused and said in the log by its kind, never by its path.
#[cfg(target_os = "macos")]
fn macos_start_plain(path: &std::path::Path) -> Result<(), files_source::ActionError> {
    use crate::shell::platform::macos_open_url;
    let opened = match path.to_str() {
        Some(address) if macos_open_url::is_openable(address) => signin::open_web_page(address).is_ok(),
        _ if path.is_dir() => macos_open_url::open_folder(path),
        _ if path.is_file() => macos_open_url::reveal_file(path),
        _ => {
            tracing::warn!("files: the open failed: nothing is at that place on this Mac");
            return Err(files_source::ActionError::Failed);
        }
    };
    if opened {
        Ok(())
    } else {
        tracing::warn!("files: the open failed: macOS did not open the place");
        Err(files_source::ActionError::Failed)
    }
}

/// Dm-87: a Files-list open or reveal waits for Finder setup as a whole (every attempt), on the launch worker and
/// outside the launch lock, before macOS is asked for the item's place. RC16: a double-click during setup logged
/// "macOS reports no location". The press being over starts nothing; a setup that ended or stayed slow lets the open
/// go on and say what it finds.
#[cfg(target_os = "macos")]
fn macos_wait_for_setup(still: &dyn Fn() -> bool) -> Result<(), files_source::ActionError> {
    use open_with_apps::mac::{Failure, wait_for_finder};
    match wait_for_finder(still) {
        Err(Failure::Moved) => Err(files_source::ActionError::Unavailable),
        Err(Failure::SetupSlow) => {
            tracing::warn!("files: Finder was not set up in time; the open goes on");
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The log line of a failed Finder open or reveal: which refusal it was, and for the system's its domain and code
/// (with the underlying one). Never the system's text, a path or an id.
#[cfg(target_os = "macos")]
fn macos_start_failure_line(failure: &crate::shell::platform::macos::macos_fp::open::OpenFailure) -> String {
    use crate::shell::platform::macos::macos_fp::open::OpenFailure;
    match failure {
        OpenFailure::Shared => "files: the open failed: a shared item opens in the web app".into(),
        OpenFailure::NotKnown => "files: the open failed: no row for the item on this Mac".into(),
        OpenFailure::NoLocation => "files: the open failed: macOS reports no location".into(),
        OpenFailure::Bridge(error) => match &error.underlying {
            Some(under) => format!(
                "files: the open failed: domain={} code={} (underlying domain={} code={})",
                error.domain, error.code, under.domain, under.code
            ),
            None => format!("files: the open failed: domain={} code={}", error.domain, error.code),
        },
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_start_tests {
    use super::*;
    use crate::shell::platform::macos::macos_fp::open::OpenFailure;
    use beebeeb_engine::finder_setup::error::{FpError, FpErrorCode};

    /// Dm-84: a failed open keeps the system's domain and code for the log, not only "Couldn't open".
    #[test]
    fn macos_start_keeps_the_error_code() {
        let mut error = FpError::new("NSCocoaErrorDomain", 256, "text that is never logged");
        assert_eq!(
            macos_start_failure_line(&OpenFailure::Bridge(error.clone())),
            "files: the open failed: domain=NSCocoaErrorDomain code=256"
        );
        error.underlying = Some(FpErrorCode {
            domain: "NSOSStatusErrorDomain".into(),
            code: -10673,
        });
        let line = macos_start_failure_line(&OpenFailure::Bridge(error));
        assert!(line.ends_with("(underlying domain=NSOSStatusErrorDomain code=-10673)"));
        assert!(!line.contains("never logged"), "{line}");
        assert!(macos_start_failure_line(&OpenFailure::NoLocation).contains("no location"));
    }

    /// 12-14: a place no press registered (a support draft, a kept folder, a file the app wrote) is opened through
    /// the workspace. Before, it reached the File Provider registry and ended as "macOS reports no location".
    #[test]
    fn a_place_that_is_not_a_finder_item_opens_through_the_workspace() {
        use crate::shell::platform::macos_open_url::{FOLDERS, REVEALED};
        let draft = "mailto:support@beebeeb.io?subject=Support%20bundle";
        assert_eq!(macos_start(std::path::Path::new(draft)), Ok(()));
        assert_eq!(signin::OPENED.with(|o| o.borrow().clone()), vec![draft.to_string()]);

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(macos_start(dir.path()), Ok(()));
        assert_eq!(FOLDERS.with(|f| f.borrow().clone()), vec![dir.path().to_path_buf()]);

        let file = dir.path().join("kept.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(macos_start(&file), Ok(()));
        assert_eq!(REVEALED.with(|r| r.borrow().clone()), vec![file.clone()]);

        // Nothing there, and an address the opener does not take: refused, nothing asked of the system.
        assert_eq!(macos_start(&dir.path().join("gone")), Err(files_source::ActionError::Failed));
        assert_eq!(
            macos_start(std::path::Path::new("file:///etc/hosts")),
            Err(files_source::ActionError::Failed)
        );
        assert_eq!(FOLDERS.with(|f| f.borrow().len()), 1);
        assert_eq!(REVEALED.with(|r| r.borrow().len()), 1);
    }

    /// A registered place still goes to the File Provider (and never to the workspace's plain opener).
    #[test]
    fn a_registered_place_is_still_the_file_providers() {
        use crate::shell::platform::macos::macos_fp::open;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registered-by-a-press");
        std::fs::create_dir(&path).unwrap();
        open::register_item(&path, "an-item-id");
        assert!(open::is_registered(&path));
        assert!(!open::is_registered(dir.path()));
    }

    unsafe extern "C" {
        /// `packaging/macos/FileProviderBridge.m`: the rule of the Files list's open (0 = opened, -1 = refused).
        fn beebeeb_open_outcome(answered: i32, handed: i32, has_error: i32, ran_before: i32, runs_now: i32) -> i32;
    }

    /// Dm-84 (83's rule, RC15's .eps): an app that is launched with the file opens it, also when its launch takes
    /// longer than the bridge's 5 s; only an error with no app, or a silence with nothing started, is "Couldn't open".
    #[test]
    fn a_launch_that_completes_after_five_seconds_is_opened() {
        // SAFETY: a pure function of five integers.
        let outcome = |a, h, e, before, now| unsafe { beebeeb_open_outcome(a, h, e, before, now) };
        // No answer in 5 s, the app was started with the file: opened.
        assert_eq!(outcome(0, 0, 0, 0, 1), 0);
        // No answer and the app ran before: nothing shows it opened.
        assert_eq!(outcome(0, 0, 0, 1, 1), -1);
        assert_eq!(outcome(0, 0, 0, 0, 0), -1, "no answer, nothing started");
        // The app was handed the file and the system also answered an error.
        assert_eq!(outcome(1, 1, 1, 0, 0), 0);
        assert_eq!(outcome(1, 0, 1, 0, 0), -1, "an error and no app");
        assert_eq!(outcome(1, 1, 0, 1, 0), 0, "a plain answer");
    }
}

/// Reveal a file or folder in File Explorer / Finder / Files. Never passes the
/// path through a shell interpreter. `still`: as [`open_path`]'s.
fn reveal_in_file_explorer(path: &std::path::Path, still: &dyn Fn() -> bool) -> Result<(), files_source::ActionError> {
    #[cfg(target_os = "windows")]
    {
        // `explorer.exe /select,"<path>"`: the process is started directly via `CreateProcessW`, no shell in
        // between. explorer.exe parses its own command line, so the argument is passed raw (std would quote the
        // whole `/select,<path>` element when the path has a space, and explorer opens with nothing selected).
        use std::os::windows::process::CommandExt;
        let select = explorer_select_arg(path);
        launch::locked(|| still().then(|| std::process::Command::new("explorer.exe").raw_arg(select).spawn()))
            .ok_or(files_source::ActionError::Unavailable)?
            .map_err(|_| files_source::ActionError::Failed)?;
    }
    #[cfg(target_os = "macos")]
    {
        macos_wait_for_setup(still)?;
        launch::locked(|| still().then(|| macos_start(path))).ok_or(files_source::ActionError::Unavailable)??;
    }
    #[cfg(target_os = "linux")]
    {
        // Open the parent folder.
        if let Some(parent) = path.parent() {
            launch::locked(|| still().then(|| std::process::Command::new("xdg-open").arg(parent).spawn()))
                .ok_or(files_source::ActionError::Unavailable)?
                .map_err(|_| files_source::ActionError::Failed)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// LiveEngine: EngineActions on the real engine
// ---------------------------------------------------------------------------

/// The real engine behind the shell's `EngineActions`.
pub struct LiveEngine<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    /// The identity the handle was opened with: the settings file and the suggested sync folder are its.
    identity: &'static EngineIdentity,
    /// What the engine reported since the last look. Drained on every refresh, so the queue never grows; the
    /// shell reads the state it needs from the handle itself.
    messages: Mutex<mpsc::Receiver<HostMessage>>,
    /// The engine's last report of itself, folded from the messages by [`LiveEngine::drain`] ([`fold`]): one
    /// value, never a list. The b and the flyout read it; whoever drains first moves it for both.
    status: Mutex<EngineStatusView>,
    /// One start at a time, and the name of the folder it asked for ([`sync::StartWorker`]).
    starts: sync::StartWorker,
    /// M11: the folder a lost sync folder's unsent files are in, and the one where files that can't be read stayed, once the
    /// card about them opened.
    kept_folders: Mutex<Vec<std::path::PathBuf>>,
    /// Whether this PC still has its first run to do. Not due until the app's start reads it
    /// ([`LiveEngine::wire_first_run`]): a handle nobody wired never shows one.
    first_run: Arc<setup::FirstRun>,
    /// The menu's and the tray's Open in File Explorer start here, never on the window's thread (R-OW1).
    launcher: launcher::Launcher,
    /// win-35: where the gate has been in this run, to tell a sign-in from the app opening on a stored session.
    sign_in_watch: Mutex<SignInWatch>,
}

/// win-35: whether the window showed the sign-in in this run (the next Ready is then a sign-in, also after the app
/// was reopened signed out). The app opening on a stored session never shows it.
#[derive(Default)]
struct SignInWatch {
    signed_out_seen: bool,
}

impl<C: CredentialStores> LiveEngine<C> {
    pub fn new(opened: &open::Opened<C>, messages: mpsc::Receiver<HostMessage>) -> Self {
        Self {
            engine: opened.engine.clone(),
            identity: opened.identity,
            messages: Mutex::new(messages),
            status: Mutex::new(EngineStatusView::default()),
            starts: {
                let engine = opened.engine.clone();
                sync::StartWorker::telling(move || engine.wake_host())
            },
            kept_folders: Mutex::default(),
            first_run: Arc::default(),
            launcher: launcher::Launcher::default(),
            sign_in_watch: Mutex::default(),
        }
    }

    /// [`EngineActions::keep_aside_and_switch`] on the start worker, by either answer of the engine.
    fn keep_aside(
        &self,
        keep: fn(
            &Engine<C>,
            std::path::PathBuf,
        ) -> Result<beebeeb_engine::account_binding::DiscardDone, beebeeb_engine::account_binding::DiscardRefused>,
    ) -> Result<(), actions::ActionError> {
        let folder = setup::refused_folder(&*self.engine, &self.first_run);
        let (engine, name, first_run) = (self.engine.clone(), self.starts.folder(), self.first_run.clone());
        self.starts
            .ask(move || match keep(&engine, folder.clone()) {
                Ok(done) => {
                    tracing::info!(kept = done.kept, "keep aside: done");
                    // S14: in a first run this was the start that worked.
                    if done.start == Ok(beebeeb_engine::app::SyncStart::Started) {
                        finder_setup::after_a_start();
                        setup::note_started_in(&*engine, &first_run, folder);
                    }
                }
                Err(why) => {
                    tracing::warn!(?why, "keep aside: nothing was moved");
                    sync::start_sync_now(&engine, &name, &first_run);
                }
            })
            .map(|_| ())
            .map_err(|_| actions::ActionError::Failed("could not start a thread".into()))
    }

    /// win-35: a sign-in (the sign-in form was shown in this run), with the sync folder gone: the first run's folder step asks
    /// for a folder (the lost one is let go of first, nothing is deleted). Never at the app's start, where the
    /// refusal modal offers the same way out. On a thread of its own (the disk and the engine's turn).
    fn note_gate(&self, gate: &ShellGate) {
        let sign_in = {
            let mut watch = self.sign_in_watch.lock().unwrap_or_else(PoisonError::into_inner);
            match gate {
                ShellGate::SignedOut => {
                    watch.signed_out_seen = true;
                    false
                }
                ShellGate::Ready | ShellGate::FirstRun => std::mem::take(&mut watch.signed_out_seen),
                _ => false,
            }
        };
        if sign_in {
            let (engine, first_run) = (self.engine.clone(), self.first_run.clone());
            // Its own thread: the start worker drops a request while one start runs, and this must not be dropped. The
            // engine's turn orders it with that start.
            let _ = std::thread::Builder::new()
                .name("lost-folder".into())
                .spawn(move || setup::reopen_after_sign_in_without_folder(&*engine, &first_run));
        }
    }

    /// At the app's start, before the window's first frame: read whether this PC still has its first run to do
    /// (the settings file, once). From then on a session that is signed in and unlocked shows the first-run steps
    /// until they end ([`EngineActions::session`]).
    pub fn wire_first_run(&self) {
        self.first_run.read(&*self.engine);
    }

    /// At the app's start on Windows, once: from then on the old copies Open made for other apps are removed
    /// (`open_copies`). A Mac makes none, so nothing starts there.
    pub fn start_open_copies(&self) {
        #[cfg(not(target_os = "macos"))]
        open_copies::start();
    }

    /// macOS: the app's start of the Finder setup (domain reconcile, lifecycle events). Not part of the Windows
    /// first run: `shell::run` calls it on its own, once, for the instance that is the app.
    pub fn start_finder_setup(&self) {
        finder_setup::start(self.engine.clone(), self.identity);
        // Dm-91: an older build's Open left decrypted copies in the temp folder; a Mac keeps none.
        #[cfg(target_os = "macos")]
        remove_open_copies(&std::env::temp_dir());
        // Dm-75: the rows' marks are Finder's real state; a list that changed draws them again.
        #[cfg(target_os = "macos")]
        {
            let engine = self.engine.clone();
            macos_downloaded::finder_state::set_wake(move || engine.wake_host());
        }
    }

    /// What the first-run source asks of the shell: the one start path, the folder opener, the start-at-login
    /// entry and the gate's flag.
    pub fn setup_hooks(self: &Arc<Self>, platform: Arc<dyn crate::shell::platform::Platform>) -> setup::Hooks
    where
        C: 'static,
    {
        // dc-167: the account switcher reaches this handle (installed once; a second call changes nothing).
        crate::frames::account::switcher::install(self.clone());
        let live = self.clone();
        setup::Hooks {
            start_sync: Arc::new(move || live.start_sync().is_ok()),
            open_folder: |folder| open_path(folder, &|| true).is_ok(),
            platform,
            first_run: self.first_run.clone(),
            explorer_step: cfg!(target_os = "windows"),
            look_later: {
                let engine = self.engine.clone();
                Arc::new(move |after| {
                    let engine = engine.clone();
                    let _ = std::thread::Builder::new()
                        .name("first-run-look".into())
                        .spawn(move || {
                            std::thread::sleep(after);
                            engine.wake_host();
                        });
                })
            },
        }
    }

    /// Takes everything the engine queued, folds the engine's reports of itself into the status ([`fold`]) and
    /// drops the rest. Returns how many messages there were (a test reads it).
    pub fn drain(&self) -> usize {
        let messages = self.messages.lock().unwrap_or_else(PoisonError::into_inner);
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        let mut count = 0;
        for message in messages.try_iter() {
            fold(&mut status, &message);
            if let HostMessage::Notice(notice) = &message {
                notifications::show(notice);
            }
            count += 1;
        }
        count
    }

    /// The engine's last report of itself, as the last drain left it. Empty (`state` "") before the first.
    pub fn status_view(&self) -> EngineStatusView {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Where this app syncs: the folder the settings name, else the identity's own suggestion (never another
    /// app's folder: the engine refuses a folder registered to another provider, `sync_root_owner`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn sync_root(&self) -> Result<PathBuf, String> {
        let config = beebeeb_engine::config::DesktopConfig::load_for(self.identity)?;
        Ok(config
            .sync_root
            .unwrap_or_else(|| beebeeb_engine::config::default_sync_root_suggestion(self.identity)))
    }
}

/// dc-167: the account switcher's calls, forwarded to the handle (`app::account_switch`). Run off the window's thread.
impl<C: CredentialStores + 'static> crate::frames::account::switcher::Switcher for LiveEngine<C> {
    fn accounts(&self) -> Vec<crate::frames::account::switcher::Listed> {
        self.engine
            .accounts_on_this_pc()
            .into_iter()
            .map(|account| crate::frames::account::switcher::Listed {
                email: account.email.unwrap_or_else(|| "Account".to_string()),
                id: account.user_id,
                current: account.current,
            })
            .collect()
    }

    /// The switch, then sync starts for the account it came to (its start clears the previous account's local data,
    /// and an unsent file of it is offered "Discard and switch" by the sync-off banner). A gate that is not open
    /// (the account's own app lock) starts nothing here: its unlock does.
    fn switch_to(&self, id: &str) -> Result<(), String> {
        refuse_over_unsaved_window()?;
        let switched = leaving_finder(|| self.engine.switch_account(id));
        switched.map_err(|why| self.refused_switch(why))?;
        let _ = self.start_sync();
        Ok(())
    }

    fn add_another(&self) -> Result<(), String> {
        refuse_over_unsaved_window()?;
        leaving_finder(|| self.engine.add_another_account()).map_err(|why| self.refused_switch(why))
    }

    fn sign_out(&self, id: &str) -> Result<(), String> {
        self.engine.sign_out_parked_account(id).map_err(|why| why.words().to_string())
    }

    fn keeps_unsaved(&self, id: &str) -> bool {
        self.engine.keeps_unsaved_aside(id)
    }

    fn wake_window(&self) {
        self.engine.wake_host();
    }
}

impl<C: CredentialStores + 'static> LiveEngine<C> {
    /// The words of a refused switch. One refused for unsaved changes may have stopped sync already (they were typed
    /// while it ran): that starts again; a sync that still runs stays as it is.
    fn refused_switch(&self, why: beebeeb_engine::app::SwitchRefused) -> String {
        if why == beebeeb_engine::app::SwitchRefused::UnsavedEdits {
            let _ = self.start_sync();
        }
        why.words().to_string()
    }
}

/// macOS: a switch and an add leave this account, so its Finder location goes first, as at a sign-out (macOS keeps what
/// it never handed over). `leave` then moves the session, and the session as it is after it says what follows: the
/// location comes back for the account that is signed in now, also when nothing was moved. Elsewhere only `leave` runs.
fn leaving_finder<T>(leave: impl FnOnce() -> T) -> T {
    if cfg!(target_os = "macos") && finder_setup::sign_out().is_err() {
        // Never the reason: it can name a place. The next account's start asks for the removal again.
        tracing::warn!("account switch: the Finder removal was not confirmed");
    }
    let left = leave();
    finder_setup::session_changed();
    left
}

/// A switch and an add leave this session, and the engine only counts the office editors: the window's own answer
/// covers the text editor too.
fn refuse_over_unsaved_window() -> Result<(), String> {
    if crate::frames::viewers::unsaved_guard::window_holds() {
        return Err(beebeeb_engine::app::SwitchRefused::UnsavedEdits.words().to_string());
    }
    Ok(())
}

/// Sync anyway on `engine`: the lift is asked, then a tick wakes to apply it. Shared by the tray and Settings.
pub(crate) fn sync_anyway_now<C: CredentialStores>(engine: &beebeeb_engine::app::Engine<C>) {
    beebeeb_engine::power::sync_anyway();
    engine.retry_first_list();
}

/// What the tray reads of one message. The engine's report of itself (`engine-status`) goes into `view` as the
/// engine's own listener folds it (`EngineStatusView::apply`), and so does the pause switch's `paused`. The resume
/// switch's `idle` says nothing about a check (it is not a report of one), so it empties the state: not known
/// until the next report, never "up to date". Every other message is dropped. Nothing of a message is logged.
fn fold(view: &mut EngineStatusView, message: &HostMessage) {
    match message {
        HostMessage::Event(EngineEvent::Status(status)) => {
            if let Ok(payload) = serde_json::to_value(status) {
                view.apply(&payload);
            }
        }
        HostMessage::Event(EngineEvent::PauseChanged(change)) => {
            let state = match change.state {
                PauseState::Paused => "paused",
                PauseState::Idle => "",
            };
            view.apply(&serde_json::json!({ "state": state }));
        }
        _ => {}
    }
}

impl<C: CredentialStores> EngineActions for LiveEngine<C> {
    /// The gate from the handle's view (read without waiting: the UI thread asks it on every frame).
    fn session(&self) -> Session {
        self.drain();
        let gate = match map_gate_shell(self.engine.view().gate) {
            // Signed in and unlocked, and this PC has not had its first run: its steps, not the main window.
            ShellGate::Ready if self.first_run.due() => ShellGate::FirstRun,
            gate => gate,
        };
        self.note_gate(&gate);
        // Whose session: the email is known from the stored session at start, the user id only once the
        // server named it in this run. One of them, always the same one for one account in one run.
        let account = self
            .engine
            .account_email()
            .or_else(|| self.engine.user_id())
            .unwrap_or_default();
        Session::of(gate, account)
    }

    fn plan_pending(&self) -> bool {
        self.engine.view().plan_pending
    }

    /// On a worker: the ask waits for the server.
    fn check_plan_again(&self) {
        let engine = self.engine.clone();
        on_worker("plan-check", move || {
            engine.recheck_gate();
            engine.wake_host();
        });
    }

    /// The b's inputs: the session from the handle, the engine's state from its last report while it runs
    /// ([`fold`]; the flyout reads the same report). Not running is the b's "not syncing"; running, before a
    /// finished check, its "checking": "up to date" only after the engine reported a finished check.
    fn tray_inputs(&self) -> TrayInputs {
        self.drain();
        sync::tray_inputs_of(&self.engine.view(), &self.status_view())
    }

    fn pause_sync(&self) -> Result<(), actions::ActionError> {
        self.engine.pause().map_err(actions::ActionError::Failed)
    }

    fn resume_sync(&self) -> Result<(), actions::ActionError> {
        self.engine.resume().map_err(actions::ActionError::Failed)
    }

    /// The engine lifts its metered or battery-saver hold until the connection changes, and its next tick runs now
    /// (the whole-tick wake that Try again on the first list uses). Never waits.
    fn sync_anyway(&self) -> Result<(), actions::ActionError> {
        sync_anyway_now(&self.engine);
        Ok(())
    }

    fn open_in_file_explorer(&self) -> Result<(), actions::ActionError> {
        let path = open_folder::beebeeb_folder(&self.engine)
            .map_err(|_| actions::ActionError::NotAvailable("sync is not running"))?;
        #[cfg(target_os = "macos")]
        if let Some(line) = crate::shell::platform::macos::macos_fp::open::not_ready_line(&finder_setup::view()) {
            return Err(actions::ActionError::NotAvailable(line));
        }
        #[cfg(target_os = "macos")]
        crate::shell::platform::macos::macos_fp::open::register_location(&path);
        let asked = self
            .launcher
            .open_for(&self.engine, open_path, path, "the folder did not open");
        asked.map_err(|()| actions::ActionError::Failed("the Beebeeb folder did not open".to_string()))
    }

    fn profile_holder(&self) -> Option<ProfileHolder> {
        None
    }

    /// Asks the engine to start, on a `start-sync` worker, one at a time (contract §4.3): the engine's start blocks
    /// (it binds the local data and, on Windows, registers the folder) and this is called from the window's thread.
    /// `Ok` means "asked"; the view says where the start got to, and a refusal opens the modal. Without a session
    /// nothing is asked.
    fn start_sync(&self) -> Result<(), actions::ActionError> {
        if !sync::may_start(self.engine.view().gate) {
            return Err(actions::ActionError::NotAvailable("not signed in and unlocked"));
        }
        let (engine, folder, first_run) = (self.engine.clone(), self.starts.folder(), self.first_run.clone());
        self.starts
            .ask(move || {
                sync::start_sync_now(&engine, &folder, &first_run);
                if engine.view().start == beebeeb_engine::sync_view::Start::Running {
                    finder_setup::after_a_start();
                }
            })
            .map(|_| ())
            .map_err(|_| actions::ActionError::Failed("could not start a thread".into()))
    }

    fn sync_refusal(&self) -> Option<crate::frames::global::sync_off::SyncOff> {
        // Said once the worker is done, which wakes the window: until then the view can already hold the refusal while
        // the word about what could not be kept is still to come, and a card is shown once per attempt.
        if self.starts.busy() {
            return None;
        }
        // What the engine kept while it ran is told on the same card.
        use beebeeb_engine::app::LostFolderWord::{NotKept, Unreadable};
        if !matches!(self.engine.lost_folder_word(), Some(NotKept | Unreadable(_)))
            && beebeeb_engine::engine_bridge::take_unsent_was_kept()
        {
            self.engine.recall_lost_folder_word();
        }
        let refusal = sync::sync_refusal(&self.engine.view(), self.starts.folder_name());
        let off = sync::with_lost_folder_word(refusal, self.engine.lost_folder_word());
        sync::with_finders_folder(off, finder_setup::untold_folder())
    }

    /// dc-111: what "Discard and switch" would lose, in the folder the refused start asked for (the settings' folder,
    /// else the suggestion, as `setup_folder::start_now` picks it). The engine's own ask rides along as the token.
    fn discard_ask(&self) -> Result<crate::frames::signin::discard_switch::Ask, actions::ActionError> {
        use setup::SetupEngine as _;
        let folder = self.engine.settings_folder().ok().flatten().unwrap_or_else(|| self.engine.suggested_folder());
        let ask = self
            .engine
            .discard_and_switch_ask(&folder)
            .map_err(|why| actions::ActionError::Failed(format!("{why:?}")))?;
        Ok(crate::frames::signin::discard_switch::Ask {
            files: ask.files,
            names: ask.names.clone(),
            token: Arc::new(ask),
        })
    }

    /// dc-111: discard exactly the shown ask and switch, on the start worker (the engine copies files, then starts).
    /// A refused discard changed nothing; a plain start then follows, so the refusal modal opens again with the truth.
    fn discard_and_switch(&self, ask: crate::frames::signin::discard_switch::Ask) -> Result<(), actions::ActionError> {
        use setup::SetupEngine as _;
        let Ok(ask) = ask.token.downcast::<beebeeb_engine::account_binding::DiscardAsk>() else {
            return Err(actions::ActionError::NotAvailable("not this engine's ask"));
        };
        let folder = self.engine.settings_folder().ok().flatten().unwrap_or_else(|| self.engine.suggested_folder());
        let (engine, name, first_run) = (self.engine.clone(), self.starts.folder(), self.first_run.clone());
        self.starts
            .ask(move || match engine.discard_and_switch(&ask, folder) {
                Ok(done) => tracing::info!(kept = done.kept, "discard and switch: done"),
                Err(why) => {
                    tracing::warn!(?why, "discard and switch: nothing was removed");
                    sync::start_sync_now(&engine, &name, &first_run);
                }
            })
            .map(|_| ())
            .map_err(|_| actions::ActionError::Failed("could not start a thread".into()))
    }

    /// dc-RC-b: the previous account's leftover files move beside the folder the refused start asked for, and the
    /// start follows, on the start worker (the engine copies files). A refused move changed nothing in the sync
    /// folder; a plain start then follows, so the refusal modal opens again with the truth.
    fn keep_aside_and_switch(&self) -> Result<(), actions::ActionError> {
        self.keep_aside(Engine::keep_aside_and_switch)
    }

    /// The same, without the files the card named as unreadable (macOS).
    fn keep_the_rest_and_switch(&self) -> Result<(), actions::ActionError> {
        self.keep_aside(Engine::keep_the_rest_and_switch)
    }

    /// M11: the card about a lost folder's changes, or about files macOS kept, opened: it is told, its folders kept for the
    /// button.
    fn lost_folder_told(&self) {
        if let Some(beebeeb_engine::app::LostFolderWord::Kept(kept)) = self.engine.lost_folder_word() {
            *self.kept_folders.lock().unwrap_or_else(PoisonError::into_inner) =
                kept.folder.into_iter().chain(kept.in_place_folder).collect();
            self.engine.forget_lost_folder_word();
        } else if let Some(folder) = finder_setup::untold_folder() {
            *self.kept_folders.lock().unwrap_or_else(PoisonError::into_inner) = vec![folder.into()];
            finder_setup::folder_told();
        }
    }

    /// M11: on a thread of its own (Explorer's start can wait).
    fn show_kept_folder(&self) -> Result<(), actions::ActionError> {
        let folders = self.kept_folders.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if folders.is_empty() {
            return Err(actions::ActionError::NotAvailable("no kept folder"));
        }
        std::thread::Builder::new()
            .name("kept-folder".into())
            .spawn(move || {
                for folder in &folders {
                    if open_path(folder, &|| true).is_err() {
                        tracing::warn!("the folder of the kept files was not opened");
                    }
                }
            })
            .map(|_| ())
            .map_err(|_| actions::ActionError::Failed("could not start a thread".into()))
    }

    /// win-35: "Make a new folder" on the start worker (see `setup::make_new_after_loss`).
    fn make_new_sync_folder(&self) -> Result<(), actions::ActionError> {
        let (engine, name, first_run) = (self.engine.clone(), self.starts.folder(), self.first_run.clone());
        self.starts
            .ask(move || setup::make_new_after_loss(&*engine, &name, &first_run))
            .map(|_| ())
            .map_err(|_| actions::ActionError::Failed("could not start a thread".into()))
    }

    /// win-35: "Choose another folder" on the start worker (see `setup::choose_another_after_loss`).
    fn choose_another_sync_folder(&self) -> Result<(), actions::ActionError> {
        let (engine, name, first_run) = (self.engine.clone(), self.starts.folder(), self.first_run.clone());
        self.starts
            .ask(move || setup::choose_another_after_loss(&*engine, &name, &first_run))
            .map(|_| ())
            .map_err(|_| actions::ActionError::Failed("could not start a thread".into()))
    }

    /// Quit never waits on the engine for long (RC44: 11 minutes frozen behind a gap-recovery re-snapshot that has no
    /// await point to cancel at). The stop runs on its own thread; the UI thread waits at most [`QUIT_STOP_BUDGET`], then
    /// the quit goes on. A re-snapshot cut by the exit is not marked done (the request is cleared only after a finished
    /// bootstrap), so the next launch runs it again.
    fn stop_for_quit(&self) {
        let engine = self.engine.clone();
        let started = std::time::Instant::now();
        let done = bounded(QUIT_STOP_BUDGET, move || {
            // First: the stop may outlast the budget, and the next start must not take this quit for a failed list.
            engine.forget_running_list();
            let _ = engine.stop_for_quit();
        });
        let ms = started.elapsed().as_millis() as u64;
        eprintln!("beebeeb shell: quit: engine stop {} after {ms} ms", if done { "done" } else { "still running, quitting anyway" });
        // In the log file too (written unbuffered, so it is there when the process ends right after).
        tracing::info!(done, ms, "quit: engine stop");
    }

    /// Sync starts again as at the app's start; a stop that outlived the quit's budget ends first (the engine's own turn).
    fn resume_after_cancelled_quit(&self) {
        if self.start_sync().is_err() {
            log("sync was not started after a shutdown that did not go on");
        }
    }

    /// The away lock: the engine compares and locks (`engine_host/away.rs`).
    fn away_job(&self, seen: actions::Away) -> Option<actions::AwayJob> {
        Some(away::job(&self.engine, seen))
    }

    fn screen_open(&self) -> bool {
        away::screen_open(&self.engine)
    }

    fn screen_lock_holds(&self) -> bool {
        away::holds_across_screen_lock(&self.engine)
    }

    fn log_app_lock(&self) {
        // The setting is read from this PC's credential store, which may wait on the system: off the window's thread.
        let engine = self.engine.clone();
        on_worker("app-lock-log", move || app_lock::log_decision(&engine));
    }

    /// The wake cover's sign-in path: the vault's lock (key out of memory), whose way back is the password.
    /// Off the UI thread: the lock waits for the engine's writes and its stop (like `signin.rs`'s worker).
    fn lock_vault_now(&self) {
        let engine = self.engine.clone();
        on_worker("lock-vault", move || {
            // The reconciler holds first, so no check starts an engine after the lock (no-op off a Mac).
            finder_setup::lock();
            let _ = engine.lock();
            engine.wake_host();
        });
    }
}

/// How long the UI thread waits for the engine's stop at quit.
const QUIT_STOP_BUDGET: std::time::Duration = std::time::Duration::from_millis(600);

/// Runs `job` on its own thread and waits at most `budget` for it. True: it finished in time.
fn bounded(budget: std::time::Duration, job: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let started = std::thread::Builder::new().name("quit-stop".into()).spawn(move || {
        job();
        let _ = done.send(());
    });
    started.is_ok() && finished.recv_timeout(budget).is_ok()
}

/// Runs `job` on its own named thread; the caller never waits for it. A thread that cannot start is logged.
fn on_worker(name: &str, job: impl FnOnce() + Send + 'static) {
    if std::thread::Builder::new().name(name.into()).spawn(job).is_err() {
        log("a worker did not start");
    }
}

#[cfg(test)]
mod bounded_tests {
    use std::time::{Duration, Instant};

    /// A stop that never ends (a re-snapshot inside non-async code) must not hold the quit past the budget.
    /// Mutant: call the job inline in `bounded` -> red (the test thread blocks for 30 s).
    #[test]
    fn a_long_stop_returns_within_the_budget() {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let t = Instant::now();
        let done = super::bounded(Duration::from_millis(300), move || {
            let _ = gate.recv_timeout(Duration::from_secs(30));
        });
        let took = t.elapsed();
        eprintln!("quit stop test: returned after {} ms (budget 300 ms)", took.as_millis());
        assert!(!done);
        assert!(took < Duration::from_secs(2));
        drop(release);
    }

    #[test]
    fn a_quick_stop_reports_done() {
        assert!(super::bounded(Duration::from_secs(2), || {}));
    }
}

#[cfg(test)]
mod worker_tests {
    use std::sync::mpsc;
    use std::time::Duration;

    /// The wake cover's Sign in must not hold the UI thread while the engine locks.
    /// Mutant: call the job inline in `on_worker` -> red (the caller blocks on the job's own gate).
    #[test]
    fn on_worker_returns_before_the_job_finishes_and_runs_it_elsewhere() {
        let (release, gate) = mpsc::channel::<()>();
        let (done, finished) = mpsc::channel();
        let caller = std::thread::current().id();
        super::on_worker("test-worker", move || {
            gate.recv().unwrap();
            done.send(std::thread::current().id()).unwrap();
        });
        assert!(finished.try_recv().is_err(), "the caller got back while the job still waits");
        release.send(()).unwrap();
        let ran_on = finished.recv_timeout(Duration::from_secs(5)).expect("the job ran");
        assert_ne!(ran_on, caller);
    }
}

// ---------------------------------------------------------------------------
// EngineDriveSource: DriveSource on the handle's local state
// ---------------------------------------------------------------------------

/// The handle's local state as a `DriveSource`: the same view models (`drive_v2::model`) and the same row
/// mapping as the read-only `source_engine::EngineSource`. Names in a synced `state.db` are the decrypted ones
/// the engine stored; nothing here logs them.
pub struct EngineDriveSource<C: CredentialStores> {
    engine: Arc<Engine<C>>,
}

impl<C: CredentialStores> EngineDriveSource<C> {
    pub fn new(engine: Arc<Engine<C>>) -> Self {
        Self { engine }
    }
}

/// What the window says for a local state that is not handed out: local data that is not provably this account's
/// has its own words; everything else (signed out, locked, nothing synced yet, unreadable) is "cannot be read".
/// Never an empty folder.
fn source_error(refused: LocalStateRefused) -> SourceError {
    if refused.not_this_accounts() {
        SourceError::NotThisAccounts
    } else {
        SourceError::Unreadable
    }
}

impl<C: CredentialStores> DriveSource for EngineDriveSource<C> {
    /// This PC's copy of the list holds nothing about sharing (`source_engine::item`).
    fn knows_shares(&self) -> bool {
        false
    }

    /// The whole folder, name ascending, with its crumbs from the root. Before the first sync there is no local
    /// state: that, a folder that is gone and a database that cannot be read are errors, never an empty folder.
    fn list(&self, folder_id: Option<&str>) -> Result<Listing, SourceError> {
        let sync_root = self.engine.sync_root().ok();
        let started = std::time::Instant::now();
        let read = |db: &StateDb| -> Result<Listing, DriveError> {
            // Milliseconds and a count only: never a name or an id. `open_ms`: the time until the account-bound state was handed out.
            let open_ms = started.elapsed().as_millis();
            // mac-267: rows, marks, places and crumbs in one hold of the state's connection. A row whose place on
            // this PC is another item's is marked: its presses on disk are refused.
            let read = model::folder_read(db, folder_id, sync_root.as_deref())?;
            let path: Vec<_> = read.crumbs.into_iter().map(crate::source_engine::crumb).collect();
            let folder = path.last().cloned().ok_or(DriveError::NotFound)?;
            eprintln!(
                "beebeeb files: folder read parts rows={} open_ms={open_ms} children_ms={} places_ms={} crumbs_ms={}",
                read.rows.len(),
                read.children_ms,
                read.places_ms,
                read.crumbs_ms
            );
            tracing::info!(
                rows = read.rows.len(),
                open_ms = open_ms as u64,
                children_ms = read.children_ms as u64,
                places_ms = read.places_ms as u64,
                crumbs_ms = read.crumbs_ms as u64,
                "files: folder read parts"
            );
            Ok(Listing {
                folder,
                path,
                items: read.rows.into_iter().map(crate::source_engine::item).collect(),
            })
        };
        // The account-bound handle (task 2488): a state that is not the signed-in account's answers nothing, and
        // an answer read across a lock or a sign-out is dropped.
        self.engine
            .local_state()
            .and_then(|state| state.with(read))
            .map_err(source_error)?
            .map_err(|error| match error {
                DriveError::NotFound => SourceError::NotFound,
                _ => SourceError::Unreadable,
            })
    }

    fn storage(&self) -> Option<StorageSummary> {
        self.engine.storage_info().ok().map(|(used, quota)| StorageSummary {
            used_bytes: used,
            quota_bytes: quota,
        })
    }
}

// ---------------------------------------------------------------------------
// EngineFilesSource: FilesSource (most actions not wired)
// ---------------------------------------------------------------------------

/// `FilesSource` on the real engine. Actions call through the `Engine` handle; what this PC holds of an item
/// (`keep_offline`, `free_up_space`) changes on a worker and is answered later ([`files::LocalCopies`]), and so
/// do Move to Trash and its Undo, each bound to the session of its press ([`files_trash::TrashCalls`]).
pub struct EngineFilesSource<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    /// Keep on this PC, Free up space, what they did, and the Backups folder's id.
    copies: files::LocalCopies<Engine<C>>,
    /// Move to Trash and its Undo.
    trash: files_trash::TrashCalls<C>,
    /// Copy link and the Share dialog's link.
    links: files_link::LinkCalls<C>,
    /// After a refused upload: the files of it that were not copied in.
    upload_left: Option<Vec<PathBuf>>,
    /// A Mac: a Duplicate or an upload runs on a worker (it downloads, or reads whole files); what it leaves for
    /// the window ([`MacEditsLater`]).
    #[cfg(target_os = "macos")]
    edits_later: Arc<MacEditsLater>,
    /// The sidebar's figures and each folder's sort.
    facts: files_facts::Facts<C>,
    /// When the rows' "Just now" ends.
    just_now: files_facts::JustNow,
    /// Something the window draws came in since `arrived` was last asked.
    arrived: bool,
    /// The sidebar's Pinned folders.
    pins: files_pins::Pins<C>,
    /// A file's versions and the restore of one.
    versions: files_versions::VersionCalls<C>,
    /// The files in two versions and the answer to one.
    conflicts: files_conflicts::ConflictCalls<Engine<C>>,
    /// Where each row stands in the Backups tree.
    places: files_places::Places<C>,
    /// The Uploads panel: what uploads, Try again, Pause all, Cancel.
    uploads: files_uploads::UploadCalls<Engine<C>>,
    /// The copies coming down: the rows' "Downloading" figures.
    downloads: files_downloads::DownloadCalls<Engine<C>>,
    /// What the Preview panel shows of a file.
    previews: files_preview::Previews<viewer::LiveViewerEngine<C>>,
    /// Open With's apps per type (DW-1562), asked of Windows once per type.
    apps: open_with_apps::Apps,
    /// A start that did not happen after its press was accepted (Open, Show in File Explorer, an Open With app): said
    /// through `changes`.
    start_failed: Arc<Mutex<Vec<Change>>>,
    /// Files' Open and Show in File Explorer start here, never on the window's thread.
    later: launch::Later,
    /// The starts handed to `later` and not begun yet: a session end empties it (`forget_starts`).
    pending: files_launch::Pending,
    /// What starts a file or a folder (the system's own; a test's stand-in).
    starts: files_launch::Starts,
    /// Dm-91: what a Mac's open asks of the system before an app is started (the system's own; a test's stand-in).
    #[cfg(target_os = "macos")]
    mac_open: Arc<dyn MacOpenSteps>,
}

impl<C: CredentialStores> EngineFilesSource<C> {
    /// Starts no thread and reads nothing.
    pub fn new(engine: Arc<Engine<C>>) -> Self {
        Self {
            copies: files::LocalCopies::new(engine.clone()),
            trash: files_trash::TrashCalls::new(engine.clone()),
            uploads: files_uploads::UploadCalls::new(engine.clone()),
            downloads: files_downloads::DownloadCalls::new(engine.clone()),
            links: files_link::LinkCalls::new(engine.clone()),
            facts: files_facts::Facts::new(engine.clone()),
            just_now: files_facts::JustNow::default(),
            arrived: false,
            pins: files_pins::Pins::new(engine.clone()),
            versions: files_versions::VersionCalls::new(engine.clone()),
            conflicts: files_conflicts::ConflictCalls::new(engine.clone()),
            places: files_places::Places::new(engine.clone()),
            previews: files_preview::Previews::new(Arc::new(viewer::LiveViewerEngine::new(engine.clone()))),
            apps: open_with_apps::Apps::default(),
            start_failed: Arc::new(Mutex::new(Vec::new())),
            later: launch::Later::default(),
            pending: files_launch::Pending::default(),
            starts: files_launch::Starts::default(),
            #[cfg(all(target_os = "macos", not(test)))]
            mac_open: Arc::new(SystemMacOpen),
            #[cfg(all(target_os = "macos", test))]
            mac_open: Arc::new(MacOpenStandIn {
                ready: true.into(),
                ..MacOpenStandIn::default()
            }),
            engine,
            upload_left: None,
            #[cfg(target_os = "macos")]
            edits_later: Arc::new(MacEditsLater::default()),
        }
    }
}

/// A Mac's Duplicate and upload, which wait (downloads, whole files), run on a worker and answer through `changes`.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct MacEditsLater {
    /// What the workers answered and the window has not taken.
    changes: Mutex<Vec<Change>>,
    /// After an upload that stopped: the folder and the files that were NOT copied in.
    upload_retry: Mutex<Option<(Option<String>, Vec<PathBuf>)>>,
    /// A worker queued something: the Uploads panel reads again.
    uploads_dirty: std::sync::atomic::AtomicBool,
}

#[cfg(target_os = "macos")]
impl<C: CredentialStores> EngineFilesSource<C> {
    /// Run `job` on a worker of its own, never on the window's thread. A job that ends after the session changed
    /// answers nothing. Starts nothing and says so when the thread does not start.
    fn edit_on_worker(
        &self,
        name: &str,
        job: impl FnOnce(&Engine<C>, &MacEditsLater, &dyn Fn() -> bool) + Send + 'static,
    ) -> Result<(), ActionError> {
        let turn = self.engine.session_turn();
        let (engine, later) = (self.engine.clone(), self.edits_later.clone());
        let started = std::thread::Builder::new().name(name.into()).spawn(move || {
            let still = || engine.session_turn() == turn;
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&engine, &later, &still)));
            if ran.is_err() {
                log("files: an edit ended early");
            }
            engine.wake_host();
        });
        started.map(|_| ()).map_err(|_| {
            log("files: could not start the worker");
            ActionError::Failed
        })
    }
}

/// The rows as the worker is asked for them: the id, and whether the row says it is kept on this PC.
fn local_items(items: &[DriveItem]) -> Vec<(String, bool)> {
    items
        .iter()
        .map(|item| (item.id.clone(), item.is_kept()))
        .collect()
}

/// What `upload_left` answers after a drop of which `copied` files went in, in the order dropped: the files that
/// are NOT in the folder yet. `None`: it was not refused, or nothing went in (Try again sends all of it).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn upload_rest(files: &[PathBuf], copied: usize, refused: bool) -> Option<Vec<PathBuf>> {
    (refused && copied > 0).then(|| files.iter().skip(copied).cloned().collect())
}

/// The path the system is asked to open for the item `id`, read under the account-bound handle: below the
/// account's folder on this PC, and never a file of a kind that is not opened for safety. The ONE check behind
/// every hand-over of a file to another app (the Files window's Open, a viewer's "Open in another app…").
fn path_the_system_opens(db: &StateDb, sync_root: &Path, id: &str) -> Result<std::path::PathBuf, ActionError> {
    let entry = file_ops::resolve(db, id).map_err(map_drive_err)?;
    let path = file_ops::item_path_for(db, sync_root, &entry).map_err(map_drive_err)?;
    if !entry.is_dir() && file_ops::is_dangerous_executable(&path) {
        return Err(ActionError::Failed);
    }
    Ok(path)
}

/// The file `id` downloaded and decrypted to a copy of its own outside the Beebeeb folder, for an app to open: the
/// double-click on a file that is not on this PC yet. The copy is the answer's path. Blocks (it runs on the launch
/// worker, before the launch lock is taken); the press's toast already says it is downloading.
///
/// Nothing reads the copy back, so what is saved in it never reaches Beebeeb: it is read-only, which makes the app ask
/// for another place at Save, and every open has a folder of its own, so an earlier copy is never replaced.
///
/// Dm-91: never on a Mac. A Mac opens Finder's copy ([`mac_copy_to_open`]); decrypted bytes are never written to the
/// Mac's disk, so this function does not exist there.
#[cfg(not(target_os = "macos"))]
fn fetch_for_open<C: CredentialStores>(
    engine: &Engine<C>,
    turn: beebeeb_engine::account::SessionGeneration,
    id: &str,
    wanted: &Path,
) -> Result<PathBuf, ActionError> {
    use std::sync::atomic::AtomicBool;
    let name = wanted.file_name().ok_or(ActionError::Failed)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let dest = std::env::temp_dir().join(OPEN_COPIES).join(id).join(format!("{now:x}")).join(name);
    std::fs::create_dir_all(dest.parent().ok_or(ActionError::Failed)?).map_err(|_| ActionError::Failed)?;
    save_copy::save_copy(engine, turn, id, &dest, &|_, _| {}, &AtomicBool::new(false)).map_err(|why| match why {
        save_copy::SaveRefused::NotSignedIn => ActionError::Unavailable,
        _ => ActionError::Failed,
    })?;
    // Best effort: a copy that stays writable still opens.
    if let Ok(meta) = std::fs::metadata(&dest) {
        let mut permissions = meta.permissions();
        permissions.set_readonly(true);
        let _ = std::fs::set_permissions(&dest, permissions);
    }
    Ok(dest)
}

/// The folder below the system's temp folder where [`fetch_for_open`] puts its copies (and, on a Mac, where an
/// older build put them: [`remove_open_copies`]).
pub(super) const OPEN_COPIES: &str = "beebeeb-open";

/// Dm-91: at the app's start on a Mac, the folder of decrypted copies an older build's Open left in `temp` is removed
/// (an Open on a Mac never makes one now). Nothing there is the only copy of anything: each is a download. Never logs
/// a path.
#[cfg(target_os = "macos")]
fn remove_open_copies(temp: &Path) {
    match std::fs::remove_dir_all(temp.join(OPEN_COPIES)) {
        Ok(()) => tracing::info!("files: removed the open copies an older build left in the temp folder"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => tracing::warn!("files: the open copies an older build left in the temp folder could not be removed"),
    }
}

/// Dm-91: what a Mac's open of a file asks of the system before an app is started ([`mac_copy_to_open`]): the
/// system's own ([`SystemMacOpen`]), a test's stand-in.
#[cfg(target_os = "macos")]
pub(crate) trait MacOpenSteps: Send + Sync {
    /// The row is shared with the account while "Shared with me" is not in Finder, or not known on this Mac: it has no
    /// place in Finder.
    fn shared(&self, db: &StateDb, id: &str) -> bool;
    /// Finder setup is `Ready`.
    fn ready(&self) -> bool;
    /// Waits for Finder setup as a whole (dm-87). `Err`: the press is over.
    fn wait_for_setup(&self, still: &dyn Fn() -> bool) -> Result<(), ActionError>;
    /// Dm-75's one call: Finder's copy of `id` made present. `Ok(false)`: Finder holds no file for it.
    fn make_present(
        &self,
        id: &str,
        still: &dyn Fn() -> bool,
        progress: &dyn Fn() -> Option<(u64, u64)>,
    ) -> Result<bool, ActionError>;
}

/// Dm-91: the path a Mac hands an app for the file `id` at `path`: Finder's copy, made present by the system. Never a
/// copy the engine decrypts (RC20's review: a shared file, or an open during setup, left the whole file in plain
/// text in the temp folder and still said "Couldn't open"). A shared file is refused while "Shared with me" is not in
/// Finder ("not available on this computer yet": the in-app viewer or the web app shows it); an open during setup waits
/// for setup and is refused the same way when Finder is still not there. Blocks: the launch worker's, outside the
/// launch lock.
#[cfg(target_os = "macos")]
fn mac_copy_to_open<C: CredentialStores>(
    steps: &dyn MacOpenSteps,
    engine: &Engine<C>,
    turn: beebeeb_engine::account::SessionGeneration,
    id: &str,
    path: &Path,
    still: &dyn Fn() -> bool,
) -> Result<PathBuf, ActionError> {
    let shared = engine
        .local_state_for_changes()
        .and_then(|state| state.with(|db| steps.shared(db, id)))
        .map_err(|_| ActionError::Unavailable)?;
    if shared {
        return Err(ActionError::NotOnThisSystem);
    }
    if !steps.ready() {
        steps.wait_for_setup(still)?;
        if !steps.ready() {
            return Err(ActionError::NotOnThisSystem);
        }
    }
    let progress = || {
        let rows = engine.downloads_for(turn).ok()?;
        rows.into_iter().find(|row| row.file_id == id).map(|row| (row.done, row.total))
    };
    // `Ok(false)`: Finder has no file for it; the start asks for the place the press registered and says what it
    // finds. Nothing is fetched here either way.
    steps.make_present(id, still, &progress)?;
    Ok(path.to_path_buf())
}

/// The system's steps of a Mac's open.
#[cfg(all(target_os = "macos", not(test)))]
struct SystemMacOpen;

#[cfg(all(target_os = "macos", not(test)))]
impl MacOpenSteps for SystemMacOpen {
    fn shared(&self, db: &StateDb, id: &str) -> bool {
        crate::shell::platform::macos::macos_fp::open::refuse_shared(db, id).is_err()
    }

    fn ready(&self) -> bool {
        crate::shell::platform::macos::macos_fp::open::not_ready_line(&finder_setup::view()).is_none()
    }

    fn wait_for_setup(&self, still: &dyn Fn() -> bool) -> Result<(), ActionError> {
        macos_wait_for_setup(still)
    }

    fn make_present(
        &self,
        id: &str,
        still: &dyn Fn() -> bool,
        progress: &dyn Fn() -> Option<(u64, u64)>,
    ) -> Result<bool, ActionError> {
        use crate::shell::platform::macos::macos_fp::materialise::{self, Stop, SystemFinder, Wait, STALL};
        let wait = Wait {
            size: 0,
            stall: STALL,
            still,
            progress,
            report: &|_, _| {},
        };
        match materialise::make_present(&SystemFinder, id, &wait, &mut |_| {}) {
            Ok(found) => Ok(found),
            Err(Stop::Left) => Err(ActionError::Unavailable),
            Err(Stop::Stalled { .. }) => {
                tracing::warn!("open: Finder\u{2019}s download of a file stopped moving; the page says so");
                Err(ActionError::Offline)
            }
            Err(Stop::Refused(_)) => {
                tracing::warn!("open: the system refused to download a file to Finder; the page says so");
                Err(ActionError::Failed)
            }
        }
    }
}

/// A test's stand-in for a Mac's open steps: the row's sharing, whether setup is ready before and after the wait, and
/// what Finder answers. Each call is counted.
#[cfg(all(target_os = "macos", test))]
#[derive(Default)]
pub(crate) struct MacOpenStandIn {
    pub shared: bool,
    pub ready: std::sync::atomic::AtomicBool,
    pub ready_after_wait: bool,
    pub absent: bool,
    pub waits: std::sync::atomic::AtomicUsize,
    pub presents: std::sync::atomic::AtomicUsize,
}

#[cfg(all(target_os = "macos", test))]
impl MacOpenSteps for MacOpenStandIn {
    fn shared(&self, _db: &StateDb, _id: &str) -> bool {
        self.shared
    }

    fn ready(&self) -> bool {
        self.ready.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn wait_for_setup(&self, _still: &dyn Fn() -> bool) -> Result<(), ActionError> {
        use std::sync::atomic::Ordering::SeqCst;
        self.waits.fetch_add(1, SeqCst);
        self.ready.store(self.ready_after_wait, SeqCst);
        Ok(())
    }

    fn make_present(
        &self,
        _id: &str,
        _still: &dyn Fn() -> bool,
        _progress: &dyn Fn() -> Option<(u64, u64)>,
    ) -> Result<bool, ActionError> {
        self.presents.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(!self.absent)
    }
}

impl<C: CredentialStores> EngineFilesSource<C> {
    /// A local file operation, on the signed-in account's local state (the account-bound handle, task 2488) and
    /// the sync root: both are required. Refused when sync is not running for this handle, as the published view
    /// says (`start == Running`; not `Engine::is_syncing`, which waits for the engine slot a start holds while it
    /// registers the folder, and this runs on the window's thread): changing a local folder that nothing syncs is not
    /// an honest operation. Refused too when the session changed while the operation ran.
    fn local<T>(&self, operation: impl FnOnce(&StateDb, &Path) -> Result<T, ActionError>) -> Result<T, ActionError> {
        if self.engine.view().start != Start::Running {
            return Err(ActionError::Unavailable);
        }
        let sync_root = self.engine.sync_root().map_err(|_| ActionError::Unavailable)?;
        self.engine
            .local_state_for_changes()
            .and_then(|state| state.with(|db| operation(db, &sync_root)))
            .map_err(|_| ActionError::Unavailable)?
    }
}

impl<C: CredentialStores> EngineFilesSource<C> {
    /// "Open in another app…": the path is resolved under the account-bound handle FIRST (the one check behind
    /// every hand-over of a file, [`path_the_system_opens`]); `choose` is asked only after that answered `Ok`.
    fn open_with_by(
        &self,
        item: &DriveItem,
        choose: impl FnOnce(&Path) -> Result<(), ActionError>,
    ) -> Result<(), ActionError> {
        if item.is_folder {
            return Err(ActionError::Failed);
        }
        let path = self.local(|db, sync_root| path_the_system_opens(db, sync_root, &item.id))?;
        choose(&path)
    }

    /// Start each of `paths` with `start` on the launch worker, in order, never on the window's thread (R-OW1): the
    /// paths were resolved at the press, under the account-bound handle. `Ok`: handed over. Each start asks for the
    /// press's session inside the launch lock and starts nothing once it moved; a session end drops what has not
    /// begun (`files_launch`). A start that fails is said through `changes` (the first one; the rest are not
    /// started), unless the session moved on since the press.
    fn start_later(
        &mut self,
        action: files_source::Action,
        paths: Vec<PathBuf>,
        start: files_launch::Start,
    ) -> Result<(), ActionError> {
        self.start_later_fetching(action, paths.into_iter().map(|path| (path, None)).collect(), start)
    }

    /// [`Self::start_later`], where a path paired with an id is downloaded first when no file is at it (a cloud-only
    /// file on a system with no placeholders: nothing else would fetch it), then started from the copy.
    fn start_later_fetching(
        &mut self,
        action: files_source::Action,
        paths: Vec<(PathBuf, Option<String>)>,
        start: files_launch::Start,
    ) -> Result<(), ActionError> {
        let turn = self.engine.session_turn();
        let (engine, failed) = (self.engine.clone(), self.start_failed.clone());
        #[cfg(target_os = "macos")]
        let mac = self.mac_open.clone();
        let job = move || {
            let still = || engine.session_turn() == turn;
            let started = paths.iter().try_for_each(|(path, id)| {
                let path = match id {
                    // Dm-75, dm-91: on a Mac the copy an app opens is Finder's, made present by the system. Never a
                    // copy the engine decrypts itself, whatever Finder answers: the place the press registered is
                    // Finder's, and no decrypted byte is written to the Mac's disk.
                    #[cfg(target_os = "macos")]
                    Some(id) => mac_copy_to_open(&*mac, &engine, turn, id, path, &still)?,
                    #[cfg(not(target_os = "macos"))]
                    Some(id) if !path.exists() => fetch_for_open(&engine, turn, id, path)?,
                    _ => path.clone(),
                };
                start(&path, &still)
            });
            let change = match started {
                Err(why) => Change::Failed(action, why),
                Ok(()) if action == files_source::Action::Open => Change::Opened,
                Ok(()) => return,
            };
            if still() {
                failed.lock().unwrap_or_else(PoisonError::into_inner).push(change);
                engine.wake_host();
            }
        };
        self.pending
            .run_later(&mut self.later, job)
            .map_err(|()| ActionError::Failed)
    }

    /// Starts `path` with the system's app when it has one for the kind (and the kind may be run), else in the file
    /// manager with the file selected, on the launch worker.
    fn start_outside(
        &mut self,
        path: PathBuf,
        id: Option<String>,
        openable: bool,
    ) -> Result<files_source::Outside, ActionError> {
        let default = openable && (self.starts.has_default_app)(&path);
        let (outside, start, fetch) = if default {
            (files_source::Outside::DefaultApp, self.starts.open, id)
        } else {
            (files_source::Outside::Explorer, self.starts.reveal, None)
        };
        self.start_later_fetching(files_source::Action::Open, vec![(path, fetch)], start)?;
        Ok(outside)
    }

    /// Is the file with this id kept on this PC, by the engine, for the session `turn`: kept (by its own pin or a kept
    /// folder's) AND its bytes here. A copy that is only listed, or still coming down, is not: handing it to an app
    /// would make Windows fetch it and decrypt it for that app.
    fn kept_here_for(&self, turn: beebeeb_engine::account::SessionGeneration, id: &str) -> bool {
        self.engine.edit_facts_for(turn, id, 0).is_ok_and(|facts| facts.kept)
            && self
                .engine
                .open_file_facts(id)
                .is_ok_and(|facts| facts.session == turn && facts.on_this_pc.is_some())
    }
}

impl<C: CredentialStores> FilesSource for EngineFilesSource<C> {
    fn take_rebuilt_notice(&mut self) -> Option<String> {
        self.engine.take_local_list_rebuilt_notice().map(str::to_string)
    }

    fn take_new_app_notice(&mut self) -> bool {
        new_app_note::take(crate::shell::identity::engine_identity())
    }

    /// Files kept on this PC, once read (`files_facts`); the other two counts are not known here (0: no badge).
    fn counts(&self) -> Option<Counts> {
        self.facts.counts()
    }

    fn account(&self) -> Option<Account> {
        let email = self.engine.account_email()?;
        let name = email.split('@').next().unwrap_or(&email).to_string();
        let first = name.chars().next().unwrap_or('?').to_uppercase().to_string();
        Some(Account {
            name,
            email,
            initials: first,
        })
    }

    fn storage_split(&self) -> Option<StorageSplit> {
        self.facts.storage_split()
    }

    /// The status line's word for the handle's view (`sync::sync_word`): read without waiting, on every frame, and
    /// never "Up to date" for an engine that does not run.
    fn sync_state(&self) -> Option<String> {
        let word = files_downloads::with_downloads(
            sync::sync_word(&self.engine.view()),
            !self.downloads.downloads().is_empty(),
        );
        files_uploads::with_uploads(word, self.uploads.sending()).map(str::to_string)
    }

    fn details(&self, item: &DriveItem, folder: &str) -> Details {
        files_source::details_of_row(item, folder)
    }

    fn changed_label(&self, item: &DriveItem) -> Option<String> {
        self.just_now.label(item, chrono::Utc::now())
    }

    fn can_add(&self, folder: Option<&str>) -> bool {
        // Writable while an engine runs on the folder (asked on every frame: the view, which never waits) and it is
        // not shared to be looked at only. The operation itself goes through `local()`, which asks the engine again.
        self.engine.view().start == Start::Running && !self.places.read_only(folder)
    }

    fn read_only(&self, folder: Option<&str>) -> bool {
        self.places.read_only(folder)
    }

    fn in_share(&self, folder: Option<&str>) -> bool {
        self.places.in_share(folder)
    }

    fn not_shared_yet(&self, id: &str) -> bool {
        self.places.not_shared_yet(id)
    }

    fn sort_of(&self, folder: Option<&str>) -> Option<crate::frames::files::Sort> {
        self.facts.sort_of(folder)
    }

    fn set_sort(&mut self, folder: Option<&str>, sort: crate::frames::files::Sort) {
        self.facts.set_sort(folder, sort);
    }

    /// An API call, not a sync-folder operation: not gated by `is_syncing()`. Accepted here, sent on a worker for
    /// the session of this press, answered through `changes`.
    fn trash(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        self.trash.trash(items)
    }

    /// Undo of a move to Trash, under the session of that move.
    fn restore(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        self.trash.restore(items)
    }

    fn can_restore(&self, id: &str) -> bool {
        self.trash.can_restore(id)
    }

    fn agree_to_shared_deletes(&mut self) {
        self.engine.agree_to_shared_deletes();
    }

    fn duplicate(&mut self, items: &[DriveItem], _taken: &[&str]) -> Result<(), ActionError> {
        // A Mac: the copy is a queued create (the File Provider's storage, not the app's empty sync folder), made on
        // a worker (a folder's files are downloaded one by one); each copy arrives through `changes`.
        #[cfg(target_os = "macos")]
        return self.local(|_, _| Ok(())).and_then(|()| {
            let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
            self.edit_on_worker("files-duplicate", move |engine, later, still| {
                for id in ids {
                    let made = engine.queued_duplicate_item(&id);
                    if !still() {
                        return;
                    }
                    let change = match made {
                        Ok(copy) => {
                            let item = engine
                                .local_state_for_changes()
                                .ok()
                                .and_then(|state| state.with(|db| files_item_of::item_of(db, &copy)).ok().flatten());
                            match item {
                                Some(item) => Change::Copied { after: id, item: Box::new(item) },
                                None => continue,
                            }
                        }
                        Err(why) => Change::Failed(files_source::Action::Duplicate, map_drive_err(why)),
                    };
                    let failed = matches!(change, Change::Failed(..));
                    later.changes.lock().unwrap_or_else(PoisonError::into_inner).push(change);
                    engine.wake_host();
                    if failed {
                        return;
                    }
                }
            })
        });
        #[cfg(not(target_os = "macos"))]
        return self.local(|db, sync_root| {
            for item in items {
                let entry = file_ops::resolve(db, &item.id).map_err(map_drive_err)?;
                file_ops::duplicate(db, sync_root, &entry).map_err(map_drive_err)?;
            }
            Ok(())
        });
    }

    fn keep_offline(&mut self, items: &[DriveItem], keep: bool) -> Result<(), ActionError> {
        let action = if keep {
            files_source::Action::KeepOffline
        } else {
            files_source::Action::RemoveOffline
        };
        self.copies.ask(action, local_items(items))
    }

    /// Accepted here, asked of the engine on a worker for the session of this press, answered through `changes`:
    /// the window copies the link then.
    fn copy_link(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        self.links.copy(items)
    }

    fn link_pending(&self) -> bool {
        self.links.pending()
    }

    /// The Share dialog's link: as `copy_link`, a new link with the choices.
    fn share_link(
        &mut self,
        items: &[DriveItem],
        options: &crate::frames::files::actions_data::ShareOptions,
    ) -> Result<(), ActionError> {
        self.links.share(items, options)
    }

    fn open(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        // The paths are resolved under the handle; the OS is asked after it answered.
        #[cfg(target_os = "macos")]
        let mut from_a_share = Vec::with_capacity(items.len());
        let paths = self.local(|db, sync_root| {
            #[cfg(target_os = "macos")]
            from_a_share.extend(items.iter().map(|item| save_copy::is_from_a_share(db, &item.id)));
            items
                .iter()
                .map(|item| path_the_system_opens(db, sync_root, &item.id))
                .collect::<Result<Vec<_>, _>>()
        })?;
        // A Mac opens a file through the File Provider's URL for its row (never the path); a folder is shown.
        #[cfg(target_os = "macos")]
        for ((item, path), from_a_share) in items.iter().zip(&paths).zip(from_a_share) {
            if item.is_folder {
                crate::shell::platform::macos::macos_fp::open::register_item(path, &item.id);
            } else {
                crate::shell::platform::macos::macos_fp::open::register_open_item(path, &item.id, from_a_share);
            }
        }
        let open = self.starts.open;
        let paths = paths.into_iter().zip(items.iter().map(|item| Some(item.id.clone()))).collect();
        self.start_later_fetching(files_source::Action::Open, paths, open)
    }

    /// Other… (Windows' app chooser). It opens only while the session of this press is still the one once the
    /// launch lock is taken: another chooser that holds it may stay open across a lock or a sign-out.
    /// `open_file` steps 2 and 3: the app the system has for the kind, else the file manager with the file selected.
    /// The path is resolved under the account-bound handle first, as for every hand-over of a file; a kind that is not
    /// opened for safety (`path_the_system_opens` refuses it) is only ever shown in the file manager, never run.
    fn open_outside(&mut self, item: &DriveItem) -> Result<files_source::Outside, ActionError> {
        if item.is_folder {
            return Err(ActionError::Failed);
        }
        #[cfg(target_os = "macos")]
        let mut from_a_share = false;
        let (path, openable) = self.local(|db, sync_root| {
            let entry = file_ops::resolve(db, &item.id).map_err(map_drive_err)?;
            #[cfg(target_os = "macos")]
            {
                from_a_share = save_copy::is_from_a_share(db, &entry.file_id);
            }
            // A Mac opens and shows Finder's copy, so what is not in Finder is refused at the press.
            #[cfg(target_os = "macos")]
            crate::shell::platform::macos::macos_fp::open::refuse_shared(db, &entry.file_id)
                .map_err(|_| ActionError::NotOnThisSystem)?;
            let path = file_ops::item_path_for(db, sync_root, &entry).map_err(map_drive_err)?;
            Ok((path, path_the_system_opens(db, sync_root, &item.id).is_ok()))
        })?;
        #[cfg(target_os = "macos")]
        if openable && (self.starts.has_default_app)(&path) {
            crate::shell::platform::macos::macos_fp::open::register_open_item(&path, &item.id, from_a_share);
        } else {
            crate::shell::platform::macos::macos_fp::open::register_item(&path, &item.id);
        }
        self.start_outside(path, Some(item.id.clone()), openable)
    }

    fn open_path_outside(&mut self, path: &Path) -> Result<files_source::Outside, ActionError> {
        self.start_outside(path.to_path_buf(), None, true)
    }

    fn open_with(&mut self, item: &DriveItem) -> Result<(), ActionError> {
        let (engine, turn) = (self.engine.clone(), self.engine.session_turn());
        self.open_with_by(item, move |path| {
            choose_app(path, move || engine.session_turn() == turn)
        })
    }

    /// Kept AND its bytes here, by the engine's facts now (Open With's lines other than Beebeeb ask it at the press).
    fn kept_here(&self, item: &DriveItem) -> bool {
        !item.is_folder && self.kept_here_for(self.engine.session_turn(), &item.id)
    }

    fn forget_starts(&mut self) {
        self.pending.forget();
    }

    /// The apps Windows reports for the file's type (DW-1562): what is held; a type not asked yet is asked once on a
    /// COM thread, and the window is woken when they came. Never waits.
    fn apps_for(&self, item: &DriveItem) -> Vec<files_source::AppChoice> {
        if item.is_folder {
            return Vec::new();
        }
        let engine = self.engine.clone();
        self.apps.for_name(&item.name, move || engine.wake_host())
    }

    /// Open With ▸ an app (DW-1562): any copy, as for the default app (Cloud Files fetches a placeholder), its
    /// path resolved under the account-bound handle at the press (never a path from the menu's time, never one made
    /// from a name). Nothing is copied here. The app starts on a COM thread, only while the
    /// press's session is still the one inside the launch lock; a start that fails there is said through `changes`,
    /// unless the session moved on since the press.
    fn open_in_app(&mut self, item: &DriveItem, app: &files_source::AppChoice) -> Result<(), ActionError> {
        if item.is_folder {
            return Err(ActionError::Failed);
        }
        // One rule with `open_outside`: the person asked, so a cloud-only placeholder is handed over too and Cloud Files
        // hydrates it. Refused only when sync is off or the vault is locked (`local`: `Unavailable`).
        let turn = self.engine.session_turn();
        let path = self.local(|db, sync_root| path_the_system_opens(db, sync_root, &item.id))?;
        let (engine, failed) = (self.engine.clone(), self.start_failed.clone());
        let now = self.engine.clone();
        let still = move || now.session_turn() == turn;
        open_with_apps::open_in(self.starts.app, path, app.id.clone(), still, move |answer| {
            if answer.is_err() && engine.session_turn() == turn {
                failed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(Change::Failed(files_source::Action::OpenWith, ActionError::Failed));
                engine.wake_host();
            }
        })
    }

    /// Invite someone… (DW-0514): the item's own id while it is one of the account's own (`Engine::share_target_of`,
    /// the account-bound local state only: nothing is asked of the server on the press).
    fn share_of(&self, item: &DriveItem) -> Option<String> {
        self.engine.share_target_of(self.engine.session_turn(), &item.id)
    }

    fn pinned(&self) -> Vec<DriveItem> {
        self.pins.pinned()
    }

    fn pinned_ids(&self) -> Vec<String> {
        self.pins.pinned_ids()
    }

    fn set_pinned(&mut self, folder: &DriveItem, pin: bool) -> Result<(), ActionError> {
        self.pins.set(folder, pin)
    }

    fn refresh_pins(&mut self) {
        self.pins.refresh();
    }

    fn ask_pins_again(&mut self) -> bool {
        self.pins.ask_again()
    }

    fn item_of(&self, id: &str) -> Option<DriveItem> {
        // Not `local`: no sync root is needed to read one row, and a listing reads without one too.
        let state = self.engine.local_state_for_changes().ok()?;
        state.with(|db| files_item_of::item_of(db, id)).ok().flatten()
    }

    fn versions(&self, item: &DriveItem) -> Vec<crate::frames::files::actions_data::Version> {
        self.versions.versions(item)
    }

    fn ask_versions(&mut self, item: &DriveItem) {
        self.versions.ask(item);
    }

    fn versions_state(&self, item: &DriveItem) -> files_source::Read {
        self.versions.state(item)
    }

    fn versions_fixed(&self, item: &DriveItem) -> bool {
        self.versions.fixed(item)
    }

    fn restore_version(&mut self, item: &DriveItem, version: &str) -> Result<(), ActionError> {
        self.versions.restore(item, version)
    }

    fn conflicts(&self) -> Vec<crate::frames::files::actions_data::Conflict> {
        self.conflicts.conflicts()
    }

    fn keep_version(&mut self, file: &str, keep: crate::frames::files::actions_data::Keep) -> Result<(), ActionError> {
        self.conflicts.keep(file, keep)
    }

    fn preview(&mut self, item: &DriveItem) -> Option<crate::frames::files::actions_data::PreviewOf> {
        // Answered later: the read starts here, and the panel asks `preview_later` until it lands.
        self.previews.start(item);
        None
    }

    fn preview_later(&mut self, item: &DriveItem) -> Option<crate::frames::files::actions_data::Previewed> {
        Some(self.previews.later(item))
    }

    fn cancel_preview(&mut self) {
        self.previews.cancel();
    }

    fn folder_shown(&mut self, folder: Option<&str>) {
        self.places.shown(folder);
    }

    fn folder_read_again(&mut self, folder: Option<&str>) {
        self.places.again(folder);
    }

    fn protection(
        &self,
        folder: Option<&str>,
        item: Option<&DriveItem>,
    ) -> Option<crate::frames::files::protected::Protection> {
        self.places.protection(folder, item)
    }

    fn backup_entry(&self, item: &DriveItem) -> Option<crate::frames::files::protected::BackupEntry> {
        self.places.backup_entry(item)
    }

    fn show_in_file_explorer(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        let paths = self.local(|db, sync_root| {
            let mut paths = Vec::with_capacity(items.len());
            for item in items {
                #[cfg(target_os = "macos")]
                crate::shell::platform::macos::macos_fp::open::refuse_shared(db, &item.id)
                    .map_err(|_| ActionError::NotOnThisSystem)?;
                let entry = file_ops::resolve(db, &item.id).map_err(map_drive_err)?;
                let path = file_ops::item_path_for(db, sync_root, &entry).map_err(map_drive_err)?;
                #[cfg(target_os = "macos")]
                crate::shell::platform::macos::macos_fp::open::register_item(&path, &item.id);
                paths.push(path);
            }
            Ok(paths)
        })?;
        let reveal = self.starts.reveal;
        self.start_later(files_source::Action::ShowInFileExplorer, paths, reveal)
    }

    fn upload(&mut self, folder: Option<&str>, files: &[std::path::PathBuf]) -> Result<(), ActionError> {
        self.upload_left = None;
        // A Mac: each file is a queued create into the folder (the File Provider's storage, not the app's empty sync
        // folder, which nothing watches), on a worker (each picked file is copied whole into the staging folder). A
        // refusal arrives through `changes`, with Try again for the files that are left.
        #[cfg(target_os = "macos")]
        {
            self.local(|_, _| Ok(()))?;
            let (folder, files) = (folder.map(str::to_string), files.to_vec());
            *self.edits_later.upload_retry.lock().unwrap_or_else(PoisonError::into_inner) = None;
            self.edit_on_worker("files-upload", move |engine, later, still| {
                // One file at a time, so a refusal part-way knows what is already in the folder.
                let mut names = file_ops::queued::Names::default();
                for (copied, file) in files.iter().enumerate() {
                    let made =
                        engine.queued_copy_in_with(folder.as_deref(), std::slice::from_ref(file), &mut names);
                    later.uploads_dirty.store(true, std::sync::atomic::Ordering::SeqCst);
                    if let Err(why) = made {
                        if still() {
                            *later.upload_retry.lock().unwrap_or_else(PoisonError::into_inner) =
                                Some((folder.clone(), files.iter().skip(copied).cloned().collect()));
                            later
                                .changes
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(Change::Failed(files_source::Action::Upload, map_drive_err(why)));
                        }
                        return;
                    }
                }
            })?;
            self.uploads.ask();
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            // One file at a time, so a refusal part-way knows what is already in the folder: Try again sends the
            // rest alone (`upload_left`), never a second copy of a file that went in.
            // How many files are in: the copies stop at the first refusal, so what is left is the files from there on.
            let mut copied = 0;
            let result = self.local(|db, sync_root| {
                let parent = file_ops::resolve_folder(db, folder).map_err(map_drive_err)?;
                for file in files {
                    file_ops::copy_in(db, sync_root, parent.as_ref(), std::slice::from_ref(file))
                        .map_err(map_drive_err)?;
                    copied += 1;
                }
                Ok(())
            });
            // Also when every file is in and the answer was still refused (the session changed during the last
            // copy): an EMPTY list, which the window reads as "nothing to try again" (`None` would send all again).
            self.upload_left = upload_rest(files, copied, result.is_err());
            if result.is_ok() {
                // What was just accepted uploads now: the panel reads it.
                self.uploads.ask();
            }
            result
        }
    }

    fn upload_retry_later(&mut self) -> Option<(Option<String>, Vec<PathBuf>)> {
        #[cfg(target_os = "macos")]
        return self.edits_later.upload_retry.lock().unwrap_or_else(PoisonError::into_inner).take();
        #[cfg(not(target_os = "macos"))]
        return None;
    }

    fn uploads(&self) -> Option<crate::frames::files::uploads::Uploads> {
        self.uploads.uploads()
    }

    fn downloads(&self) -> Vec<crate::frames::files::keeping::Download> {
        self.downloads.downloads()
    }

    fn ask_uploads(&mut self) {
        self.uploads.ask();
        self.downloads.ask();
    }

    fn retry_upload(&mut self, id: &str) -> Result<(), ActionError> {
        self.uploads.retry(id)
    }

    fn cancel_upload(&mut self, id: &str) -> Result<(), ActionError> {
        self.uploads.cancel(id)
    }

    fn retries_upload(&self, id: &str) -> bool {
        self.uploads.retries(id)
    }

    fn cancels_upload(&self, id: &str) -> bool {
        self.uploads.cancels(id)
    }

    fn pause_uploads(&mut self, pause: bool) -> Result<(), ActionError> {
        self.uploads.pause(pause)
    }

    fn forget_uploads(&mut self) {
        self.uploads.forget();
    }

    fn forget_downloads(&mut self) {
        self.downloads.forget();
    }

    fn upload_left(&mut self) -> Option<Vec<PathBuf>> {
        self.upload_left.take()
    }

    fn answers_later(&self) -> bool {
        true
    }

    fn wake_after(&mut self, after: std::time::Duration) {
        self.copies.wake_after(after);
    }

    fn backups_root(&self) -> Option<String> {
        self.copies.backups_root()
    }

    fn look_for_backups(&mut self) {
        self.copies.look_for_backups();
    }

    fn new_folder(&mut self, parent: Option<&str>, name: &str) -> Result<(), ActionError> {
        // RD-b: every refusal is told in the log (never the name: it is the person's).
        let at_root = parent.is_none();
        // A Mac: a queued create of a folder under the parent's id (the same write Finder's New Folder makes).
        #[cfg(target_os = "macos")]
        let done = self.local(|_, _| Ok(())).and_then(|()| {
            self.engine.queued_new_folder(parent, name).map(|_| ()).map_err(|why| {
                tracing::warn!(at_root, ?why, "new folder: refused");
                map_drive_err(why)
            })
        });
        #[cfg(not(target_os = "macos"))]
        let done = self.local(|db, sync_root| {
            let parent_entry = file_ops::resolve_folder(db, parent).map_err(|why| {
                tracing::warn!(at_root, ?why, "new folder: the parent folder was not found");
                map_drive_err(why)
            })?;
            file_ops::create_folder(db, sync_root, parent_entry.as_ref(), name).map_err(|why| {
                tracing::warn!(at_root, ?why, "new folder: refused");
                map_drive_err(why)
            })?;
            Ok(())
        });
        match &done {
            Ok(()) => tracing::info!(at_root, "new folder: made"),
            Err(why) => tracing::warn!(at_root, ?why, "new folder: failed"),
        }
        done
    }

    fn new_file(&mut self, folder: Option<&str>, name: &str) -> Result<(), ActionError> {
        // A Mac: a queued create of an empty file (listed and queued by the same write).
        #[cfg(target_os = "macos")]
        return self.local(|_, _| Ok(())).and_then(|()| {
            self.engine
                .queued_new_file(folder, name, &[])
                .map(|_| ())
                .map_err(map_new_file_err)
        });
        #[cfg(not(target_os = "macos"))]
        let made = self.local(|db, sync_root| {
            let folder_entry = file_ops::resolve_folder(db, folder).map_err(map_drive_err)?;
            file_ops::create_file(db, sync_root, folder_entry.as_ref(), name, &[]).map_err(map_new_file_err)
        })?;
        // w36: listed and queued now, not when the folder scan next finds it (the window reads the folder again
        // right after this, `frames::files::create_file`). Not queued here: the scan finds it, as before.
        #[cfg(not(target_os = "macos"))]
        {
            self.engine.list_new_file(&made);
            Ok(())
        }
    }

    fn rename(&mut self, item: &DriveItem, name: &str) -> Result<(), ActionError> {
        // A Mac: a queued rename of the item's row (the same write Finder's rename makes).
        #[cfg(target_os = "macos")]
        return self
            .local(|_, _| Ok(()))
            .and_then(|()| self.engine.queued_rename(&item.id, name).map_err(map_drive_err));
        #[cfg(not(target_os = "macos"))]
        {
            // Renamed on disk, where the item is, unless Windows allows no file with its name: then nothing is on
            // disk, and the rename of its row is queued as on a Mac. So is one to the name its entry still has.
            let on_disk = self.local(|db, sync_root| {
                let entry = file_ops::resolve(db, &item.id).map_err(map_drive_err)?;
                if cfg!(target_os = "windows") && !beebeeb_engine::drive_v2::case_place::has_place_on_windows(&entry.path) {
                    return Ok(false);
                }
                if file_ops::has_the_name_on_disk(db, &entry, name).map_err(map_drive_err)? {
                    return Ok(false);
                }
                file_ops::rename(db, sync_root, &entry, name).map_err(map_drive_err)?;
                Ok(true)
            })?;
            if on_disk {
                return Ok(());
            }
            self.engine.queued_rename(&item.id, name).map_err(map_drive_err)
        }
    }

    fn move_to(&mut self, items: &[DriveItem], folder: Option<&str>) -> Result<(), ActionError> {
        // A Mac: a queued move of each row (the same write Finder's move makes).
        #[cfg(target_os = "macos")]
        return self.local(|_, _| Ok(())).and_then(|()| {
            let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
            self.engine.queued_move(&ids, folder).map_err(map_drive_err)
        });
        // On disk; an item whose entry is still in that folder there has nothing to move, so its row's move is queued.
        #[cfg(not(target_os = "macos"))]
        let queued: Vec<String> = self.local(|db, sync_root| {
            let entries: Vec<_> = items
                .iter()
                .map(|i| file_ops::resolve(db, &i.id))
                .collect::<Result<_, _>>()
                .map_err(map_drive_err)?;
            let target = file_ops::resolve_folder(db, folder).map_err(map_drive_err)?;
            let (mut on_disk, mut queued) = (Vec::new(), Vec::new());
            for entry in entries {
                if file_ops::is_in_the_folder_on_disk(db, &entry, target.as_ref()).map_err(map_drive_err)? {
                    queued.push(entry.file_id);
                } else {
                    on_disk.push(entry);
                }
            }
            file_ops::move_items(db, sync_root, &on_disk, target.as_ref()).map_err(map_drive_err)?;
            Ok(queued)
        })?;
        #[cfg(not(target_os = "macos"))]
        if queued.is_empty() {
            Ok(())
        } else {
            self.engine.queued_move(&queued, folder).map_err(map_drive_err)
        }
    }

    fn free_up_space(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        self.copies.ask(files_source::Action::FreeUpSpace, local_items(items))
    }

    fn open_in_file_explorer(&mut self, folder: Option<&str>) -> Result<(), ActionError> {
        let path = self.local(|db, sync_root| match folder {
            Some(id) => {
                let entry = file_ops::resolve(db, id).map_err(map_drive_err)?;
                #[cfg(target_os = "macos")]
                crate::shell::platform::macos::macos_fp::open::refuse_shared(db, &entry.file_id)
                    .map_err(|_| ActionError::NotOnThisSystem)?;
                let path = file_ops::item_path_for(db, sync_root, &entry).map_err(map_drive_err)?;
                #[cfg(target_os = "macos")]
                crate::shell::platform::macos::macos_fp::open::register_item(&path, id);
                Ok(path)
            }
            None => {
                #[cfg(target_os = "macos")]
                crate::shell::platform::macos::macos_fp::open::register_location(sync_root);
                Ok(sync_root.to_path_buf())
            }
        })?;
        let open = self.starts.open;
        self.start_later(files_source::Action::OpenInFileExplorer, vec![path], open)
    }

    /// What Move to Trash, its Undo, a link that was asked for, Keep on this PC and Free up space did, once the
    /// engine answered (not an activity feed).
    fn changes(&mut self) -> Vec<Change> {
        let mut changes = self.trash.take();
        changes.extend(self.uploads.take());
        changes.extend(self.links.take());
        let kept = self.copies.take();
        if !kept.is_empty() {
            // A copy that was kept comes down now: read how far.
            self.downloads.ask();
        }
        self.downloads.take();
        changes.extend(kept);
        changes.extend(self.versions.take());
        changes.extend(self.conflicts.take());
        changes.append(&mut self.start_failed.lock().unwrap_or_else(PoisonError::into_inner));
        #[cfg(target_os = "macos")]
        {
            changes.append(&mut self.edits_later.changes.lock().unwrap_or_else(PoisonError::into_inner));
            if self.edits_later.uploads_dirty.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.uploads.ask();
            }
        }
        // What these take in is drawn only if the poll says so (`arrived`): the wake of an answer draws nothing by
        // itself. Where the rows stand in the Backups tree, then the sidebar's figures (read again after a change,
        // `files_facts`) and its pinned folders.
        self.arrived |= self.places.pump();
        self.arrived |= self.facts.pump(!changes.is_empty());
        self.arrived |= self.pins.pump();
        // Taken in above: the rows' "Two versions", and the version list a dialog waits for.
        self.arrived |= self.conflicts.arrived();
        self.arrived |= self.versions.arrived();
        let (ended, wake) = self.just_now.poll(chrono::Utc::now());
        self.arrived |= ended;
        if let Some(after) = wake {
            self.copies.wake_after(after);
        }
        changes
    }

    fn arrived(&mut self) -> bool {
        std::mem::take(&mut self.arrived)
    }
}
