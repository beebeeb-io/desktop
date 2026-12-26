//! Drawing the dialogs (`super::Dialog`), as the board draws them: the Windows dialog of each
//! Mac sheet (`WinDialog`, the main action first) and of each Mac alert (`WinAlert`).

use super::kit::{self, Field, Foot};
use super::only_yours;
use super::request_menus::Setting;
use super::{Dialog, EMAIL_INPUT, NOTE_INPUT, PASSWORD_INPUT, SafetyNumber, TITLE_INPUT, ask, close, dismiss};
use crate::State;
use crate::frames::Intent;
use crate::frames::shared::parts::controls::{ButtonKind, ButtonSize, button_keyed, button_md};
use crate::frames::shared::source::{Access, Member, PeopleShare, SafetyAsk, SafetyState};
use crate::theme::icons;
use crate::theme::icons_settings as ic;
use crate::theme::scale::space;
use crate::theme::tokens::{Theme, red_text, type_};
use crate::ui::settings_dialog::DIALOG_TITLE;
use crate::ui::settings_list::{self, Item, Role, Trailing};
use crate::ui::settings_notice::{Tone, tile_sized};
use crate::ui::{dialog, kit as ui_kit};
use rune::{El, Icon, Span, Tx, col, el, rich, row};

/// The two accesses, as the switches show them.
const ACCESS: [Access; 2] = [Access::View, Access::Edit];

/// The widths of the two dialogs with fields (`.wn-dlg`, the board's `width`).
const NEW_REQUEST_W: f32 = 460.0;
const INVITE_W: f32 = 440.0;

/// The room a field's text has in a dialog `card` wide: less the body's padding (24 a side),
/// the well's (8 a side) and its line (1 a side).
fn text_w(card: f32) -> f32 {
    card - 2.0 * (24.0 + 8.0 + 1.0)
}

/// The switch's tabs, `access` chosen.
fn access_tabs(access: Access) -> Vec<(&'static str, bool)> {
    ACCESS.iter().map(|a| (a.words(), *a == access)).collect()
}

/// Buttons at the foot's trailing edge (`.wn-dlg-foot`: `justify-content: flex-end`).
pub(super) fn trailing(buttons: Vec<El>) -> El {
    row().center_y().justify_end().children(buttons)
}

/// Buttons from the foot's leading edge (the board's `.flex-1` after them, or a `mr-auto`
/// before the last).
pub(super) fn leading(buttons: Vec<El>) -> El {
    row().center_y().children(buttons).child(spacer())
}

/// The room that pushes what follows it to the foot's far end.
fn spacer() -> El {
    el().key("dlg-foot-gap").grow(1.0)
}

/// The line under a dialog's title, or its paragraph (`.t-sub`).
fn sub(key: &str, words: &str, t: &Theme) -> El {
    ui_kit::label(
        key.to_string(),
        words,
        crate::frames::shared::parts::style::SUB,
        t.text_tertiary,
    )
    .wrap()
}

/// A dialog's small print (`.t-cap`).
pub(super) fn cap(words: &str, t: &Theme) -> El {
    ui_kit::label("dlg-text-0", words, type_::CAPTION, t.text_tertiary).wrap()
}

/// The standard card: the title, the line under it, the body and the foot.
pub(super) fn standard(name: &str, width: f32, title: &str, line: Option<&str>, body: Vec<El>, foot: El, t: &Theme) -> El {
    dialog::card(name, width, title, line.map(dialog::Sub::Wrap), body, foot, t)
}

/// "Lisbon trip · 212 items": the share's name, and how much it holds when that is known.
fn share_line(share: &PeopleShare) -> String {
    match &share.contents {
        Some(contents) => format!("{} \u{00B7} {contents}", share.name),
        None => share.name.clone(),
    }
}

/// New request (DW-0504): its title and note, where the files go, when it expires and how much
/// it takes. The four settings are pop-up menus (`request_menus`); [`new_request_menu`] draws the open one.
fn new_request(s: &State, t: &Theme) -> El {
    let ui = &s.frames.shared;
    let n = ui.lists_behind();
    let title = kit::field(
        &Field {
            key: "field-0",
            label: "Title",
            placeholder: "e.g. Send me your signed contract",
            input_key: TITLE_INPUT,
            inner_w: text_w(NEW_REQUEST_W),
        },
        &ui.fields.title,
        |s: &mut State| &mut s.frames.shared.fields.title,
        |input| input.on_submit(|s: &mut State, tx: &mut Tx| create_link(s, tx)),
        t,
    );
    let note = kit::field(
        &Field {
            key: "field-1",
            label: "Note (optional)",
            placeholder: "Shown on the upload page",
            input_key: NOTE_INPUT,
            inner_w: text_w(NEW_REQUEST_W),
        },
        &ui.fields.note,
        |s: &mut State| &mut s.frames.shared.fields.note,
        |input| input.on_submit(|s: &mut State, tx: &mut Tx| create_link(s, tx)),
        t,
    );
    let pick = &ui.fields.request;
    let setting = |m: usize, icon: &'static Icon, words: &str, which: Setting| {
        let mut item = Item::new(Some(icon), words)
            .trailing(Trailing::Pop {
                choice: pick.words(which)[pick.chosen(which)].clone(),
                open: pick.open == Some(which),
                menu_at: (252.0, 28.0),
            })
            .role(Role::PopUp);
        if m > 0 {
            item = item.ruled();
        }
        settings_list::item(n, m, &item, t)
            .on_press(move |s: &mut State| s.frames.shared.fields.request.toggle(which))
    };
    let settings = kit::rows(
        n,
        "Request settings",
        vec![
            setting(0, &ic::FOLDER, "Files go to", Setting::Folder),
            setting(1, &ic::CLOCK, "Expires", Setting::Expires),
            setting(2, &crate::frames::shared::parts::icons::FILE, "Most files", Setting::Files),
            setting(3, &ic::DATABASE, "Total size", Setting::Size),
        ],
    );
    let body = vec![
        title,
        note,
        kit::list(n, "Request settings", None, settings, None, t),
        cap(
            "Anyone with the link can upload. They can't see other people's files or anything else in this folder.",
            t,
        ),
    ];
    let foot = trailing(vec![
        button_md("Create link", ButtonKind::Amber, Some(&icons::LINK), t)
            .on_press_tx(|s: &mut State, tx: &mut Tx| create_link(s, tx)),
        button_md("Cancel", ButtonKind::Ghost, None, t).on_press(close),
    ]);
    standard("New request", NEW_REQUEST_W, "New request", None, body, foot, t)
}

/// Create link: a request needs a title (the field takes the keyboard while it has none).
/// Making it is the engine's (`actions_new`): recorded with the dialog still open, which it closes.
fn create_link(s: &mut State, tx: &mut Tx) {
    let title = s.frames.shared.fields.title.text.trim().to_string();
    if title.is_empty() {
        tx.focus(TITLE_INPUT, true);
        return;
    }
    ask(s, Intent::Do("create-request", title));
}

/// The open menu of New request (DW-0504), under its setting's row.
fn new_request_menu(s: &State, t: &Theme) -> Option<El> {
    let ui = &s.frames.shared;
    let which = ui.fields.request.open?;
    let (name, m) = match which {
        Setting::Folder => ("Files go to", 0),
        Setting::Expires => ("Expires", 1),
        Setting::Files => ("Most files", 2),
        Setting::Size => ("Total size", 3),
    };
    let chosen = ui.fields.request.chosen(which);
    let items = ui
        .fields
        .request
        .words(which)
        .into_iter()
        .enumerate()
        .map(|(i, words)| {
            crate::ui::settings_controls::menu_item(0, i, &words, i == chosen, false, t)
                .on_press(move |s: &mut State| s.frames.shared.fields.request.choose(which, i))
        })
        .collect();
    Some(
        crate::ui::settings_controls::menu(0, name, 150.0, items, t)
            .anchored(format!("item-{}-{m}-menu-at", ui.lists_behind()), rune::Side::Bottom, rune::Align::Start, 0.0)
            .modal(true, |s: &mut State| s.frames.shared.fields.request.open = None),
    )
}

/// What People says of a person whose access is changing, and under one whose change did not end well (DW-0525d).
const CHANGING: &str = "Changing\u{2026}";
const CHANGE_FAILED: &str = "Couldn't make that change. Nothing was changed.";
const CHANGE_PARTLY: &str = "Couldn't finish that change. Try again.";

/// The line under a person's name in People: the address (the owner's with "You"), and "Invited, waiting" while they
/// are invited. An address that is the name already does not stand here again; `None`: nothing is left to say.
fn person_line(member: &Member) -> Option<String> {
    let named = member.name.to_lowercase() != member.email.to_lowercase();
    let mut parts = Vec::new();
    if named {
        parts.push(member.email.as_str());
    }
    if member.you {
        parts.push("You");
    }
    if member.invited {
        parts.push(only_yours::INVITED);
    }
    (!parts.is_empty()).then(|| parts.join(" \u{00B7} "))
}

/// One person's row in People (DW-0511, DW-0525d): their avatar, their name and [`person_line`]. The owner has no
/// choice; anyone else has the access dropdown on their own row (DW-0525). `changing`: a change is on its way, and the
/// row takes no press. `failed`: what is said of the last change, under the address.
fn people_row(
    n: usize,
    m: usize,
    member: &Member,
    open: bool,
    changing: bool,
    failed: Option<&'static str>,
    t: &Theme,
) -> El {
    let is_owner = member.you || member.access.is_none();
    let access = member.access.unwrap_or(Access::View);
    let failed = failed.filter(|_| !changing);
    let mut name_and = if is_owner {
        format!("{}, You \u{00B7} Owner", member.name)
    } else if member.invited {
        format!("{}, {} \u{00B7} {}", member.name, access.words(), only_yours::INVITED)
    } else {
        format!("{}, {}", member.name, access.words())
    };
    // The row's name is all a screen reader gets of it: how the change goes is said there too.
    if let Some(says) = changing.then_some(CHANGING).or(failed) {
        name_and = format!("{name_and}, {says}");
    }
    let id = member.id.clone();
    let mut cell = col()
        .key(format!("item-{n}-{m}-text"))
        .grow(1.0)
        .gap(space::S2)
        .child(ui_kit::label(format!("item-{n}-{m}-title"), &member.name, type_::ITEM_TITLE, t.text).truncate());
    if let Some(line) = person_line(member) {
        cell = cell
            .child(ui_kit::label(format!("item-{n}-{m}-sub"), &line, type_::CAPTION, t.text_tertiary).truncate());
    }
    if let Some(says) = failed {
        let red = red_text(t.dark);
        cell = cell.child(ui_kit::label(format!("item-{n}-{m}-failed"), says, type_::CAPTION, red).wrap());
    }
    let row = row()
        .key(format!("item-{n}-{m}"))
        .role(if is_owner { "listitem" } else { "combobox" })
        .label(name_and)
        .center_y()
        .w_full()
        .gap(space::S10)
        .px(space::S12)
        .py(space::S8)
        .radius(crate::theme::tokens::radius::CONTROL)
        .child(kit::avatar(&format!("item-{n}-{m}-person"), &member.initials, member.hue, t))
        .child(cell);
    if is_owner {
        return row.child(
            ui_kit::label(format!("item-{n}-{m}-pop"), "Owner", settings_list::POP, t.text_tertiary).pr(space::S8),
        );
    }
    if changing {
        // It keeps the keyboard, so the person is still on this row when the answer is there.
        return row
            .child(ui_kit::label(format!("item-{n}-{m}-pop"), CHANGING, type_::CAPTION, t.text_tertiary).pr(space::S8))
            .focusable(true);
    }
    let show = if open { Some(id.clone()) } else { None };
    row.hover(t.hover)
        .press(t.press)
        .child(
            settings_list::pop_button(&format!("item-{n}-{m}"), access.words(), t)
                .min_w(92.0)
                .justify_between(),
        )
        // Out of the flow: the menu (180 wide) ends where the box ends, under the row.
        .child(
            el().key(format!("item-{n}-{m}-menu-at"))
                .pin(None, None, Some(space::S12 + 180.0), Some(0.0))
                .size(0.0, 0.0),
        )
        .focusable(true)
        .on_press(move |s: &mut State| {
            let ui = &mut s.frames.shared;
            let same = show.is_some() && ui.fields.access_menu.as_deref() == Some(id.as_str());
            ui.fields.access_menu = if same { None } else { Some(id.clone()) };
        })
}

/// People with access (DW-0511): everyone who can open what is shared here, the owner first;
/// the files only you can open yet (DW-0525); and the way to invite someone.
fn people(s: &State, share: &PeopleShare, t: &Theme) -> El {
    let ui = &s.frames.shared;
    let n = ui.lists_behind();
    let members = ui.source.members(&share.id);
    let open = ui.fields.access_menu.clone();
    let items = members
        .iter()
        .enumerate()
        .map(|(m, member)| {
            let id = member.id.as_str();
            let failed = ui.source.access_failed(id).then(|| match ui.source.access_failed_partly(id) {
                true => CHANGE_PARTLY,
                false => CHANGE_FAILED,
            });
            people_row(n, m, member, open.as_deref() == Some(id), ui.source.access_changing(id), failed, t)
        })
        .collect();
    let mut body = vec![
        kit::list(n, "People", None, kit::rows(n, "People", items), None, t),
        cap("Everyone listed can open what's shared here.", t),
    ];
    body.extend(super::only_yours_view::in_people(s, n + 1, &share.id, t));
    let invite = share.id.clone();
    let foot = leading(vec![
        button_md("Done", ButtonKind::Outline, None, t)
            .default_button()
            .on_press(close),
        button_md("Invite someone\u{2026}", ButtonKind::Outline, Some(&icons::PLUS), t)
            .on_press(move |s: &mut State| s.frames.shared.start_invite(&invite)),
    ]);
    standard("People", 440.0, "People", Some(&share_line(share)), body, foot, t)
}

/// People's access dropdown (DW-0525c): Can view, Can edit, Safety number and Remove access.
/// `None` when no row's dropdown is open.
fn access_menu(s: &State, share: &PeopleShare, t: &Theme) -> Option<El> {
    let ui = &s.frames.shared;
    let open = ui.fields.access_menu.as_deref()?;
    let members = ui.source.members(&share.id);
    let m = members
        .iter()
        .position(|member| member.id == open && member.access.is_some())?;
    let member = &members[m];
    let n = ui.lists_behind();
    let access = member.access.unwrap_or(Access::View);
    let (share_id, person_id) = (share.id.clone(), member.id.clone());
    let mut items = Vec::new();
    for (i, choice) in ACCESS.iter().enumerate() {
        let (s_id, p_id) = (share_id.clone(), person_id.clone());
        items.push(
            crate::ui::settings_controls::menu_item(0, i, choice.words(), *choice == access, false, t)
                .on_press(move |s: &mut State| {
                    s.frames.shared.fields.access_menu = None;
                    s.frames.shared.set_access(&s_id, &p_id, ACCESS[i]);
                }),
        );
    }
    let (s_id, p_id) = (share_id.clone(), person_id.clone());
    items.push(
        crate::ui::settings_controls::menu_item(0, 2, "Safety number\u{2026}", false, false, t)
            .on_press(move |s: &mut State| {
                s.frames.shared.fields.access_menu = None;
                s.frames.shared.show_person(&s_id, &p_id);
            }),
    );
    let (s_id, p_id) = (share_id.clone(), person_id.clone());
    items.push(
        crate::ui::settings_controls::menu_item(0, 3, "Remove access\u{2026}", false, false, t)
            .on_press(move |s: &mut State| {
                s.frames.shared.fields.access_menu = None;
                s.frames.shared.open_dialog(Dialog::RemoveAccess {
                    share: s_id.clone(),
                    person: p_id.clone(),
                    from_people: true,
                });
            }),
    );
    Some(
        crate::ui::settings_controls::menu(0, "Access", 180.0, items, t)
            .anchored(
                format!("item-{n}-{m}-menu-at"),
                rune::Side::Bottom,
                rune::Align::Start,
                0.0,
            )
            .modal(true, |s: &mut State| s.frames.shared.fields.access_menu = None),
    )
}

/// A person's access (DW-0512): their email, Can view or Can edit, and their safety number.
fn person(s: &State, share: &PeopleShare, member: &Member, t: &Theme) -> El {
    let ui = &s.frames.shared;
    let n = ui.lists_behind();
    let (share_id, person_id) = (share.id.clone(), member.id.clone());
    let back = {
        let share = share_id.clone();
        el().key("dlg-back")
            .role("button")
            .label("Back to People")
            .size(28.0, 28.0)
            .px(crate::theme::scale::space::S6)
            .center()
            .radius(crate::theme::tokens::radius::CONTROL)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .on_press(move |s: &mut State| {
                s.frames.shared.show_people(&share);
            })
            .child(ui_kit::glyph("dlg-back-icon", &ic::BACK, 15.0, t.text_secondary))
    };
    let head = row()
        .key("dlg-head-row")
        .center_y()
        .gap(crate::theme::scale::space::S8)
        .child(back)
        .child(kit::title(&member.name, t));
    let email = settings_list::item(
        n,
        0,
        &Item::new(None, "Email").trailing(Trailing::Value(member.email.clone())),
        t,
    );
    let compared = if member.compared { "Compared" } else { "Not compared" };
    let safety = {
        let person = person_id.clone();
        settings_list::item(
            n + 1,
            0,
            &Item::new(Some(&ic::SHIELD), "Safety number")
                .trailing(Trailing::Value(compared.to_string()))
                .opens(),
            t,
        )
        // Comparing shows crypto material the engine gives: with no engine behind it, only the press is recorded.
        .on_press({
            let share = share_id.clone();
            move |s: &mut State| compare(s, &share, &person)
        })
    };
    let body = vec![
        kit::list(n, "Email", None, kit::rows(n, "Email", vec![email]), None, t),
        kit::list(
            n + 1,
            "Identity",
            Some("Identity"),
            kit::rows(n + 1, "Identity", vec![safety]),
            Some(&format!(
                "Optional. Comparing proves your files go to the real {}.",
                member.first_name()
            )),
            t,
        ),
    ];
    let foot = {
        let (share, person) = (share_id.clone(), person_id.clone());
        row()
            .center_y()
            .child(
                button_md("Remove access", ButtonKind::GhostDanger, None, t).on_press(move |s: &mut State| {
                    s.frames.shared.open_dialog(Dialog::RemoveAccess {
                        share: share.clone(),
                        person: person.clone(),
                        from_people: false,
                    })
                }),
            )
            .child(spacer())
            .child(
                button_md("Done", ButtonKind::Outline, None, t)
                    .default_button()
                    .on_press(close),
            )
    };
    kit::card(&member.name, 440.0, Some(head), body, foot, t)
}

/// "the shared folder" or "the shared file".
fn shared_thing(share: &PeopleShare) -> &'static str {
    match share.kind {
        crate::frames::shared::parts::table::Kind::Folder => "folder",
        _ => "file",
    }
}

/// Remove access (DW-0512b): asked once, with what it does and does not do.
fn remove_access(share: &PeopleShare, member: &Member, t: &Theme) -> El {
    let first = member.first_name();
    let p = member.pronoun;
    let title = format!("Remove {first}'s access?");
    let words = format!(
        "{first} can't open anything new in {}, and the shared {} goes from {} list. Copies {} already saved stay with {}.",
        share.name,
        shared_thing(share),
        p.possessive(),
        p.subject(),
        p.object()
    );
    let (share_id, person_id) = (share.id.clone(), member.id.clone());
    let buttons = vec![
        button_md("Remove access", ButtonKind::Danger, None, t).on_press(move |s: &mut State| {
            s.frames.shared.remove_access(&share_id, &person_id);
        }),
        // The way out takes the keyboard first: Enter never removes anyone by accident.
        button_md("Cancel", ButtonKind::Ghost, None, t)
            .autofocus()
            .on_press_tx(dismiss),
    ];
    kit::alert(
        &title,
        380.0,
        tile_sized(0, Tone::Red, &ic::PEOPLE, 36.0, t),
        &title,
        &words,
        Foot::Even(buttons),
        false,
        super::on_key,
        dismiss,
        t,
    )
}

/// Compare safety numbers with `person` (DW-0513). With an engine behind the source, the number is worked out there
/// and the dialog shows it when it is in; with none, the press is only recorded.
pub(super) fn compare(s: &mut State, share: &str, person: &str) {
    if !s.frames.shared.source.safety_wired() {
        ask(s, Intent::About("DW-0513", person.to_string()));
        return;
    }
    let ui = &mut s.frames.shared;
    ui.source.safety_clear(share, person);
    ui.source.safety_start(share, person, SafetyAsk::Number);
    ui.open_dialog(Dialog::SafetyNumber {
        share: share.to_string(),
        person: person.to_string(),
        number: SafetyNumber(Vec::new()),
    });
}

/// Back to the person's access, after the comparison is over.
fn back_to_person(s: &mut State, share: &str, person: &str) {
    s.frames.shared.source.safety_clear(share, person);
    s.frames.shared.open_dialog(Dialog::Person {
        share: share.to_string(),
        person: person.to_string(),
    });
}

/// The words of a refused or unfinished safety call.
fn safety_trouble(state: &SafetyState) -> Option<&'static str> {
    match state {
        SafetyState::Refused(words) => Some(words),
        _ => None,
    }
}

/// The safety number (DW-0513): compared in person or on a call. With an engine behind the source, the digits are its
/// own and both answers are written there (a local mark, nothing sent); without one, the dialog shows what it was
/// given and records the press.
fn safety_number(s: &State, share: &str, member: &Member, number: &SafetyNumber, t: &Theme) -> El {
    let wired = s.frames.shared.source.safety_wired();
    let state = if wired {
        s.frames.shared.source.safety_state(share, &member.id)
    } else {
        SafetyState::Idle
    };
    let shown: Vec<String> = match &state {
        SafetyState::Number(groups) | SafetyState::Marked { number: groups, .. } => groups.clone(),
        _ => number.0.clone(),
    };
    let mut body = vec![sub(
        "dlg-text-0",
        &format!(
            "Compare this with {}, in person or on a call. It should be exactly the same on both devices.",
            member.first_name()
        ),
        t,
    )];
    if wired && shown.is_empty() {
        let words = match &state {
            SafetyState::Refused(words) => *words,
            _ => "Working out the safety number\u{2026}",
        };
        body.push(sub("dlg-text-1", words, t));
    } else {
        body.push(kit::groups(&kit::GROUPS_LARGE, &shown, t));
    }
    if let Some(words) = safety_trouble(&state).filter(|_| !shown.is_empty()) {
        body.push(sub("dlg-text-1", words, t));
    }
    if matches!(state, SafetyState::Marked { matched: true, .. }) {
        body.push(sub("dlg-text-1", "Compared: the numbers matched.", t));
    }
    let (share, person) = (share.to_string(), member.id.clone());
    let foot = if wired && !matches!(state, SafetyState::Number(_)) {
        // Not ready, or already answered: the only way on is back.
        let (share, person) = (share.clone(), person.clone());
        trailing(vec![
            button_md("Done", ButtonKind::Amber, None, t).on_press(move |s: &mut State| back_to_person(s, &share, &person)),
        ])
    } else {
        let (differ, matched) = ((share.clone(), person.clone()), (share, person));
        row()
            .center_y()
            .child(
                button_md("They don't match", ButtonKind::Outline, None, t).on_press(move |s: &mut State| {
                    if wired {
                        s.frames.shared.source.safety_start(&differ.0, &differ.1, SafetyAsk::Differs);
                    } else {
                        ask(s, Intent::Do("safety-number-differs", differ.1.clone()));
                    }
                }),
            )
            .child(spacer())
            .child(
                button_md("They match", ButtonKind::Amber, None, t).on_press(move |s: &mut State| {
                    if wired {
                        s.frames.shared.source.safety_start(&matched.0, &matched.1, SafetyAsk::Matches);
                    } else {
                        ask(s, Intent::Do("safety-number-matches", matched.1.clone()));
                    }
                }),
            )
    };
    standard("Safety number", 440.0, "Safety number", None, body, foot, t)
}

/// The numbers did not match (DW-0513b): what stops, what stays, the groups to compare again.
fn stopped(s: &State, share: &PeopleShare, member: &Member, number: &SafetyNumber, t: &Theme) -> El {
    let n = s.frames.shared.lists_behind();
    let first = member.first_name();
    let heading = row()
        .key("dlg-alert-head")
        .w_full()
        .pt(8.0)
        .gap(crate::theme::scale::space::S12)
        .items_start()
        .child(tile_sized(0, Tone::Red, &ic::SHIELD, 40.0, t))
        .child(
            col()
                .key("dlg-alert-words")
                .child(
                    ui_kit::label(
                        "dlg-title",
                        format!("Sharing with {first} is stopped"),
                        DIALOG_TITLE,
                        t.text,
                    )
                    .role("heading")
                    .level(2),
                )
                .child(sub("dlg-sub", "The safety numbers didn't match.", t).mt(2.0)),
        );
    let item = |m: usize, icon: &'static Icon, title: &str, line: String| {
        let mut it = Item::new(Some(icon), title).sub(line);
        if m > 0 {
            it = it.ruled();
        }
        settings_list::item(n, m, &it, t)
    };
    let what = kit::rows(
        n,
        "What changes",
        vec![
            item(
                0,
                &ic::CLOSE_X,
                "Stops",
                format!("New files, invites and links to {first}"),
            ),
            item(1, &ic::CHECK, "Stays", format!("What {first} already has")),
        ],
    );
    let (again, remove) = (
        (share.id.clone(), member.id.clone(), number.clone()),
        (share.id.clone(), member.id.clone()),
    );
    let body = vec![
        heading,
        kit::list(n, "What changes", None, what, None, t),
        kit::groups(&kit::GROUPS_SMALL, &number.0, t),
    ];
    let foot = leading(vec![
        button_md("Compare again", ButtonKind::Amber, None, t)
            .default_button()
            .on_press(move |s: &mut State| {
                let (share, person, number) = again.clone();
                if s.frames.shared.source.safety_wired() {
                    compare(s, &share, &person);
                } else {
                    s.frames
                        .shared
                        .open_dialog(Dialog::SafetyNumber { share, person, number });
                }
            }),
        button_md(&format!("Remove {first}'s access"), ButtonKind::GhostDanger, None, t).on_press(
            move |s: &mut State| {
                let (share, person) = remove.clone();
                s.frames.shared.open_dialog(Dialog::RemoveAccess { share, person, from_people: false });
            },
        ),
    ]);
    kit::card(&format!("Sharing with {first} is stopped"), 440.0, None, body, foot, t)
}

/// Invite someone (DW-0514): their email, what they may do, and the first share's trust step. `share` is the
/// share's id (an item's), `name` what the title says. Access: Beebeeb gives a new invitation Can view and the
/// invitation carries no other choice, so Can edit is drawn where the board has it but cannot be chosen; it is
/// changed afterwards, on the person (DW-0512).
fn invite(s: &State, share: &str, name: &str, t: &Theme) -> El {
    let ui = &s.frames.shared;
    let sending = ui.fields.sending;
    let email = kit::field(
        &Field {
            key: "field-0",
            label: "Email",
            placeholder: "",
            input_key: EMAIL_INPUT,
            inner_w: text_w(INVITE_W),
        },
        &ui.fields.email,
        |s: &mut State| &mut s.frames.shared.fields.email,
        |input| input.on_submit(send_invite),
        t,
    );
    let tabs = access_tabs(Access::View);
    let switch = kit::seg(1, "Access", &tabs, t, |i, tab| match ACCESS[i] {
        Access::View => tab,
        Access::Edit => tab.focusable(false).disabled(true).opacity(0.4),
    });
    let mut body = vec![
        email,
        col()
            .key("access-wrap")
            .w_full()
            .gap(crate::theme::scale::space::S6)
            .child(kit::outer_label("access-label", "Access", t))
            .child(switch),
        kit::note(
            "first-share",
            &ic::SHIELD,
            "The first time you share with someone, Beebeeb supplies their key, so you're trusting Beebeeb for that step. You can compare safety numbers afterwards.",
            t,
        ),
    ];
    // Why the last try shared nothing (a changed key, a refusal), until the next try.
    if let Some(problem) = ui.fields.problem {
        body.push(
            ui_kit::label("invite-problem", problem, kit::NOTE, crate::theme::tokens::red_text(t.dark))
                .role("alert")
                .label(problem)
                .w_full(),
        );
    }
    let send = if sending {
        button_keyed(
            "btn-send-invite".into(),
            "Sending\u{2026}",
            ButtonKind::Amber,
            ButtonSize::Medium,
            None,
            t,
        )
        .disabled(true)
        .opacity(0.5)
    } else {
        button_md("Send invite", ButtonKind::Amber, None, t).on_press_tx(send_invite)
    };
    let back = share.to_string();
    let foot = trailing(vec![
        send,
        button_md("Cancel", ButtonKind::Ghost, None, t).on_press(move |s: &mut State| {
            if !s.frames.shared.show_people(&back) {
                s.frames.shared.close_dialog();
            }
        }),
    ]);
    standard("Invite someone", INVITE_W, "Invite someone", Some(name), body, foot, t)
}

/// Send invite: on its way, the dialog says so until Beebeeb answers. Nothing typed, or they are on the share
/// already: nothing is sent, and the address field takes the keyboard to type or correct it. A second press while
/// one is on its way does nothing.
fn send_invite(s: &mut State, tx: &mut Tx) {
    if !s.frames.shared.send_invite() && !s.frames.shared.fields.sending {
        tx.focus(EMAIL_INPUT, true);
    }
}

/// Left and Right on a switch: a new invitation's switch has one choice; a person's access is
/// chosen in the dropdown on their row in People (DW-0525), so nothing steps here.
pub(super) fn step_access(_s: &mut State, _right: bool, _tx: &mut Tx) {}

/// A changed key (DW-0515), over People: nothing new goes to them until the person chooses.
/// Both choices are the engine's (it holds the keys): recorded, the alert stays.
fn key_changed(s: &State, share: &str, member: &Member, t: &Theme) -> El {
    let first = member.first_name();
    let title = format!("{first}'s key has changed");
    let mut words = format!(
        "{first} may have set up a new account, or someone may be trying to read what you share. Nothing new goes to {first} until you choose."
    );
    let wired = s.frames.shared.source.safety_wired();
    let state = if wired {
        s.frames.shared.source.safety_state(share, &member.id)
    } else {
        SafetyState::Idle
    };
    match &state {
        SafetyState::Asking(SafetyAsk::Anyway) => words.push_str(" Sharing\u{2026}"),
        SafetyState::Refused(why) => {
            words.push(' ');
            words.push_str(why);
        }
        _ => {}
    }
    let (compare_share, compare_id) = (share.to_string(), member.id.clone());
    let (anyway_share, anyway) = (share.to_string(), member.id.clone());
    let buttons = vec![
        button_md("Compare safety numbers", ButtonKind::Amber, None, t)
            .default_button()
            .on_press(move |s: &mut State| compare(s, &compare_share, &compare_id)),
        // Only this press shares: nothing else sends the approval for a changed key.
        button_md("Share anyway", ButtonKind::Outline, None, t).on_press(move |s: &mut State| {
            if s.frames.shared.source.safety_wired() {
                s.frames.shared.source.safety_clear(&anyway_share, &anyway);
                s.frames.shared.source.safety_start(&anyway_share, &anyway, SafetyAsk::Anyway);
            } else {
                ask(s, Intent::Do("share-anyway", anyway.clone()));
            }
        }),
        button_md("Cancel", ButtonKind::Ghost, None, t).on_press_tx(dismiss),
    ];
    kit::alert(
        &title,
        420.0,
        tile_sized(0, Tone::Red, &ic::SHIELD, 36.0, t),
        &title,
        &words,
        Foot::Stack(buttons),
        true,
        super::on_key,
        dismiss,
        t,
    )
}

/// Empty Trash? (DW-0749) and Delete permanently? (DW-0748's warning, for one item): what goes for good, and the
/// account password that proves it is the person. The button is off until a password is typed, and while the delete
/// is on its way. Nothing is deleted, or said to be, before the engine answered.
fn purge(s: &State, target: Option<&str>, t: &Theme) -> Option<El> {
    let source = &s.frames.trash.source;
    let (title, words, button, key) = match target {
        None => {
            let (totals, left) = source.purge_batch();
            let count = match totals.items {
                1 => "1 item".to_string(),
                n => format!("{n} items"),
            };
            let lead = format!("{count} and ");
            let they = if totals.items == 1 { "It" } else { "They" };
            let more = if left > 0 {
                format!(" Deletes {} now. Empty Trash again for the rest.", totals.items)
            } else {
                String::new()
            };
            let words = format!(
                "{lead}{} will be permanently deleted. {they} can't be restored by you or by Beebeeb, on any device.{more}",
                totals.size
            );
            let paragraph = rich(
                words,
                vec![Span::new(lead.len(), lead.len() + totals.size.len()).mono()],
            );
            ("Empty Trash?", paragraph, "Empty Trash", "btn-empty-trash-2")
        }
        Some(id) => {
            let row = source.items().into_iter().find(|row| row.id == id)?;
            let words = format!(
                "\u{201C}{}\u{201D} will be permanently deleted. It can't be restored by you or by Beebeeb, on any device.",
                row.name
            );
            (
                "Delete permanently?",
                rich(words, Vec::new()),
                "Delete permanently",
                "btn-delete-forever",
            )
        }
    };
    let paragraph = words.key("dlg-text-0").font(kit::BODY).color(t.text_secondary).w_full();
    let ui = &s.frames.shared;
    let busy = source.purging();
    let password = kit::field(
        &Field {
            key: "field-0",
            label: "Your account password",
            placeholder: "",
            input_key: PASSWORD_INPUT,
            inner_w: text_w(PURGE_W),
        },
        &ui.fields.password,
        |s: &mut State| &mut s.frames.shared.fields.password,
        |input| input.on_submit(submit_purge),
        t,
    );
    // The password field takes the room the board's code field took, so the buttons stand where the board has them.
    let password = col().key("purge-password-room").w_full().child(password);
    let mut body = vec![paragraph, password];
    if let Some(problem) = ui.fields.problem {
        body.push(
            ui_kit::label("purge-problem", problem, kit::NOTE, crate::theme::tokens::red_text(t.dark))
                .role("alert")
                .label(problem)
                .w_full(),
        );
    }
    let ready = !ui.fields.password.text.is_empty() && !busy;
    let confirm = if ready {
        button_keyed(key.into(), button, ButtonKind::Danger, ButtonSize::Medium, None, t).on_press_tx(submit_purge)
    } else {
        let shown = if busy { "Deleting\u{2026}" } else { button };
        button_keyed(key.into(), shown, ButtonKind::DangerOff, ButtonSize::Medium, None, t)
    };
    let foot = trailing(vec![
        confirm,
        button_md("Cancel", ButtonKind::Outline, None, t).on_press(close),
    ]);
    Some(standard(title, PURGE_W, title, None, body, foot, t))
}

/// The dialog's width.
const PURGE_W: f32 = 420.0;

/// Send the delete: the password goes to the source (and out of the field at once); a field with nothing typed takes
/// the keyboard instead. The dialog stays until the source's answer closes it (Trash's poll).
fn submit_purge(s: &mut State, tx: &mut Tx) {
    let target = match &s.frames.shared.dialog {
        Some(Dialog::EmptyTrash) => None,
        Some(Dialog::DeleteForever(id)) => Some(id.clone()),
        _ => return,
    };
    let ui = &mut s.frames.shared;
    if ui.fields.password.text.is_empty() || s.frames.trash.source.purging() {
        tx.focus(PASSWORD_INPUT, true);
        return;
    }
    ui.fields.problem = None;
    let started = s.frames.trash.source.purge(target.as_deref(), &ui.fields.password.text);
    ui.fields.password.clear();
    if !started {
        // Nothing was started (the item is gone, the session moved on): the dialog goes, and Trash says what it has.
        ui.close_dialog();
    }
}

/// The open dialog's layers over the section that shows (none over another section): one, or
/// People and the alert over it (DW-0515).
pub fn layers(s: &State, t: &Theme) -> Vec<El> {
    let ui = &s.frames.shared;
    let Some(dialog) = ui.dialog.as_ref() else {
        return Vec::new();
    };
    if super::section_shown(s) != Some(dialog.section()) {
        return Vec::new();
    }
    let modal = |name: &str, card: El| kit::layer(name, card, super::on_key, dismiss, false, t);
    let share_and = |share: &str, person: &str| Some((ui.share(share)?, ui.member(share, person)?));
    match dialog {
        Dialog::NewRequest => {
            let mut out = vec![modal("new-request", new_request(s, t))];
            out.extend(new_request_menu(s, t));
            out
        }
        Dialog::EmptyTrash => purge(s, None, t)
            .map(|card| modal("empty-trash", card))
            .into_iter()
            .collect(),
        Dialog::DeleteForever(id) => purge(s, Some(id), t)
            .map(|card| modal("delete-forever", card))
            .into_iter()
            .collect(),
        Dialog::People { share, key_changed } => {
            let Some(share) = ui.share(share) else {
                return Vec::new();
            };
            // A share that went through "Share anyway" has nothing left to warn about.
            let changed = key_changed.as_deref().and_then(|p| ui.member(&share.id, p)).filter(|m| {
                !matches!(
                    ui.source.safety_state(&share.id, &m.id),
                    SafetyState::Shared | SafetyState::Withdrawn
                )
            });
            let people = kit::layer(
                "people",
                people(s, &share, t),
                super::on_key,
                dismiss,
                changed.is_some(),
                t,
            );
            let mut out = vec![people];
            if let Some(menu) = access_menu(s, &share, t) {
                out.push(menu);
            }
            if let Some(member) = changed {
                out.push(self::key_changed(s, &share.id, &member, t));
            }
            out
        }
        Dialog::Person { share, person } => share_and(share, person)
            .map(|(share, member)| vec![modal("person", self::person(s, &share, &member, t))])
            .unwrap_or_default(),
        Dialog::RemoveAccess { share, person, .. } => share_and(share, person)
            .map(|(share, member)| vec![remove_access(&share, &member, t)])
            .unwrap_or_default(),
        Dialog::SafetyNumber { share, person, number } => share_and(share, person)
            .map(|(listed, member)| {
                // "They don't match" was written: sharing with them is stopped, as DW-0513b draws it.
                if let SafetyState::Marked { matched: false, number } = ui.source.safety_state(&listed.id, &member.id) {
                    return vec![modal("stopped", stopped(s, &listed, &member, &SafetyNumber(number), t))];
                }
                vec![modal("safety-number", safety_number(s, &listed.id, &member, number, t))]
            })
            .unwrap_or_default(),
        Dialog::Stopped { share, person, number } => share_and(share, person)
            .map(|(share, member)| vec![modal("stopped", stopped(s, &share, &member, number, t))])
            .unwrap_or_default(),
        Dialog::Invite { share, .. } => ui
            .share(share)
            .map(|listed| listed.name)
            .or_else(|| ui.fields.unlisted.clone())
            .map(|name| vec![modal("invite", invite(s, share, &name, t))])
            .unwrap_or_default(),
        // An item's Details and read-only Preview (`frames::item`): nothing is drawn once its row is not listed.
        Dialog::Details { origin, id } => super::item_view::details(s, *origin, id, t)
            .map(|card| modal("details", card))
            .into_iter()
            .collect(),
        Dialog::Preview { origin, id } => super::item_view::preview(s, *origin, id, t)
            .map(|card| kit::layer("preview", card, super::item_view::preview_keys, dismiss, false, t))
            .into_iter()
            .collect(),
        Dialog::LinkExpiry { .. } | Dialog::LinkPassword { .. } => {
            vec![modal("link-change", super::link_change::card(s, dialog, t))]
        }
        Dialog::ConfirmLeave { .. } | Dialog::ConfirmStop { .. } | Dialog::ConfirmClose { .. } => {
            vec![super::confirm::alert(dialog, t)]
        }
        // Over every section (`only_yours_view::over`).
        Dialog::OnlyYours => Vec::new(),
    }
}
