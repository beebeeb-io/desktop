//! Only what is true and what works is shown: no "Shared" facts the source does not have, and Share and Copy link
//! only where the engine can do them (a link is to one file; an invitation is to one file or one folder).

use super::source::{Call, FilesFixture};
use super::tests::*;
use crate::frames::shared::parts::table::Kind;
use crate::source::{DriveSource, Listing, SourceError, StorageSummary};
use crate::{init, State};
use rune::{Key, Runtime};

/// The real engine's listing: the board's files with no share facts (its local state holds none).
struct NoShareFacts(super::source::BoardDrive);

impl DriveSource for NoShareFacts {
    fn list(&self, folder: Option<&str>) -> Result<Listing, SourceError> {
        let mut listing = self.0.list(folder)?;
        for item in &mut listing.items {
            item.shared_type = None;
            item.shared_badges.clear();
        }
        Ok(listing)
    }
    fn storage(&self) -> Option<StorageSummary> {
        self.0.storage()
    }
}

fn without_share_facts() -> (Runtime<State>, Calls, Fails) {
    let mut state = init();
    state.source = Box::new(NoShareFacts(super::source::BoardDrive::new()));
    (state.listing, state.list_error) = crate::load(state.source.as_ref(), None);
    spied_on(state)
}

/// The row of the first folder that is not protected.
fn folder_row(rt: &Runtime<State>) -> String {
    let at = rt.state.listing.items.iter().position(|i| i.is_folder && !i.is_protected);
    format!("row-{}", at.expect("the board has a folder"))
}

fn menu_on(rt: &mut Runtime<State>, row: &str) -> Vec<String> {
    right_click(rt, &format!("{row}-date"));
    menu_labels(rt)
}

fn has(list: &[String], label: &str) -> bool {
    list.iter().any(|l| l == label)
}

#[test]
fn a_list_with_no_share_facts_has_no_shared_column_and_says_nothing_about_sharing() {
    let (mut rt, _, _) = without_share_facts();
    click(&mut rt, "row-8-date");
    assert!(find(&rt, "col-shared").is_none(), "no empty Shared column");
    assert!(find(&rt, "row-8-dash").is_none(), "no cell for it either");
    assert!(find(&rt, "col-date").is_some() && find(&rt, "col-size").is_some() && find(&rt, "col-pc").is_some());
    assert!(find(&rt, "detail-name").is_some(), "the panel is open");
    assert!(find(&rt, "detail-shared-value").is_none(), "no Shared row in the panel");
    let said = info(&rt, "row-8").label.unwrap();
    assert!(!said.contains("shared"), "{said}");
}

#[test]
fn a_list_with_a_known_share_keeps_the_column_and_shows_only_what_is_known() {
    let mut rt = runtime();
    assert!(find(&rt, "col-shared").is_some());
    let said = info(&rt, "row-7").label.unwrap();
    assert!(said.contains("shared by link"), "{said}");
    let folder = folder_row(&rt);
    if rt.state.listing.items[folder[4..].parse::<usize>().unwrap()].shared_badges.is_empty() {
        assert!(!info(&rt, &folder).label.unwrap().contains("shared"));
    }
    click(&mut rt, "row-7-date");
    assert_eq!(info(&rt, "detail-shared-value").text.as_deref(), Some("Anyone with the link"));
}

#[test]
fn one_file_offers_share_and_copy_link_and_one_folder_only_share() {
    let mut rt = runtime();
    let labels = menu_on(&mut rt, "row-6");
    assert!(has(&labels, "Share\u{2026}") && has(&labels, "Copy link") && has(&labels, "Version history\u{2026}"));
    press(&mut rt, Key::Escape, NONE);
    let folder = folder_row(&rt);
    let labels = menu_on(&mut rt, &folder);
    assert!(has(&labels, "Share\u{2026}"), "a folder can have people invited: {labels:?}");
    assert!(!has(&labels, "Copy link"), "no link to a folder: {labels:?}");
    assert!(!has(&labels, "Version history\u{2026}"), "a folder has no versions: {labels:?}");
}

#[test]
fn a_folders_share_dialog_invites_and_offers_no_link() {
    let (mut rt, calls, _) = spied();
    let folder = folder_row(&rt);
    click(&mut rt, &format!("{folder}-date"));
    assert!(find(&rt, "versions").is_none(), "no Version history button for a folder");
    click(&mut rt, "share");
    assert!(find(&rt, "btn-1").is_some(), "Invite someone");
    assert!(find(&rt, "btn-0").is_none(), "no Copy link");
    assert!(find(&rt, "item-0-0").is_none() && find(&rt, "dlg-text-0").is_none(), "no link choices");
    rt.update(|s, tx| s.share_copy_link(tx));
    assert!(!asked(&calls).iter().any(|c| matches!(c, Call::ShareLink(..) | Call::CopyLink(..))));
}

#[test]
fn several_items_offer_neither_share_nor_copy_link() {
    let (mut rt, _, _) = spied();
    click(&mut rt, "row-6-date");
    click_with(&mut rt, "row-7-date", CTRL);
    assert!(find(&rt, "selbar").is_some());
    assert!(find(&rt, "selbar-share").is_none(), "the selection bar");
    assert!(find(&rt, "selbar-keep").is_some() && find(&rt, "selbar-move").is_some());
    let labels = menu_on(&mut rt, "row-7");
    assert!(!has(&labels, "Share\u{2026}") && !has(&labels, "Copy link"), "{labels:?}");
    assert!(has(&labels, "Move\u{2026}"));
    press(&mut rt, Key::Escape, NONE);
    rt.update(|s, tx| s.ask_share(tx));
    assert!(rt.state.actions.dialog.is_none(), "no dialog for several");
}

#[test]
fn preview_is_dimmed_and_space_does_nothing_where_this_source_cannot_draw_it() {
    let fixture = FilesFixture {
        unpreviewable: vec!["contract".into()],
        ..FilesFixture::default()
    };
    let mut state = init();
    state.actions.source = Box::new(fixture);
    let mut rt = runtime_of(state);
    click(&mut rt, "row-6-date");
    assert!(!rt.state.can_preview());
    press(&mut rt, Key::Text(" ".into()), NONE);
    assert!(rt.state.actions.dialog.is_none());
}

#[test]
fn a_link_to_a_folder_offers_no_copy_link() {
    let mut board = crate::frames::shared::source::BoardShared::new();
    board.set_link_kind("l-budget", Kind::Folder);
    let mut rt = crate::frames::shared::tests::runtime(crate::frames::shared::scenes::dw_0502);
    let at = rt.state.frames.shared.source.people().len();
    rt.state.frames.shared.source = Box::new(board);
    rt.state.frames.shared.selected = Some(at);
    rt.state.frames.shared.menu = Some(crate::frames::shared::parts::menu::Open::at(500.0, 200.0));
    crate::frames::shared::tests::settle(&mut rt);
    assert!(rt.find("mi-stop-sharing").is_some(), "the link's menu is open");
    assert!(rt.find("mi-copy-link").is_none());
}
