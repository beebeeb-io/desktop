//! What the window says of an item in a folder somebody else shared: its menu and its details while it is not shared
//! with this account yet, and why it is not edited here. A source of the test's own answers the facts; every id and
//! name is the board's.

use std::path::PathBuf;

use rune::Runtime;

use crate::State;
use crate::frames::files::Toast;
use crate::frames::files::menus::file_menu;
use crate::frames::files::source::{Account, Action, ActionError, Change, Counts, Details, FilesSource, NoEngine, StorageSplit};
use crate::frames::files::tests::{find, info, runtime_of};
use crate::shell::viewer_intents::why_not_edit;
use crate::source::DriveItem;
use crate::ui::menu::Entry;

type R = Result<(), ActionError>;

/// The facts of the folder shown, and the one item in it that is not shared yet.
#[derive(Clone, Copy, Default)]
struct Share {
    in_share: bool,
    read_only: bool,
    closed: Option<&'static str>,
}

#[rustfmt::skip]
impl FilesSource for Share {
    fn counts(&self) -> Option<Counts> { None }
    fn account(&self) -> Option<Account> { None }
    fn storage_split(&self) -> Option<StorageSplit> { None }
    fn sync_state(&self) -> Option<String> { None }
    fn details(&self, item: &DriveItem, folder: &str) -> Details { NoEngine.details(item, folder) }
    fn changed_label(&self, _: &DriveItem) -> Option<String> { None }
    fn can_add(&self, _: Option<&str>) -> bool { !self.read_only }
    fn read_only(&self, _: Option<&str>) -> bool { self.read_only }
    fn in_share(&self, _: Option<&str>) -> bool { self.in_share }
    fn not_shared_yet(&self, id: &str) -> bool { self.closed == Some(id) }
    fn sort_of(&self, _: Option<&str>) -> Option<crate::frames::files::Sort> { None }
    fn set_sort(&mut self, _: Option<&str>, _: crate::frames::files::Sort) {}
    fn trash(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn restore(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn duplicate(&mut self, _: &[DriveItem], _: &[&str]) -> R { Ok(()) }
    fn keep_offline(&mut self, _: &[DriveItem], _: bool) -> R { Ok(()) }
    fn copy_link(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn show_in_file_explorer(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn upload(&mut self, _: Option<&str>, _: &[PathBuf]) -> R { Ok(()) }
    fn new_folder(&mut self, _: Option<&str>, _: &str) -> R { Ok(()) }
    fn rename(&mut self, _: &DriveItem, _: &str) -> R { Ok(()) }
    fn move_to(&mut self, _: &[DriveItem], _: Option<&str>) -> R { Ok(()) }
    fn free_up_space(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open_in_file_explorer(&mut self, _: Option<&str>) -> R { Ok(()) }
    fn changes(&mut self) -> Vec<Change> { Vec::new() }
}

const FILE: &str = "contract";

/// The board's window over `share`, with the item `id` selected and only online.
fn window(share: Share, id: &str) -> State {
    let mut s = crate::init();
    s.actions.source = Box::new(share);
    let row = s.listing.items.iter().position(|item| item.id == id).expect("on the board");
    s.listing.items[row].pc_status = Some("online_only".into());
    s.select_only(row);
    s.show_detail_pane = true;
    s
}

fn ids(s: &State) -> Vec<&'static str> {
    file_menu(s).iter().filter_map(Entry::id).collect()
}

#[test]
fn the_menu_of_a_file_not_shared_yet_offers_nothing_that_opens_it() {
    let closed = Share {
        in_share: true,
        closed: Some(FILE),
        ..Share::default()
    };
    let s = window(closed, FILE);
    assert_eq!(ids(&s), ["show-in-explorer", "details", "move", "trash"]);
    // To be looked at only: nothing that changes it either.
    let s = window(
        Share {
            read_only: true,
            ..closed
        },
        FILE,
    );
    assert_eq!(ids(&s), ["show-in-explorer", "details"]);
    // Another file of the same folder: as every file of a share.
    let s = window(
        Share {
            closed: None,
            ..closed
        },
        FILE,
    );
    let offered = ids(&s);
    let wanted = ["open", "preview", "keep-offline", "rename", "duplicate"];
    assert!(wanted.iter().all(|id| offered.contains(id)));
}

fn details_line(rt: &Runtime<State>) -> Option<String> {
    find(rt, "closed-note-line").and_then(|line| line.text)
}

#[test]
fn the_details_say_who_can_share_it() {
    let folder = crate::init()
        .listing
        .items
        .iter()
        .find(|item| item.is_folder && !item.is_protected)
        .expect("the board lists a folder")
        .id
        .clone();
    let folder: &'static str = Box::leak(folder.into_boxed_str());
    for (id, words) in [
        (
            FILE,
            "This file isn't shared with you yet. Ask its owner to open Beebeeb and share it.",
        ),
        (
            folder,
            "This folder isn't shared with you yet. Ask its owner to open Beebeeb and share it.",
        ),
    ] {
        let closed = Share {
            in_share: true,
            closed: Some(id),
            ..Share::default()
        };
        let rt = runtime_of(window(closed, id));
        assert_eq!(details_line(&rt).as_deref(), Some(words));
        assert!(find(&rt, "offline-card").is_none(), "nothing to keep offline");
        assert!(find(&rt, "detail-actions").is_none(), "nothing to share or to look back at");
    }
    // Shared with this account: no note, and the panel as before.
    let rt = runtime_of(window(Share::default(), FILE));
    assert_eq!(details_line(&rt), None);
    info(&rt, "offline-card");
    info(&rt, "detail-actions");
}

#[test]
fn edit_says_look_only_in_a_folder_to_look_at() {
    const LOOK_ONLY: &str = "You can only look at this file. Its owner can let you edit it.";
    const NOT_ON_A_MAC: &str = "Files others share can't be edited on a Mac yet. Open it on the web to edit it.";
    let look_only = Share {
        in_share: true,
        read_only: true,
        ..Share::default()
    };
    let said = |share: Share, change: fn(&mut DriveItem)| {
        let s = window(share, FILE);
        let mut item = s.selected_items().remove(0);
        change(&mut item);
        why_not_edit(&s, &item)
    };
    assert_eq!(said(look_only, |_| {}), LOOK_ONLY);
    // The protected backup's sentence comes first.
    assert_eq!(
        said(look_only, |item| item.is_protected = true),
        "This file is in a protected backup and can't be edited"
    );
    // A file the folder shown does not list is not judged by that folder.
    assert_ne!(said(look_only, |item| item.id = "of-another-folder".into()), LOOK_ONLY);
    let may_edit = Share {
        read_only: false,
        ..look_only
    };
    assert_eq!(said(may_edit, |_| {}) == NOT_ON_A_MAC, cfg!(target_os = "macos"));
    assert_ne!(said(may_edit, |_| {}), LOOK_ONLY);
}

/// Open, Rename, Duplicate and Make available offline, each with the failure it names.
type Press = (Action, fn(&mut State, &mut rune::Tx));

const PRESSES: [Press; 4] = [
    (Action::Open, |s, tx| {
        s.open_selection(tx);
    }),
    (Action::Rename, |s, tx| {
        s.begin_rename(tx);
    }),
    (Action::Duplicate, |s, tx| {
        s.duplicate_selected(tx);
    }),
    (Action::KeepOffline, |s, tx| {
        s.toggle_keep_offline(tx);
    }),
];

#[test]
fn a_press_on_a_file_not_shared_yet_says_so() {
    let why = ActionError::NotSharedYet { folder: false };
    for (action, press) in PRESSES {
        let closed = Share {
            in_share: true,
            closed: Some(FILE),
            ..Share::default()
        };
        let mut rt = runtime_of(window(closed, FILE));
        rt.update(|s, tx| {
            press(s, tx);
            assert_eq!(s.actions.toast, Some(Toast::Failed(action, why)));
            assert!(s.actions.rename.is_none(), "no name field");
            assert!(!s.offers_try_again(action, why));
            assert_eq!(
                Toast::failure(action, why),
                "This file isn't shared with you yet. Ask its owner to open Beebeeb and share it."
            );
        });
        // Shared with this account: the press says nothing of the kind.
        let open = Share {
            closed: None,
            ..closed
        };
        let mut rt = runtime_of(window(open, FILE));
        rt.update(|s, tx| {
            press(s, tx);
            assert_ne!(s.actions.toast, Some(Toast::Failed(action, why)));
        });
    }
}

#[test]
fn remove_from_this_pc_goes_on_for_a_file_not_shared_yet() {
    let closed = Share {
        in_share: true,
        closed: Some(FILE),
        ..Share::default()
    };
    let mut s = window(closed, FILE);
    let row = s.selected.expect("selected");
    s.listing.items[row].pc_status = Some("available_offline".into());
    let mut rt = runtime_of(s);
    rt.update(|s, tx| {
        s.toggle_keep_offline(tx);
        let why = ActionError::NotSharedYet { folder: false };
        assert_ne!(s.actions.toast, Some(Toast::Failed(Action::RemoveOffline, why)));
        assert_ne!(s.actions.toast, Some(Toast::Failed(Action::KeepOffline, why)));
    });
}
