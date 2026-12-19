//! Scenes of Sync and Finder (`--scene A-<name>`, named after the design frame without size and theme). `A-sync-960` is
//! the same scene at 960 × 640 (the gate sets the size); the `A-win-*` scenes show File Explorer's rows. The Finder
//! states (`A-finder-*`) are scenes of this page too: the Beebeeb in Finder page is part of it.

use super::super::drive::{BoardDrive, Control, Kept, Repair, SyncStatus};
use super::super::finder::{self, Work};
use super::super::{open_on, Dialog};
use crate::ui::gate::Scene;
use crate::State;
use beebeeb_engine::surfaces::phase::{FinderFailureReason, FinderSetup};

/// A Mac: Finder is set up, the card says what the engine says, no download limit (nothing enforces it there).
fn mac(s: &mut State, change: impl FnOnce(&mut BoardDrive) -> BoardDrive) {
    s.account.source = Some(Box::new(crate::frames::account::source::BoardAccount::new()));
    let drive = BoardDrive::new()
        .without(Control::DownloadLimit)
        .without(Control::StatusOnFiles)
        .with_sync(|p| {
            p.in_explorer = false;
            p.finder_ready = true;
            p.not_uploaded = None;
        });
    let mut drive = drive;
    s.settings.drive = Box::new(change(&mut drive));
    finder::fixed(s, FinderSetup::Ready, None, None);
    open_on(s, "DW-0746");
}

fn plain(d: &mut BoardDrive) -> BoardDrive {
    std::mem::take(d)
}

/// A Mac with Finder in `setup`.
fn finder_state(s: &mut State, setup: FinderSetup, reason: Option<FinderFailureReason>, kept: Option<&str>) {
    mac(s, plain);
    finder::fixed(s, setup, reason, kept);
}

fn status(s: &mut State, says: SyncStatus) {
    mac(s, |d| std::mem::take(d).with_sync(|p| p.status = says.clone()));
}

/// Windows: File Explorer is added (as the board's default drive), with the limit row.
fn win(s: &mut State, change: impl FnOnce(BoardDrive) -> BoardDrive) {
    s.account.source = Some(Box::new(crate::frames::account::source::BoardAccount::new()));
    s.settings.drive = Box::new(change(BoardDrive::new().with_sync(|p| p.not_uploaded = None)));
    open_on(s, "DW-0746");
}

pub const SCENES: &[Scene<State>] = &[
    ("A-sync", |s| mac(s, plain)),
    ("A-sync-960", |s| mac(s, plain)),
    ("A-sync-loading", |s| {
        mac(s, |d| {
            std::mem::take(d).with_sync(|p| {
                p.downloaded = String::new();
                p.offline = String::new();
            })
        })
    }),
    ("A-sync-offline", |s| {
        status(s, SyncStatus::Running(crate::frames::global::samples::OFFLINE.into()))
    }),
    ("A-sync-paused", |s| status(s, SyncStatus::Paused)),
    ("A-sync-syncing", |s| {
        mac(s, |d| {
            std::mem::take(d).with_sync(|p| {
                p.status = SyncStatus::Running("Syncing".into());
                p.progress = Some(super::super::drive::SyncProgress {
                    files: 12,
                    bytes_left: 48_000_000,
                    bytes_total: 165_000_000,
                });
            })
        })
    }),
    ("A-sync-stopped", |s| {
        status(
            s,
            SyncStatus::Running("Sync stopped · 3 files couldn't upload. They are still on this Mac.".into()),
        )
    }),
    ("A-sync-free-up", |s| {
        mac(s, plain);
        s.settings.dialog = Some(Dialog::FreeUp);
    }),
    ("A-sync-repair", |s| {
        mac(s, plain);
        s.settings.pages.sync.restart = false;
        s.settings.dialog = Some(Dialog::Repair);
    }),
    ("A-sync-restart", |s| {
        mac(s, plain);
        s.settings.pages.sync.restart = true;
        s.settings.dialog = Some(Dialog::Repair);
    }),
    ("A-sync-turn-off", |s| {
        mac(s, plain);
        s.settings.dialog = Some(Dialog::TurnOffExplorer);
    }),
    ("A-sync-turn-off-unsent", |s| {
        mac(s, |d| {
            std::mem::take(d).with_sync(|p| p.not_uploaded = Some((4, "12 MB".into())))
        });
        s.settings.dialog = Some(Dialog::TurnOffExplorer);
    }),
    ("A-finder-adding", |s| finder_state(s, FinderSetup::Adding, None, None)),
    ("A-finder-blocked", |s| {
        finder_state(
            s,
            FinderSetup::UserDisabled,
            Some(FinderFailureReason::UserDisabled),
            None,
        )
    }),
    ("A-finder-disk-image", |s| {
        finder_state(
            s,
            FinderSetup::Missing,
            Some(FinderFailureReason::NotInApplications),
            None,
        )
    }),
    ("A-finder-failed", |s| {
        finder_state(
            s,
            FinderSetup::Failed,
            Some(FinderFailureReason::ExtensionLoading),
            None,
        )
    }),
    ("A-finder-kept", |s| {
        finder_state(s, FinderSetup::Missing, None, Some("Documents, Changes not sent"))
    }),
    ("A-finder-off", |s| finder_state(s, FinderSetup::Missing, None, None)),
    ("A-finder-turn-off-failed", |s| {
        mac(s, plain);
        s.settings.finder.set_work(Work::TurnOffFailed(String::new()));
    }),
    ("A-win-sync-limit", |s| {
        win(s, |d| d);
        s.settings.open_limit(Kept::Downloaded);
    }),
    ("A-win-sync-metered", |s| win(s, BoardDrive::with_metered_wait)),
    ("A-win-explorer-off", |s| {
        win(s, |d| d.with_sync(|p| p.in_explorer = false))
    }),
    ("A-win-explorer-failed", |s| {
        win(s, |d| d.with_sync(|p| p.repair = Repair::Failed))
    }),
];
