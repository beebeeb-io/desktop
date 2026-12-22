//! drive-complete-006b: `beebeeb-drive.exe --uninstall-sync-folder keep|remove [forget-sign-in]`, run by the
//! uninstaller (`packaging/windows/hooks.nsh`, `BB_UNINSTALL_SYNC_FOLDER`) once the app has stopped and before its
//! files go. Tears down this build's sync folders (`beebeeb_engine::windows_cf::registration_teardown`), takes File
//! Explorer's four right-click items away (`windows_verbs::remove_menu`) and exits: no window, no tray, no engine. RC2-7: with `forget-sign-in` (passed only when "delete … the saved sign-in" is ticked)
//! it also deletes every Credential Manager entry of THIS build's identity (`beebeeb_engine::keychain::forget_sign_in`).
//! Exit code 0 when nothing was left, 1 when something was, 2 for a wrong argument.
//!
//! `--uninstall-check`, run when the person unticks "Keep downloaded files" (`installer.nsi`, `un.ConfirmLeave`):
//! changes nothing, and says whether deleting the folder loses a file. 0: every file is uploaded; 3: some may not be;
//! 1: not known. With `data`, run when "Delete the application data" is ticked, it answers the same for that data: a file
//! saved in the app and not sent yet is only there.

/// The exit code when the arguments ask for the uninstall teardown or its check; `None` for any other start.
pub fn run(mut args: impl Iterator<Item = String>) -> Option<i32> {
    match args.next().as_deref() {
        Some("--uninstall-sync-folder") => {}
        Some("--uninstall-check") => return Some(check(args.next().as_deref())),
        _ => return None,
    }
    #[cfg(windows)]
    {
        use beebeeb_engine::windows_cf::registration_teardown::{SyncFolderChoice, uninstall};
        let Some(choice) = args.next().as_deref().and_then(SyncFolderChoice::parse) else {
            eprintln!("beebeeb-drive: --uninstall-sync-folder takes keep or remove");
            return Some(2);
        };
        let forget = match args.next().as_deref() {
            None => false,
            Some("forget-sign-in") => true,
            Some(_) => {
                eprintln!("beebeeb-drive: --uninstall-sync-folder keep|remove [forget-sign-in]");
                return Some(2);
            }
        };
        let identity = crate::shell::identity::engine_identity();
        let report = uninstall(identity, choice);
        // Counts only: never a name.
        eprintln!("beebeeb-drive: uninstall {report:?}");
        let mut failures = report.failures;
        // File Explorer's four right-click items start this program, which goes now.
        if let Err(error) = crate::shell::platform::windows_verbs::remove_menu(crate::shell::identity::AppIdentity::CURRENT) {
            eprintln!("beebeeb-drive: uninstall: File Explorer's menu items: {error}");
            failures += 1;
        }
        if forget {
            let forgot = beebeeb_engine::keychain::forget_sign_in(identity);
            eprintln!("beebeeb-drive: uninstall {forgot:?}");
            failures += forgot.failures;
        }
        Some(if failures == 0 { 0 } else { 1 })
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Some(2)
    }
}

/// `--uninstall-check [data]`: the exit code for what the engine found.
#[cfg(windows)]
fn check(what: Option<&str>) -> i32 {
    use beebeeb_engine::windows_cf::registration_teardown::{Uploads, uploads, uploads_in_app_data};
    let identity = crate::shell::identity::AppIdentity::CURRENT;
    let Some(dirs) = rune::dirs::AppDirs::new(identity.state_dir_id()) else {
        return 1;
    };
    let engine = crate::shell::identity::engine_identity();
    let state_dir = engine.state_dir_in(&crate::shell::local_data_of(&dirs, std::env::consts::OS));
    let answer = match what {
        None => uploads(engine, &state_dir),
        Some("data") => uploads_in_app_data(&state_dir),
        Some(_) => return 2,
    };
    match answer {
        Uploads::AllUploaded => 0,
        Uploads::MayNotBeUploaded => 3,
        Uploads::NotKnown => 1,
    }
}

#[cfg(not(windows))]
fn check(_what: Option<&str>) -> i32 {
    2
}

#[cfg(test)]
mod tests {
    use super::run;

    fn args(words: &[&str]) -> impl Iterator<Item = String> {
        words.iter().map(|word| word.to_string()).collect::<Vec<_>>().into_iter()
    }

    /// Any other start opens the app; a word that is not one of the two is never an uninstall. (The two themselves read
    /// this PC's own folders, so no test runs them.)
    #[test]
    fn only_the_uninstallers_own_words_are_answered() {
        for words in [&[][..], &["--autostart"], &["--uninstall"], &["keep", "--uninstall-sync-folder"]] {
            assert_eq!(run(args(words)), None, "{words:?}");
        }
        assert_eq!(run(args(&["--uninstall-sync-folder", "everything"])), Some(2));
    }
}
