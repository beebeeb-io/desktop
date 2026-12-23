//! S13: a folder backup's switch, a chosen folder and the answer about a folder OneDrive moved belong to the account
//! that turned them on. Another account that signs in on this PC backs up nothing until its person turns it on, and
//! the first account finds its own again. A switch an older version wrote has no owner: it goes to the account the
//! local data is bound to, or is off when that cannot be told. Each test has a settings folder of its own. Every name
//! is invented.

use super::*;
use crate::app::backups_api::{BackupsError, BackupsOverview};
use crate::config::{CONFIG_DIR_OVERRIDE, KnownFolderSource};
use crate::state_db::BackupStop;

fn with_own_settings(test: impl FnOnce()) {
    let dir = tempfile::tempdir().unwrap();
    CONFIG_DIR_OVERRIDE.sync_scope(dir.path().to_path_buf(), test);
}

/// The start a person makes: it gets past the binding, to the registration.
fn starts(pc: &Pc) {
    let port = SwitchPort::new(Removal::Works);
    assert_eq!(start_with(pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));
}

fn overview(pc: &Pc) -> BackupsOverview {
    pc.engine.backups_overview().expect("the signed-in account's own backup page")
}

fn is_on(pc: &Pc, key: &str) -> bool {
    overview(pc).folders.iter().any(|folder| folder.key == key && folder.on)
}

fn settings_text() -> String {
    std::fs::read_to_string(DesktopConfig::path_for(&TEST).unwrap()).unwrap_or_default()
}

/// The settings file as a version from before the switches had an owner left it: Documents is on for the PC.
fn an_older_version_left_documents_on() {
    let path = DesktopConfig::path_for(&TEST).unwrap();
    DesktopConfig::update_at(&path, |config| {
        config.known_folder_backup.push("documents".to_string());
        config.known_folder_source.insert("documents".to_string(), KnownFolderSource::OneDrive);
        (true, ())
    })
    .unwrap();
}

#[test]
fn a_second_account_backs_up_nothing_until_it_turns_a_folder_on() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        pc.sign_in(&owner());
        pc.engine.set_backup_folder("documents", true).unwrap();
        assert!(is_on(&pc, "documents"));

        pc.sign_in(&other());
        starts(&pc);
        assert!(!is_on(&pc, "documents"), "B has turned nothing on");

        pc.sign_in(&owner());
        starts(&pc);
        assert!(is_on(&pc, "documents"), "A finds its own switch on again");
    });
}

#[test]
fn a_chosen_folder_is_there_and_on_again_when_its_account_comes_back() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        let path = DesktopConfig::path_for(&TEST).unwrap();
        // The folder itself is on this computer: one that is not reads as unavailable, never as on.
        let on_disk = tempfile::tempdir().unwrap();
        DesktopConfig::update_at(&path, |config| {
            config.backup_chosen_folders.push(crate::backup::sources::ChosenFolder {
                path: on_disk.path().to_path_buf(),
                ..chosen("Projects", &owner())
            });
            config.known_folder_backup.push("custom:Projects".to_string());
            (true, ())
        })
        .unwrap();

        pc.sign_in(&other());
        starts(&pc);
        assert!(!overview(&pc).folders.iter().any(|f| f.key == "custom:Projects"), "B does not see it");

        pc.sign_in(&owner());
        starts(&pc);
        assert!(is_on(&pc, "custom:Projects"), "A's chosen folder is on again");
    });
}

#[test]
fn a_second_accounts_answer_about_a_moved_folder_leaves_the_firsts() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        pc.sign_in(&owner());
        let turn = pc.engine.session_turn();
        pc.engine.choose_backup_source_for(turn, "documents", KnownFolderSource::OneDrive).unwrap();

        pc.sign_in(&other());
        starts(&pc);
        let turn = pc.engine.session_turn();
        pc.engine.choose_backup_source_for(turn, "documents", KnownFolderSource::Default).unwrap();

        let text = settings_text();
        assert!(text.contains("\"onedrive\""), "A's answer is still there:\n{text}");
    });
}

#[test]
fn an_older_switch_stays_with_the_account_the_local_data_is_bound_to() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        an_older_version_left_documents_on();

        pc.sign_in(&other());
        starts(&pc);
        assert!(!is_on(&pc, "documents"), "B gets none of it");

        pc.sign_in(&owner());
        starts(&pc);
        assert!(is_on(&pc, "documents"), "A has it still");
    });
}

#[test]
fn an_older_switch_is_on_for_the_bound_account_at_its_start() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        an_older_version_left_documents_on();
        pc.sign_in(&owner());
        starts(&pc);
        assert!(is_on(&pc, "documents"));
    });
}

#[test]
fn an_older_switch_with_no_owner_and_no_local_data_stays_off() {
    with_own_settings(|| {
        let pc = Pc::new();
        an_older_version_left_documents_on();
        pc.sign_in(&other());
        for _ in 0..2 {
            starts(&pc);
            assert!(!is_on(&pc, "documents"), "nobody can tell whose it was");
        }
    });
}

#[test]
fn a_stop_under_the_second_account_leaves_the_firsts_switch() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        pc.sign_in(&owner());
        pc.engine.set_backup_folder("documents", true).unwrap();

        pc.sign_in(&other());
        starts(&pc);
        let db = pc.db();
        db.record_backup_stop(&BackupStop {
            category: "documents".into(),
            reason: "unknown".into(),
            at_ms: 5,
        })
        .unwrap();
        crate::backup::stop::reconcile_stopped_switches(&TEST, &db).unwrap();
        drop(db);

        pc.sign_in(&owner());
        starts(&pc);
        assert!(is_on(&pc, "documents"), "B's stop is not A's");
    });
}

#[test]
fn a_switch_is_refused_while_the_account_id_is_not_known() {
    with_own_settings(|| {
        let pc = Pc::new();
        pc.sign_in(&Identity::new(None, Some("owner@example.eu")));
        let before = settings_text();
        assert_eq!(
            pc.engine.set_backup_folder("documents", true),
            Err(BackupsError::Refused(crate::app::owned_state::LocalStateRefused::IdentityUnknown))
        );
        assert_eq!(settings_text(), before, "nothing is written");
    });
}

/// The keys the runner's own source function passes for the local data in `pc`, the known folders at invented places.
fn passed(pc: &Pc) -> Vec<String> {
    let base = pc.temp.path().join("Home");
    let config = DesktopConfig::load_for(&TEST).unwrap();
    let db = pc.db();
    let paths = |key: &str| crate::backup::kfm::KnownFolderPaths {
        default: Some(base.join(key)),
        current: Some(base.join(key)),
    };
    crate::backup::sources_for_database(&db, &config, Some(&db), None, paths)
        .iter()
        .map(|source| source.category.key())
        .collect()
}

#[test]
fn the_runner_passes_the_bound_accounts_folders_alone() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        pc.sign_in(&owner());
        pc.engine.set_backup_folder("documents", true).unwrap();
        assert_eq!(passed(&pc), ["documents"]);
        let watched = |pc: &Pc| DesktopConfig::load_for(&TEST).unwrap().backup_keys_of(&pc.db());
        assert_eq!(watched(&pc), ["documents"]);

        pc.sign_in(&other());
        starts(&pc);
        assert!(passed(&pc).is_empty(), "B's passes read nothing");
        assert!(watched(&pc).is_empty());
        assert!(crate::backup::own_backups(&TEST, &pc.db()).unwrap().folders.is_empty());

        pc.sign_in(&owner());
        starts(&pc);
        assert_eq!(passed(&pc), ["documents"]);
        let text = settings_text();
        let table = &text[text.find("[backup_accounts").expect("the account's table")..];
        assert!(!table.contains("user-owner") && !table.contains('@'), "{table}");
    });
}

/// Data with no recorded owner, waiting for the ownership proof: the older switch stays unowned and the start is
/// refused; once the data is recorded as an account's (the proof's adoption), that account's start takes it.
#[test]
fn an_older_switch_waits_while_the_local_data_has_no_owner() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &owner());
        rusqlite::Connection::open(pc.state_db())
            .unwrap()
            .execute("DELETE FROM sync_state WHERE key LIKE '%owner%'", [])
            .unwrap();
        assert_eq!(pc.db().owner().unwrap(), None);
        an_older_version_left_documents_on();
        let before = settings_text();
        pc.sign_in(&other());
        let port = SwitchPort::new(Removal::Works);
        assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));
        assert_eq!(settings_text(), before, "nobody's yet, and not dropped");
        assert!(passed(&pc).is_empty());

        pc.db().set_owner(&owner()).unwrap();
        pc.sign_in(&owner());
        starts(&pc);
        assert!(is_on(&pc, "documents"));
    });
}

/// An owner recorded by an email alone: the same address takes the switch; another is refused and gets nothing.
#[test]
fn an_older_switch_follows_an_owner_recorded_by_email_alone() {
    with_own_settings(|| {
        let pc = Pc::new();
        a_signed_out(&pc, &Identity::new(None, Some("owner@example.eu")));
        an_older_version_left_documents_on();
        pc.sign_in(&other());
        let port = SwitchPort::new(Removal::Works);
        assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));
        assert!(passed(&pc).is_empty());

        pc.sign_in(&owner());
        starts(&pc);
        assert!(is_on(&pc, "documents"));
    });
}

/// A settings file that cannot be read or written: no start records an account the switches may not be for.
#[test]
fn a_start_is_refused_when_older_switches_cannot_be_settled_before_a_new_owner() {
    with_own_settings(|| {
        let pc = Pc::new();
        std::fs::write(DesktopConfig::path_for(&TEST).unwrap(), "not = [toml").unwrap();
        pc.sign_in(&other());
        let port = SwitchPort::new(Removal::Works);
        assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::Other));
        assert_eq!(pc.db().owner().unwrap(), None, "nothing was bound");

        a_signed_out(&pc, &other());
        starts(&pc);
    });
}
