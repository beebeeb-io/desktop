//! Drawing the question about files only the person can open yet (`only_yours`), over whatever the window shows, the line
//! that says what it ended in, and the same files in the window People.

use super::kit;
use super::only_yours::{self, Ask, Held, Screen};
use super::view::{cap, leading, standard, trailing};
use super::{Dialog, close, dismiss, on_key};
use crate::State;
use crate::frames::files::Toast;
use crate::frames::shared::parts::controls::{ButtonKind, ButtonSize, button_keyed, button_md};
use crate::shell::app::GateState;
use crate::theme::scale::space;
use crate::theme::tokens::{self, Theme, type_};
use crate::ui::{kit as ui_kit, toast};
use beebeeb_engine::app::shares_api::{OnlyYours, OnlyYoursItem};
use rune::{Cx, El, col, el, row};
use std::borrow::Cow;
use std::rc::Rc;

/// The key of the Share button on the question.
const SHARE_KEY: &str = "only-share";
/// The rows of files are at least this high, however low the window is; the people take at most this much.
const FILES_MIN: f32 = 152.0;
const PEOPLE_MAX: f32 = 262.0;
/// From more items than this only the rows in view are built, so that a folder with thousands of files opens, scrolls and
/// ticks at once. About a row's height: its name, its second line and the room around them.
const LONG: usize = 100;
const ITEM_ROW: f32 = 49.0;
/// About what a person's row takes, and all that is not a list: the caption bar, the title and its line, the banner, the
/// headings, the line above the buttons, the buttons and the room around the card.
const PERSON_ROW: f32 = 44.0;
const FIXED: f32 = 430.0;

/// The question over `behind`, whatever the window shows, and the line that says what it ended in.
pub(crate) fn over(s: &State, cx: &mut Cx<State>, behind: El) -> El {
    if s.shell.app.gate() != GateState::Ready {
        return behind;
    }
    let ui = &s.frames.shared;
    let asks = matches!(ui.dialog, Some(Dialog::OnlyYours)) && ui.dialog_drawn();
    let says = s.live_toast() == Some(Toast::OnlyYours) && !ui.waiting.toast.is_empty();
    if !asks && !says {
        return behind;
    }
    let t = tokens::theme(crate::theme::dark(cx));
    let mut window = el().key("window-with-only-yours").w_full().h_full().child(behind);
    if says {
        window = window.child(toast::layer(toast::toast_with("toast", &ui.waiting.toast, toast::Lead::None, None, &t)));
    }
    if asks {
        window = window.child(kit::layer("only-yours", card(s, &t), on_key, dismiss, false, &t));
    }
    window
}

/// The rows of a list in a box of their own that scrolls: the title and the buttons stay in the window.
fn scrolls(key: &str, rows: El, max_h: f32) -> El {
    el().key(key.to_string())
        .w_full()
        .max_h(max_h)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .child(rows)
}

/// The folder whose question shows.
fn asked(s: &State) -> Option<&Ask> {
    s.frames.shared.fields.only_yours.current()
}

/// The rows of a long list, built as they come into view (`virtual_rows`). `key` and `build`: of the row at this place,
/// from the state as it is then.
fn long_rows(
    n: usize,
    name: &str,
    count: usize,
    key: impl Fn(&State, usize) -> Option<String> + 'static,
    build: impl Fn(&State, usize) -> Option<El> + 'static,
) -> El {
    kit::rows(n, name, Vec::new()).child(
        col().key(format!("list-{n}-long")).w_full().growth(rune::GrowthSpec::default()).virtual_rows(
            count,
            ITEM_ROW,
            move |s: &State, i| Cow::Owned(key(s, i).unwrap_or_else(|| format!("row-oob-{i}"))),
            move |s: &State, i| build(s, i).unwrap_or_else(|| el().key("empty")),
        ),
    )
}

/// One tickable row of the question: a checkbox with the item's name and its second line.
fn only_row(item: &OnlyYoursItem, sub: &str, checked: bool, depth: usize, left_out: bool, busy: bool, t: &Theme) -> El {
    let id = item.id.clone();
    let mark = if checked { "\u{2611}" } else { "\u{2610}" };
    let shareable = item.can_share.is_ok();
    let enabled = shareable && !left_out && !busy;
    let ink = if shareable { t.text } else { t.text_tertiary };
    let mut cell = col().key(format!("only-{id}-text")).w_full().gap(space::S2).child(
        ui_kit::label(format!("only-{id}-title"), format!("{mark}  {}", item.name), type_::ITEM_TITLE, ink).wrap(),
    );
    if !sub.is_empty() {
        cell = cell.child(ui_kit::label(format!("only-{id}-sub"), sub, type_::CAPTION, t.text_tertiary).wrap());
    }
    let says = match (shareable, checked) {
        (false, _) => "can't be shared",
        (true, true) => "checked",
        (true, false) => "not checked",
    };
    let mut line = row()
        .key(format!("only-{id}"))
        .role("checkbox")
        .label(format!("{}, {says}", item.name))
        .center_y()
        .w_full()
        .pl(space::S12 + depth as f32 * space::S24)
        .pr(space::S12)
        .py(space::S8)
        .radius(crate::theme::tokens::radius::CONTROL)
        .focusable(enabled)
        .child(cell);
    if left_out {
        line = line.opacity(crate::ui::file_row::DIMMED);
    }
    if !enabled {
        return line;
    }
    line.hover(t.hover).press(t.press).on_press(move |s: &mut State| {
        if let Some(a) = s.frames.shared.fields.only_yours.current_mut() {
            a.toggle(&id);
        }
    })
}

/// "All 5 files", which ticks every file that can be shared, or none.
fn all_row(words: &str, checked: bool, busy: bool, t: &Theme) -> El {
    let mark = if checked { "\u{2611}" } else { "\u{2610}" };
    let line = row()
        .key("only-all")
        .role("checkbox")
        .label(format!("{words}, {}", if checked { "checked" } else { "not checked" }))
        .center_y()
        .w_full()
        .px(space::S12)
        .py(space::S8)
        .focusable(!busy)
        .child(ui_kit::label("only-all-title", format!("{mark}  {words}"), type_::ITEM_TITLE, t.text));
    if busy {
        return line;
    }
    line.hover(t.hover).press(t.press).on_press(|s: &mut State| {
        if let Some(a) = s.frames.shared.fields.only_yours.current_mut() {
            a.toggle_all();
        }
    })
}

/// Who gets access: one line per person, and the link when there is one.
fn who_rows(held: &Held, shown: &OnlyYours, t: &Theme) -> Vec<El> {
    let mut who = Vec::new();
    if shown.by_link {
        let title = if held.new_link {
            format!("{} (New)", only_yours::LINK_TITLE)
        } else {
            only_yours::LINK_TITLE.to_string()
        };
        who.push(
            col()
                .key("only-link")
                .role("listitem")
                .label(title.clone())
                .w_full()
                .gap(space::S2)
                .px(space::S12)
                .py(space::S8)
                .child(ui_kit::label("only-link-title", &title, type_::ITEM_TITLE, t.text))
                .child(ui_kit::label("only-link-sub", only_yours::LINK_SUB, type_::CAPTION, t.text_tertiary).wrap()),
        );
    }
    for (i, p) in shown.people.iter().enumerate() {
        let mark = if held.new_people.contains(&p.name_or_email) {
            " (New)"
        } else if held.changed_people.contains(&p.name_or_email) {
            " (Changed)"
        } else {
            ""
        };
        let may = only_yours::access_words(p.may);
        let mut name = col().key(format!("only-person-{i}-text")).grow(1.0).gap(space::S2).child(
            ui_kit::label(format!("only-person-{i}-name"), format!("{}{mark}", p.name_or_email), type_::ITEM_TITLE, t.text)
                .wrap(),
        );
        let mut says = format!("{}, {may}{mark}", p.name_or_email);
        if p.waiting {
            says.push_str(", ");
            says.push_str(only_yours::INVITED);
            name = name.child(ui_kit::label(
                format!("only-person-{i}-sub"),
                only_yours::INVITED,
                type_::CAPTION,
                t.text_tertiary,
            ));
        }
        who.push(
            row()
                .key(format!("only-person-{i}"))
                .role("listitem")
                .label(says)
                .center_y()
                .w_full()
                .justify_between()
                .px(space::S12)
                .py(space::S8)
                .child(name)
                .child(ui_kit::label(format!("only-person-{i}-may"), may, type_::CAPTION, t.text_secondary)),
        );
    }
    who
}

/// The question, while it is asked, while its files are shared, and while nobody knows whether they were.
fn card(s: &State, t: &Theme) -> El {
    const NAME: &str = "Only you can open";
    let held = &s.frames.shared.fields.only_yours;
    let Some(a) = held.current().filter(|_| held.screen != Screen::Unanswered) else {
        let foot = trailing(vec![
            button_md(only_yours::CLOSE, ButtonKind::Outline, None, t).default_button().on_press(close),
        ]);
        let body = vec![cap(only_yours::UNANSWERED_BODY, t)];
        return standard(NAME, 480.0, only_yours::UNANSWERED_TITLE, None, body, foot, t);
    };
    let busy = held.busy;
    let mut body = Vec::new();
    if let Some(banner) = &held.banner {
        let (title, line) = only_yours::banner_words(banner, a);
        body.push(ui_kit::label("only-banner", &title, kit::NOTE, t.red).wrap());
        if !line.is_empty() {
            body.push(ui_kit::label("only-banner-sub", &line, kit::NOTE, t.text_tertiary).wrap());
        }
    }
    let all = only_yours::all_row(a).map(|words| (words, a.all_chosen()));
    let places = a.places();
    let rows = if a.shown.items.len() > LONG {
        // The All row stands before the items.
        let (first, t) = (usize::from(all.is_some()), *t);
        long_rows(
            5,
            NAME,
            a.shown.items.len() + first,
            move |s, i| match i.checked_sub(first) {
                None => Some("only-all".to_string()),
                Some(at) => Some(format!("only-{}", asked(s)?.shown.items.get(at)?.id)),
            },
            move |s, i| {
                let Some(at) = i.checked_sub(first) else {
                    let (words, checked) = all.as_ref()?;
                    return Some(all_row(words, *checked, busy, &t));
                };
                let a = asked(s)?;
                let item = a.shown.items.get(at)?;
                let (depth, left_out) = places.get(at).copied()?;
                let checked = a.chosen.contains(&item.id);
                Some(only_row(item, &only_yours::item_sub(a, item), checked, depth, left_out, busy, &t))
            },
        )
    } else {
        let mut rows = Vec::new();
        if let Some((words, checked)) = &all {
            rows.push(all_row(words, *checked, busy, t));
        }
        for (item, (depth, left_out)) in a.shown.items.iter().zip(places) {
            let checked = a.chosen.contains(&item.id);
            rows.push(only_row(item, &only_yours::item_sub(a, item), checked, depth, left_out, busy, t));
        }
        kit::rows(5, NAME, rows)
    };
    let who = who_rows(held, &a.shown, t);
    let people_h = (who.len() as f32 * PERSON_ROW).min(PEOPLE_MAX);
    let files_h = (s.actions.window.1 - FIXED - people_h).max(FILES_MIN);
    body.push(kit::list(
        5,
        NAME,
        Some(only_yours::heading(a)),
        scrolls("only-files", rows, files_h),
        only_yours::total(a).as_deref(),
        t,
    ));
    body.push(
        row()
            .w_full()
            .justify_between()
            .child(ui_kit::label("only-who", only_yours::WHO, type_::ITEM_TITLE, t.text))
            .child(ui_kit::label(
                "only-who-count",
                only_yours::people_count(a.shown.people.len(), a.shown.by_link),
                type_::CAPTION,
                t.text_tertiary,
            )),
    );
    body.push(kit::list(
        6,
        only_yours::WHO,
        None,
        scrolls("only-people", kit::rows(6, only_yours::WHO, who), PEOPLE_MAX),
        None,
        t,
    ));
    body.push(cap(&only_yours::caption(a), t));
    let ready = !busy && held.wait.is_none() && !a.none_chosen();
    let words = match &held.banner {
        _ if busy => "Sharing\u{2026}".to_string(),
        Some(banner) if banner.failed() && ready => only_yours::TRY_AGAIN.to_string(),
        _ => only_yours::share_words(a),
    };
    let kind = if ready { ButtonKind::Amber } else { ButtonKind::GhostOff };
    let mut share = button_keyed(SHARE_KEY.to_string(), &words, kind, ButtonSize::Medium, None, t);
    let mut not_now = button_md(only_yours::NOT_NOW, if busy { ButtonKind::GhostOff } else { ButtonKind::Ghost }, None, t);
    if ready {
        share = share.on_press(|s: &mut State| s.frames.shared.only_yours_share());
    }
    if !busy {
        not_now = not_now.autofocus().on_press_tx(|s: &mut State, tx| super::only_yours_flow::enter(s, tx));
    }
    let (title, line) = (only_yours::title(a), only_yours::why(held, a));
    standard(NAME, 480.0, &title, Some(&line), body, leading(vec![not_now, share]), t)
}

/// The folder `share` with the files in it only the person can open; `None`: there are none.
fn only_in<'a>(s: &'a State, share: &str) -> Option<&'a OnlyYours> {
    let folders = s.frames.shared.source.only_yours();
    folders.iter().find(|folder| folder.root_id == share).filter(|folder| !folder.items.is_empty())
}

/// One of those files: its name, and its size and day or why it can't be shared.
fn only_file(item: &OnlyYoursItem, t: &Theme) -> El {
    let detail = match &item.can_share {
        Ok(()) => only_yours::size_and_day(item),
        Err(why) => only_yours::why_not(why),
    };
    let id = &item.id;
    col()
        .key(format!("only-file-{id}"))
        .role("listitem")
        .label(format!("{}, {detail}", item.name))
        .w_full()
        .gap(space::S2)
        .px(space::S12)
        .py(space::S8)
        .child(ui_kit::label(format!("only-file-{id}-title"), &item.name, type_::ITEM_TITLE, t.text).wrap())
        .child(ui_kit::label(format!("only-file-{id}-sub"), &detail, type_::CAPTION, t.text_tertiary).wrap())
}

/// "Only you can open" in the window People of the folder `share`: its files, and the button that opens the question
/// about them.
pub(super) fn in_people(s: &State, n: usize, share: &str, t: &Theme) -> Vec<El> {
    const NAME: &str = "Only you can open";
    let Some(folder) = only_in(s, share) else {
        return Vec::new();
    };
    let rows = if folder.items.len() > LONG {
        let (keyed, built, t) = (share.to_string(), share.to_string(), *t);
        long_rows(
            n,
            NAME,
            folder.items.len(),
            move |s, i| Some(format!("only-file-{}", only_in(s, &keyed)?.items.get(i)?.id)),
            move |s, i| Some(only_file(only_in(s, &built)?.items.get(i)?, &t)),
        )
    } else {
        kit::rows(n, NAME, folder.items.iter().map(|item| only_file(item, t)).collect())
    };
    let able: Vec<&OnlyYoursItem> = folder.items.iter().filter(|item| item.can_share.is_ok()).collect();
    let mut out = vec![kit::list(n, NAME, Some(NAME), scrolls("only-files", rows, PEOPLE_MAX), None, t)];
    if !able.is_empty() {
        let words = only_yours::people_share_words(able.len(), able.iter().all(|item| item.is_folder));
        let root = share.to_string();
        out.push(
            button_keyed("only-open".to_string(), &words, ButtonKind::Outline, ButtonSize::Medium, None, t).on_press(
                move |s: &mut State| {
                    s.frames.shared.open_only_yours_of(&root);
                },
            ),
        );
    }
    out
}
