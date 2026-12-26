//! Shared: the switch, the invitation, selection and the intents, by pointer and by keyboard.

use super::Tab;
use crate::frames::Intent;
use crate::{State, init, view};
use rune::{Env, Key, KeyEvent, Mods, Runtime};

/// A window on a scene, wired as `main` wires the app: `AppSpec::on_key` gets the keys that arrive
/// while nothing has focus.
pub(crate) fn runtime(scene: fn(&mut State)) -> Runtime<State> {
    let mut state = init();
    scene(&mut state);
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (1278.0, 798.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    settle(&mut rt);
    rt
}

/// The smallest window the lists are looked at in: 960 x 640.
pub(crate) fn small_window(scene: fn(&mut State)) -> Runtime<State> {
    let mut state = init();
    scene(&mut state);
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (960.0, 640.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    settle(&mut rt);
    rt
}

/// The first row lies whole in the list's own height, under the message that ends with the element keyed `message`.
pub(crate) fn first_row_is_in_view_under(rt: &Runtime<State>, message: &str) {
    let [_, my, _, mh] = info(rt, message).rect;
    let [_, ly, _, lh] = info(rt, "rows").rect;
    let [_, y, _, h] = info(rt, "row-0").rect;
    assert!(mh > 0.0 && h > 0.0, "{message} is {mh} high, the first row {h}");
    assert!(y >= my + mh, "the first row at {y} lies under {message}, which ends at {}", my + mh);
    assert!(
        y >= ly && y + h <= ly + lh && ly + lh <= 640.0,
        "the first row ({y}, {h}) lies in the list ({ly}, {lh}), and the list in the window"
    );
}

/// Draw, and let what moves or leaves come to rest.
pub(crate) fn settle(rt: &mut Runtime<State>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
}

pub(crate) fn info(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no element keyed {key}"))
}

pub(crate) fn click(rt: &mut Runtime<State>, key: &str) {
    let r = info(rt, key).rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// The key of the element that has keyboard focus.
pub(crate) fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

/// A secondary press at a point (window points).
pub(crate) fn right_click_at(rt: &mut Runtime<State>, x: f32, y: f32) {
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(rt);
}

pub(crate) fn press_with(rt: &mut Runtime<State>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

pub(crate) fn alt() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

pub(crate) fn space() -> Key {
    Key::Text(" ".into())
}

/// The section reached as in the running app: from Files, by the sidebar.
pub(crate) fn visited(section: crate::shell::app::Section) -> Runtime<State> {
    let mut state = init();
    crate::frames::go(&mut state, section);
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (1278.0, 798.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    settle(&mut rt);
    rt
}

pub(crate) fn press(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

#[test]
fn the_switch_shows_each_list_and_new_request_only_on_requests() {
    let mut rt = runtime(super::scenes::dw_0501);
    assert!(rt.find("card-0").is_some() && rt.find("row-3").is_some() && rt.find("row-4").is_none());
    assert!(rt.find("btn-new-request").is_none(), "New request is Requests' button");
    click(&mut rt, "seg-0-by-me");
    assert_eq!(rt.state.frames.shared.tab, Tab::ByMe);
    assert!(rt.find("item-0-2").is_some() && rt.find("item-1-2").is_some() && rt.find("row-0").is_none());
    click(&mut rt, "seg-0-requests");
    assert!(rt.find("item-0-3").is_some() && rt.find("btn-new-request").is_some());
    click(&mut rt, "btn-new-request");
    assert_eq!(rt.state.frames.intents, vec![Intent::Frame("DW-0504")]);
}

#[test]
fn accept_moves_the_invitation_into_the_list_and_decline_removes_it() {
    let mut rt = runtime(super::scenes::dw_0501);
    click(&mut rt, "btn-accept");
    assert!(rt.find("card-0").is_none(), "the card goes");
    assert_eq!(info(&rt, "row-0-name").text.as_deref(), Some("Autumn shoot"));
    assert!(rt.find("row-4").is_some(), "five rows now");
    assert!(
        rt.find("Shared-pill").is_none(),
        "nothing waits: no pill in the sidebar"
    );

    let mut rt = runtime(super::scenes::dw_0501);
    click(&mut rt, "btn-decline");
    assert!(rt.find("card-0").is_none() && rt.find("row-4").is_none() && rt.find("row-3").is_some());
}

#[test]
fn arrows_select_and_enter_asks_to_open_what_is_selected() {
    let mut rt = runtime(super::scenes::dw_0501);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.frames.shared.selected, Some(1));
    for _ in 0..9 {
        press(&mut rt, Key::Down);
    }
    assert_eq!(rt.state.frames.shared.selected, Some(3), "stops at the last row");
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.frames.intents, vec![Intent::OpenItem("s-harbourlight".into())]);

    // By me: a share with people opens People with access, here (DW-0511): nothing is asked of
    // another frame.
    let mut rt = runtime(super::scenes::dw_0502);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.frames.shared.dialog, Some(people_of("p-lisbon")));
    assert!(rt.find("dialog-people").is_some() && rt.state.frames.intents.is_empty());
}

/// People with access to a share, as it opens (DW-0511).
fn people_of(share: &str) -> super::dialogs::Dialog {
    super::dialogs::Dialog::People {
        share: share.into(),
        key_changed: None,
    }
}

#[test]
fn roles_and_names_are_the_boards() {
    let rt = runtime(super::scenes::dw_0501);
    let well = info(&rt, "seg-0");
    assert_eq!(
        (Some(well.role), well.label.as_deref()),
        (Some("tablist"), Some("Shared"))
    );
    let tab = info(&rt, "seg-0-with-me");
    assert_eq!(
        (Some(tab.role), tab.label.as_deref()),
        (Some("tab"), Some("With me, 5"))
    );
    assert!(tab.focusable, "a tab takes the keyboard");
    let accept = info(&rt, "btn-accept");
    assert_eq!(
        (Some(accept.role), accept.label.as_deref()),
        (Some("button"), Some("Accept"))
    );
    assert!(accept.focusable);
    assert_eq!(info(&rt, "row-0").label.as_deref(), Some("Studio assets"));
    assert_eq!(
        info(&rt, "card-0").label.as_deref(),
        Some("Waiting for you: Autumn shoot")
    );
}

#[test]
fn an_account_with_nothing_shared_shows_the_three_empty_states() {
    for (scene, title) in [
        (super::scenes::dw_0508 as fn(&mut State), "Nothing shared with you"),
        (super::scenes::dw_0509, "You haven't shared anything"),
        (super::scenes::dw_0510, "No file requests"),
    ] {
        let rt = runtime(scene);
        assert_eq!(info(&rt, "shared-empty-title").text.as_deref(), Some(title));
        assert_eq!(info(&rt, "item-count").text.as_deref(), Some("No items"));
        assert!(rt.find("row-0").is_none() && rt.find("item-0-0").is_none());
    }
    let mut rt = runtime(super::scenes::dw_0510);
    click(&mut rt, "btn-new-request-2");
    assert_eq!(rt.state.frames.intents, vec![Intent::Frame("DW-0504")]);
}

#[test]
fn the_menu_is_the_boards_takes_the_keyboard_and_does_what_it_says() {
    use super::source::RequestState;
    // DW-0505: roles, names, and the keys the board shows.
    let mut rt = runtime(super::scenes::dw_0505);
    let menu = info(&rt, "menu");
    assert_eq!(
        (Some(menu.role), menu.label.as_deref()),
        (Some("menu"), Some("Shared with you"))
    );
    let leave = info(&rt, "mi-leave");
    assert_eq!(
        (Some(leave.role), leave.label.as_deref()),
        (Some("menuitem"), Some("Leave\u{2026}"))
    );
    assert!(leave.focusable);
    assert!(
        rt.find("mi-rename").is_none() && rt.find("mi-move-to").is_none(),
        "no Rename or Move on someone else's file"
    );
    // Up from Leave… is Details; Enter asks for the details panel and closes the menu.
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.frames.shared.menu.as_ref().map(|m| m.hot), Some(4));
    press(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.frames.intents,
        vec![Intent::About("DW-0411", "s-brand-review".into())]
    );
    assert!(rt.find("menu").is_none(), "the menu closes");

    // Escape closes it and does nothing.
    let mut rt = runtime(super::scenes::dw_0505);
    press(&mut rt, Key::Escape);
    assert!(rt.find("menu").is_none() && rt.state.frames.intents.is_empty());

    // Make available offline changes the row's PC state.
    let mut rt = runtime(super::scenes::dw_0505);
    click(&mut rt, "mi-make-available-offline");
    assert_eq!(
        rt.state.frames.shared.source.with_me()[1].pc,
        Some(crate::ui::file_list::PcState::AvailableOffline)
    );

    // DW-0506: Stop sharing ends the link straight away; the selection stays in the list.
    let mut rt = runtime(super::scenes::dw_0506);
    click(&mut rt, "mi-stop-sharing");
    assert_eq!(rt.state.frames.shared.source.links().len(), 3, "it asks first");
    confirm(&mut rt);
    assert_eq!(rt.state.frames.shared.source.links().len(), 2);
    assert!(rt.find("menu").is_none() && rt.find("item-1-2").is_none());
    // A share with people offers People and Stop sharing only.
    let mut rt = runtime(super::scenes::dw_0502);
    rt.state.frames.shared.selected = Some(0);
    rt.state.frames.shared.menu = Some(super::parts::menu::Open::at(500.0, 200.0));
    settle(&mut rt);
    assert!(
        rt.find("mi-people").is_some() && rt.find("mi-stop-sharing").is_some() && rt.find("mi-copy-link").is_none()
    );
    click(&mut rt, "mi-people");
    assert_eq!(rt.state.frames.shared.dialog, Some(people_of("p-lisbon")));
    assert!(rt.find("menu").is_none() && rt.state.frames.intents.is_empty());
    // A link has no list of people (whoever has it can open it): its People is asked of
    // another frame, as before.
    let mut rt = runtime(super::scenes::dw_0506);
    click(&mut rt, "mi-people");
    assert_eq!(
        rt.state.frames.intents,
        vec![Intent::About("DW-0511", "l-budget".into())]
    );
    assert_eq!(rt.state.frames.shared.dialog, None);

    // DW-0507: Close request closes it; a closed request then offers View files and Remove.
    let mut rt = runtime(super::scenes::dw_0507);
    press(&mut rt, Key::End);
    press(&mut rt, Key::Enter);
    confirm(&mut rt);
    assert_eq!(rt.state.frames.shared.source.requests()[1].state, RequestState::Closed);
    rt.state.frames.shared.menu = Some(super::parts::menu::Open::at(520.0, 222.0));
    settle(&mut rt);
    assert!(rt.find("mi-view-files").is_some() && rt.find("mi-remove").is_some() && rt.find("mi-copy-link").is_none());
    click(&mut rt, "mi-remove");
    assert_eq!(rt.state.frames.shared.source.requests().len(), 3);
}

/// Answers the confirmation that is open (Stop sharing, Close request, Leave): what its button asks, taken as the
/// shell's drain takes it.
fn confirm(rt: &mut Runtime<State>) {
    use super::dialogs::Dialog;
    let (tag, id) = match rt.state.frames.shared.dialog.clone() {
        Some(Dialog::ConfirmStop { id }) => ("confirm-stop", id),
        Some(Dialog::ConfirmClose { id }) => ("confirm-close", id),
        Some(Dialog::ConfirmLeave { id }) => ("confirm-leave", id),
        other => panic!("no confirmation is open: {other:?}"),
    };
    rt.update(|s, tx| assert!(super::actions_items::take(s, tx, &Intent::Do(tag, id))));
    settle(rt);
}

// ---- The review of PR 293 ----

/// P1-1: the Menu key acts on the item that is highlighted, never on the one that was clicked.
#[test]
fn the_menu_key_opens_the_menu_of_the_highlighted_item() {
    // Click Budget 2026.xlsx, Down: Harbour.heic is highlighted AND focused.
    let mut rt = runtime(super::scenes::dw_0502);
    click(&mut rt, "item-1-0");
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.frames.shared.selected, Some(4));
    assert_eq!(
        focused(&rt).as_deref(),
        Some("item-1-1"),
        "focus goes with the selection"
    );
    press(&mut rt, Key::ContextMenu);
    assert!(rt.find("menu").is_some());
    assert_eq!(rt.state.frames.shared.selected, Some(4), "still Harbour.heic");
    press(&mut rt, Key::End);
    press(&mut rt, Key::Enter);
    confirm(&mut rt);
    let left: Vec<String> = rt
        .state
        .frames
        .shared
        .source
        .links()
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(
        left,
        ["l-budget", "l-quote"],
        "the link to Harbour.heic is the one stopped"
    );

    // Arrows only, focus nowhere before: the Menu key opens the selected item's menu.
    let mut rt = runtime(super::scenes::dw_0501);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::ContextMenu);
    assert!(rt.find("menu").is_some(), "a selection made by arrows has a menu");
    assert_eq!(rt.state.frames.shared.selected, Some(1));
    // Shift+F10 is the same key.
    press(&mut rt, Key::Escape);
    assert!(rt.find("menu").is_none());
    assert_eq!(
        focused(&rt).as_deref(),
        Some("row-1"),
        "Escape gives focus back to the row"
    );
    press_with(
        &mut rt,
        Key::Function(10),
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    assert!(rt.find("menu").is_some());
    // The keyboard's menu hangs under its row, inside the window.
    let (menu, row) = (info(&rt, "menu").rect, info(&rt, "row-1").rect);
    assert!(
        (menu[1] - (row[1] + row[3])).abs() <= 3.0,
        "under the row: {menu:?} {row:?}"
    );
}

/// P2-1: a menu opened at the window's edge stays inside the window.
#[test]
fn a_menu_opened_at_the_edge_stays_inside_the_window() {
    let mut rt = runtime(super::scenes::dw_0501);
    // Rates 2026.xlsx, 18 points from the right edge.
    let row = info(&rt, "row-3").rect;
    right_click_at(&mut rt, 1260.0, row[1] + row[3] / 2.0);
    let menu = info(&rt, "menu").rect;
    assert!(
        menu[0] >= 0.0 && menu[0] + menu[2] <= 1278.0,
        "inside left and right: {menu:?}"
    );
    // At the bottom edge it opens upward.
    let mut rt = runtime(super::scenes::dw_0501);
    right_click_at(&mut rt, 600.0, 790.0);
    if let Some(menu) = rt.find("menu").map(|_| info(&rt, "menu").rect) {
        assert!(
            menu[1] >= 0.0 && menu[1] + menu[3] <= 798.0,
            "inside top and bottom: {menu:?}"
        );
    }
    // The arithmetic, at each edge and in the middle.
    use super::parts::menu::fit;
    assert_eq!(fit((430.0, 262.0), (220.0, 205.0), (1278.0, 798.0)), (430.0, 262.0));
    assert_eq!(fit((1260.0, 262.0), (220.0, 205.0), (1278.0, 798.0)), (1040.0, 262.0));
    assert_eq!(fit((430.0, 700.0), (220.0, 205.0), (1278.0, 798.0)), (430.0, 495.0));
    assert_eq!(fit((100.0, 100.0), (220.0, 205.0), (200.0, 150.0)), (0.0, 0.0));
}

/// P2-2: in the menu, Tab moves the lit item with focus, and the pointer lights one item.
#[test]
fn in_the_menu_tab_and_the_pointer_move_the_one_lit_item() {
    let mut rt = runtime(super::scenes::dw_0501);
    click(&mut rt, "row-1");
    press(&mut rt, Key::ContextMenu);
    assert_eq!(rt.state.frames.shared.menu.as_ref().map(|m| m.hot), Some(0));
    for _ in 0..3 {
        press(&mut rt, Key::Tab);
    }
    assert_eq!(rt.state.frames.shared.menu.as_ref().map(|m| m.hot), Some(3));
    assert_eq!(
        focused(&rt).as_deref(),
        Some(
            format!(
                "mi-show-in-{}",
                crate::ui::settings_shell::slug(beebeeb_engine::os_words::file_manager())
            )
            .as_str()
        ),
        "focus is on the lit item"
    );
    press(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.frames.intents,
        vec![Intent::About("DW-1180", "s-brand-review".into())],
        "Enter picks the item Tab went to"
    );

    // The pointer: the item it enters is the lit one, and the only one washed.
    let mut rt = runtime(super::scenes::dw_0505);
    let r = info(&rt, "mi-preview").rect;
    rt.pointer_move(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    settle(&mut rt);
    assert_eq!(rt.state.frames.shared.menu.as_ref().map(|m| m.hot), Some(1));
    press(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.frames.intents,
        vec![Intent::Do("preview", "s-brand-review".into())]
    );
}

/// P2-3: the keys the menu shows are keys.
#[test]
fn the_keys_the_menu_shows_do_what_its_items_do() {
    let mut rt = runtime(super::scenes::dw_0501);
    press(&mut rt, Key::Down);
    press_with(&mut rt, Key::Enter, alt());
    assert_eq!(
        rt.state.frames.intents,
        vec![Intent::About("DW-0411", "s-studio-assets".into())],
        "Alt+Enter is Details, not Open"
    );
    press(&mut rt, space());
    assert_eq!(
        rt.state.frames.intents.last(),
        Some(&Intent::Do("preview", "s-studio-assets".into()))
    );
    // A link's menu shows neither key: they do nothing there.
    let mut rt = runtime(super::scenes::dw_0502);
    click(&mut rt, "item-1-0");
    press_with(&mut rt, Key::Enter, alt());
    press(&mut rt, space());
    assert!(rt.state.frames.intents.is_empty(), "{:?}", rt.state.frames.intents);
}

/// P2-4: the three dots are a button that opens the item's menu.
#[test]
fn the_more_button_opens_its_items_menu() {
    let mut rt = runtime(super::scenes::dw_0502);
    let more = info(&rt, "item-0-0-more-btn");
    assert_eq!(
        (Some(more.role), more.label.as_deref()),
        (Some("button"), Some("More actions for Lisbon trip"))
    );
    click(&mut rt, "item-0-0-more-btn");
    assert_eq!(rt.state.frames.shared.selected, Some(0));
    assert!(rt.find("mi-people").is_some() && rt.find("mi-stop-sharing").is_some());
    let menu = info(&rt, "menu").rect;
    assert!(menu[0] + menu[2] <= 1278.0, "inside the window: {menu:?}");
    // A link's and a request's too.
    press(&mut rt, Key::Escape);
    click(&mut rt, "item-1-2-more-btn");
    assert_eq!(rt.state.frames.shared.selected, Some(5));
    assert!(rt.find("mi-copy-link").is_some());
    let mut rt = runtime(super::scenes::dw_0503);
    click(&mut rt, "item-0-3-more-btn");
    assert_eq!(rt.state.frames.shared.selected, Some(3));
    assert!(rt.find("menu").is_some());
}

/// P2-5: "Click the people: People with access DW-0511".
#[test]
fn a_click_on_the_people_opens_people_with_access() {
    let mut rt = runtime(super::scenes::dw_0502);
    let people = info(&rt, "item-0-1-people");
    assert_eq!(
        (Some(people.role), people.label.as_deref()),
        (Some("button"), Some("People with access to Invoices 2026"))
    );
    click(&mut rt, "item-0-1-people");
    assert_eq!(rt.state.frames.shared.dialog, Some(people_of("p-invoices")));
    assert_eq!(info(&rt, "item-2-1-title").text.as_deref(), Some("Priya Shah"));
    assert!(rt.state.frames.intents.is_empty());
    assert_eq!(rt.state.frames.shared.selected, Some(1));
}

/// P2-6: the switch moves with Left and Right, Down goes into the list, and the list and the
/// switch are one Tab stop each.
#[test]
fn the_switch_and_the_list_take_the_arrows_and_are_one_tab_stop_each() {
    let mut rt = runtime(super::scenes::dw_0501);
    click(&mut rt, "seg-0-by-me");
    assert_eq!(focused(&rt).as_deref(), Some("seg-0-by-me"));
    press(&mut rt, Key::Down);
    assert_eq!(
        rt.state.frames.shared.selected,
        Some(0),
        "Down from the switch goes into the list"
    );
    assert_eq!(focused(&rt).as_deref(), Some("item-0-0"));

    let mut rt = runtime(super::scenes::dw_0501);
    click(&mut rt, "seg-0-by-me");
    press(&mut rt, Key::Right);
    assert_eq!(rt.state.frames.shared.tab, Tab::Requests);
    assert_eq!(focused(&rt).as_deref(), Some("seg-0-requests"));
    press(&mut rt, Key::Right);
    assert_eq!(rt.state.frames.shared.tab, Tab::Requests, "stops at the last tab");
    press(&mut rt, Key::Left);
    press(&mut rt, Key::Left);
    assert_eq!(rt.state.frames.shared.tab, Tab::WithMe);

    // Tab from the switch: one stop in the list, then out of it.
    let mut rt = runtime(super::scenes::dw_0503);
    click(&mut rt, "seg-0-requests");
    let mut stops = Vec::new();
    for _ in 0..40 {
        press(&mut rt, Key::Tab);
        stops.push(focused(&rt).unwrap_or_default());
    }
    let in_list = stops
        .iter()
        .filter(|k| k.starts_with("item-0-"))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(in_list.len(), 1, "the four requests are one Tab stop: {stops:?}");
    let tabs = stops
        .iter()
        .filter(|k| k.starts_with("seg-0-"))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(tabs.len(), 1, "the switch is one Tab stop: {stops:?}");
}

/// P2-7: the status line's words and a photo's thumbnail are the source's, not a view's.
#[test]
fn the_status_words_and_thumbnails_come_from_the_sources() {
    struct OtherPc;
    impl crate::frames::PcStatus for OtherPc {
        fn sync_words(&self) -> String {
            "Syncing 3 items".into()
        }
        fn summary(&self) -> String {
            concat!("1 on ", beebeeb_engine::device_word!()).into()
        }
    }
    let mut rt = runtime(super::scenes::dw_0508);
    assert_eq!(info(&rt, "status-text").text.as_deref(), Some("Up to date"));
    rt.state.frames.pc = Box::new(OtherPc);
    settle(&mut rt);
    assert_eq!(info(&rt, "status-text").text.as_deref(), Some("Syncing 3 items"));
    assert_eq!(
        info(&rt, "status-details").text.as_deref(),
        Some(concat!("1 on ", beebeeb_engine::device_word!()))
    );

    // A photo without a thumbnail draws the plain tile with a glyph, not the board's sample.
    use super::parts::table::{Kind, Thumb};
    let rt = crate::frames::shared::tests::runtime(crate::frames::trash::scenes::dw_0747);
    assert!(
        rt.find("row-3-icon").is_none(),
        "the fixture's photo has its sample picture"
    );
    assert_eq!(
        rt.state.frames.trash.source.items()[3].kind,
        Kind::Photo(Some(Thumb::BoardLeaves))
    );
    let mut rt = rt;
    let mut items = rt.state.frames.trash.source.items();
    items[3].kind = Kind::Photo(None);
    rt.state.frames.trash.source = Box::new(crate::frames::trash::source::BoardTrash::of(items));
    settle(&mut rt);
    assert!(rt.find("row-3-icon").is_some(), "no pixels: a glyph, not a picture");
}

/// P2-8: the search field of these sections is their own, and Enter asks for the search.
#[test]
fn the_search_field_is_not_files_and_enter_asks_for_the_search() {
    let mut rt = runtime(super::scenes::dw_0501);
    click(&mut rt, crate::ui::keys::SEARCH_KEY);
    for c in ["c", "o", "n"] {
        press(&mut rt, Key::Text(c.into()));
    }
    assert_eq!(rt.state.frames.search.text, "con");
    assert_eq!(rt.state.search.text, "", "Files' field is not typed into");
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.frames.intents, vec![Intent::Do("search", "con".into())]);
}

/// P2-9: Back is live when there is somewhere to go back to, and goes there.
#[test]
fn back_is_live_after_files_and_goes_back() {
    // The board's frame: the window's first place, Back and Forward dimmed.
    let rt = runtime(super::scenes::dw_0501);
    assert!(!info(&rt, "back").focusable && !info(&rt, "forward").focusable);
    // The running app: Files, then Shared.
    let mut rt = visited(crate::shell::app::Section::Shared);
    assert!(info(&rt, "back").focusable, "Back is live after Files");
    assert!(!info(&rt, "forward").focusable);
    click(&mut rt, "back");
    assert!(
        rt.state.sidebar_section == crate::ui::sidebar::SidebarSection::Files,
        "Back went to Files"
    );
}

/// With me: Details and the read-only Preview of a file shared with the person, taken by the shell's poll and drawn
/// from Shared's own row; its preview reads this PC's copy first.
#[test]
fn shared_with_me_details_and_preview() {
    use crate::frames::files::actions_data::Previewed;
    use crate::frames::item::Origin;
    use crate::frames::item::source::ReadFrom;
    use crate::frames::item::tests::{facts, polled, previews};
    let mut rt = polled(super::scenes::dw_0505);
    let counts = previews(&mut rt, Previewed::NotYet);
    click(&mut rt, "mi-details");
    assert_eq!(
        rt.state.frames.shared.dialog,
        Some(super::dialogs::Dialog::Details {
            origin: Origin::Shared,
            id: "s-brand-review".into()
        })
    );
    assert_eq!(info(&rt, "dlg-file-name").text.as_deref(), Some("Brand review.pdf"));
    let drawn = facts(&rt, 0);
    assert_eq!(
        drawn,
        [
            ("Size".to_string(), "2.4 MB".to_string()),
            ("Shared on".to_string(), "27 Oct 2026".to_string()),
            ("From".to_string(), "Priya Shah".to_string()),
            (
                concat!("On ", beebeeb_engine::device_word!()).to_string(),
                "Yes".to_string()
            ),
            ("Encrypted".to_string(), "Yes, end to end".to_string()),
        ]
    );
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.frames.shared.dialog, None);
    // Space on the row: Preview, read from this PC first.
    assert_eq!(focused(&rt).as_deref(), Some("row-1"));
    press(&mut rt, space());
    assert_eq!(
        rt.state.frames.shared.dialog,
        Some(super::dialogs::Dialog::Preview {
            origin: Origin::Shared,
            id: "s-brand-review".into()
        })
    );
    assert_eq!(counts.borrow().last_from, Some(ReadFrom::ThisPcFirst));
    // Shared's Open is not taken up yet: its words point nowhere.
    assert_eq!(
        info(&rt, "pv-blank-text").text.as_deref(),
        Some("Brand review.pdf \u{00B7} 2.4 MB")
    );
}

// ---- A finished check reads the lists again ----

mod reread {
    use super::super::parts::menu::Open;
    use super::super::parts::table::{Extra, Kind, Row};
    use super::super::source::{
        Access, BoardShared, Invitation, InviteResult, LinkShare, Member, PeopleShare, Pumped, Request, SharedSource,
    };
    use super::{click, runtime, settle};
    use crate::State;
    use rune::Runtime;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What a read brings, as a test sets it: rows that arrive at the top of With me, ids that leave it.
    #[derive(Default)]
    struct Held {
        refreshed: usize,
        arrives: Vec<Row>,
        arrived: Vec<Row>,
        leaves: Vec<String>,
        gone: Vec<String>,
        dirty: bool,
    }

    /// The board's lists, with a read that lands when the window asks again.
    struct Moving(BoardShared, Rc<RefCell<Held>>);

    impl SharedSource for Moving {
        fn invitations(&self) -> Vec<Invitation> {
            self.0.invitations()
        }
        fn with_me(&self) -> Vec<Row> {
            let held = self.1.borrow();
            let mut rows: Vec<Row> = held.arrived.clone();
            rows.extend(self.0.with_me());
            rows.retain(|row| !held.gone.contains(&row.id));
            rows
        }
        fn people_shares(&self) -> Vec<PeopleShare> {
            self.0.people_shares()
        }
        fn links(&self) -> Vec<LinkShare> {
            self.0.links()
        }
        fn requests(&self) -> Vec<Request> {
            self.0.requests()
        }
        fn accept(&mut self, id: &str) -> bool {
            self.0.accept(id)
        }
        fn decline(&mut self, id: &str) -> bool {
            self.0.decline(id)
        }
        fn keep_offline(&mut self, id: &str) -> bool {
            self.0.keep_offline(id)
        }
        fn stop_sharing(&mut self, id: &str) -> bool {
            self.0.stop_sharing(id)
        }
        fn close_request(&mut self, id: &str) -> bool {
            self.0.close_request(id)
        }
        fn remove_request(&mut self, id: &str) -> bool {
            self.0.remove_request(id)
        }
        fn members(&self, share: &str) -> Vec<Member> {
            self.0.members(share)
        }
        fn set_access(&mut self, share: &str, person: &str, access: Access) -> bool {
            self.0.set_access(share, person, access)
        }
        fn remove_access(&mut self, share: &str, person: &str) -> bool {
            self.0.remove_access(share, person)
        }
        fn invite_answer(&mut self) -> Option<(String, InviteResult)> {
            None
        }
        fn refresh(&mut self, _shown: bool) {
            let mut held = self.1.borrow_mut();
            held.refreshed += 1;
            held.dirty = true;
        }
        // The read's answer lands here, between the window's polls, as an engine source's does.
        fn pump(&mut self) -> Pumped {
            let mut held = self.1.borrow_mut();
            let changed = std::mem::take(&mut held.dirty);
            if changed {
                let arrives = std::mem::take(&mut held.arrives);
                held.arrived.splice(0..0, arrives);
                let leaves = std::mem::take(&mut held.leaves);
                held.gone.extend(leaves);
            }
            Pumped {
                changed,
                ..Pumped::default()
            }
        }
    }

    fn row(id: &str, name: &str) -> Row {
        Row {
            id: id.into(),
            name: name.into(),
            kind: Kind::Document,
            date: "2 Nov 2026".into(),
            size: "1 KB".into(),
            extra: Extra::Words(String::new()),
            pc: None,
            newer_not_opened: false,
            bytes: None,
            at: None,
        }
    }

    thread_local! {
        static HELD: RefCell<Option<Rc<RefCell<Held>>>> = const { RefCell::new(None) };
    }

    fn scene(s: &mut State) {
        super::super::scenes::dw_0501(s);
        let held = HELD.with(|h| h.borrow().clone()).expect("the test's held");
        s.frames.shared.source = Box::new(Moving(BoardShared::new(), held));
    }

    fn window() -> (Runtime<State>, Rc<RefCell<Held>>) {
        let held = Rc::new(RefCell::new(Held::default()));
        HELD.with(|h| *h.borrow_mut() = Some(held.clone()));
        let mut rt = runtime(scene);
        poll(&mut rt);
        (rt, held)
    }

    fn poll(rt: &mut Runtime<State>) {
        rt.update(|s, tx| {
            super::super::poll(s, tx);
        });
        settle(rt);
    }

    fn with_me_ids(rt: &Runtime<State>) -> Vec<String> {
        rt.state
            .frames
            .shared
            .source
            .with_me()
            .into_iter()
            .map(|r| r.id)
            .collect()
    }

    /// New shares and a removed one show after a finished check, with no click; the selected share stays selected
    /// (its row moved down, the selection with it) and a menu open for it is about that share, not the row's new
    /// occupant.
    #[test]
    fn a_finished_check_shows_arrivals_and_removals_and_the_selection_stays_with_its_item() {
        let (mut rt, held) = window();
        let before = with_me_ids(&rt);
        assert!(before.len() >= 3, "the board's list: {before:?}");
        click(&mut rt, "row-1");
        let chosen = before[1].clone();
        assert_eq!(rt.state.frames.shared.selected, Some(1));
        rt.update(|s, _| s.frames.shared.menu = Some(Open::at(10.0, 10.0)));
        {
            let mut held = held.borrow_mut();
            held.arrives = vec![row("n1", "New one.pdf"), row("n2", "New two.pdf")];
            held.leaves = vec![before[0].clone()];
        }
        // The menu is open: the read waits.
        super::super::after_a_check(&mut rt.state);
        poll(&mut rt);
        assert_eq!(held.borrow().refreshed, 0, "nothing is read under an open menu");
        assert_eq!(with_me_ids(&rt), before);

        rt.update(|s, _| s.frames.shared.menu = None);
        poll(&mut rt);
        assert_eq!(held.borrow().refreshed, 1, "read once the menu closed");
        let now = with_me_ids(&rt);
        assert_eq!(now[..2], ["n1", "n2"], "arrivals show: {now:?}");
        assert!(!now.contains(&before[0]), "the removed share is gone");
        let at = rt.state.frames.shared.selected.expect("the selection stays");
        assert_eq!(now[at], chosen, "the selection is on its share: row {at} of {now:?}");
    }

    /// A read lands while the menu is open (it was on its way before the menu opened): the menu stays about its item.
    #[test]
    fn a_read_that_lands_under_an_open_menu_leaves_the_menu_on_its_item_and_closes_it_when_the_item_left() {
        let (mut rt, held) = window();
        let before = with_me_ids(&rt);
        click(&mut rt, "row-1");
        rt.update(|s, _| s.frames.shared.menu = Some(Open::at(10.0, 10.0)));
        {
            let mut held = held.borrow_mut();
            held.arrives = vec![row("n1", "New one.pdf")];
            held.dirty = true;
        }
        poll(&mut rt);
        assert!(rt.state.frames.shared.menu.is_some(), "the menu stays");
        assert_eq!(rt.state.frames.shared.selected, Some(2));
        assert_eq!(with_me_ids(&rt)[2], before[1]);

        held.borrow_mut().leaves = vec![before[1].clone()];
        held.borrow_mut().dirty = true;
        poll(&mut rt);
        assert_eq!(
            rt.state.frames.shared.selected, None,
            "its item left: no other is chosen"
        );
        assert!(rt.state.frames.shared.menu.is_none(), "the menu closes with it");
    }
}

/// Item F: a tab's count is '4' or '10+', none for 0, and joins the tab's name.
#[test]
fn the_tabs_show_counts_of_their_lists() {
    use super::parts::controls::count_words;
    assert_eq!(count_words(0), None);
    assert_eq!(count_words(4).as_deref(), Some("4"));
    assert_eq!(count_words(10).as_deref(), Some("10"));
    assert_eq!(count_words(11).as_deref(), Some("10+"));
    let mut rt = runtime(super::scenes::dw_0501);
    click(&mut rt, "seg-0-requests");
    let n = rt.state.frames.shared.snapshot().requests.len();
    assert!(n > 0);
    assert_eq!(
        info(&rt, "seg-0-requests-count").text.as_deref(),
        count_words(n).as_deref()
    );
    assert_eq!(
        info(&rt, "seg-0-requests").label.as_deref(),
        Some(format!("Requests, {}", count_words(n).unwrap()).as_str())
    );
}

/// A message over the list takes its own height only: the rows keep what is left.
#[test]
fn a_message_leaves_the_rows_in_view() {
    fn failed(s: &mut State) {
        super::scenes::dw_0501(s);
        s.frames.shared.notice = Some(super::Notice::RefreshFailed);
    }
    fn refused(s: &mut State) {
        super::scenes::dw_0501(s);
        s.frames.shared.notice = Some(super::Notice::ChangeRefused);
    }
    first_row_is_in_view_under(&small_window(failed), "shared-failed-retry");
    first_row_is_in_view_under(&small_window(refused), "notice");
}
