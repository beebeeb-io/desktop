//! Keep on this PC (DW-0784): choose which folders stay on this PC, many at once, and see
//! what each choice does before it happens. Over it: the question before downloaded copies
//! leave (DW-0784b). States: the folder list could not load (DW-0784c), no folders yet
//! (DW-0784d).
//!
//! Nothing changes until Apply. The choices are a draft (`KeepDraft`: the tree as it was when
//! the dialog opened, and a copy the dialog edits); the source hears once, in
//! `DriveSettings::apply_keep`, and ONLY of what the person changed in this dialog: the
//! folders newly kept and the folders newly not kept. Never the whole kept set: the tree a
//! person saw may be partial (folders not loaded yet) or stale (a folder kept on another
//! device meanwhile), and what they did not touch is not theirs to have changed.

use crate::State;
use crate::theme::icons_settings as ic;
use crate::theme::scale::space as sp;
use crate::theme::tokens::radius as rad;
use crate::theme::tokens::{Theme, type_};
use crate::ui::kit;
use crate::ui::settings_dialog::{self as dialogs, Weight};
use crate::ui::settings_notice::{self as notices, Tone};
use crate::ui::skin::{self, Skin};
use crate::ui::view_state::try_again;
use rune::{Align, El, TextStyle, col, el, row};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use super::{Dialog, SettingsUi};

/// One folder of the tree.
#[derive(Clone, PartialEq, Debug)]
pub struct Folder {
    /// The server's id of the folder.
    pub id: String,
    pub name: String,
    /// What it holds, as the Size column says it: "48 items", "4 devices".
    pub count: String,
    /// Its size in megabytes (the sums of the foot are made from these).
    pub mb: f32,
    /// Kept on this PC: this folder and everything in it, also what is added later.
    pub kept: bool,
    /// It has folders inside (it gets a disclosure), loaded or not.
    pub expandable: bool,
    /// Shown open.
    pub open: bool,
    pub children: Vec<Folder>,
}

/// The folder list, as the source has it.
#[derive(Clone, PartialEq, Debug)]
pub enum Keep {
    /// The first answer is still out.
    Loading,
    /// It could not load: nothing is changed (DW-0784c).
    Failed,
    /// The account's folders (none: DW-0784d), and the size of everything in the account
    /// in megabytes (what is not kept is online only).
    Ready { folders: Vec<Folder>, total_mb: f32 },
}

/// A folder's box.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Check {
    /// Kept on this PC, every folder inside too.
    On,
    /// Some folders inside are kept.
    Mixed,
    /// Online only.
    Off,
}

impl Folder {
    pub fn check(&self) -> Check {
        if self.kept {
            Check::On
        } else if self.children.iter().any(|c| c.check() != Check::Off) {
            Check::Mixed
        } else {
            Check::Off
        }
    }
    fn set_all(&mut self, kept: bool) {
        self.kept = kept;
        for c in &mut self.children {
            c.set_all(kept);
        }
    }
    /// Megabytes kept on this PC under this folder.
    fn kept_mb(&self) -> f32 {
        if self.kept {
            self.mb
        } else {
            // fold from +0.0: `Sum` of nothing is -0.0, which prints as "-0.0 MB".
            self.children.iter().map(Folder::kept_mb).fold(0.0, |a, b| a + b)
        }
    }
}

/// "1.4 GB", "27.8 MB": a size as the tree says it.
pub fn size(mb: f32) -> String {
    // A size is never negative and never "-0.0" (rounding, an empty sum).
    let mb = if mb > 0.0 { mb } else { 0.0 };
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else {
        format!("{mb:.1} MB")
    }
}

fn find<'a>(folders: &'a [Folder], id: &str) -> Option<&'a Folder> {
    folders
        .iter()
        .find_map(|f| if f.id == id { Some(f) } else { find(&f.children, id) })
}

/// Sets folder `id` and everything in it to `kept`; the folders it is in follow (all of a
/// folder's folders kept: kept; else not). `false`: no such folder.
pub fn set_in(folders: &mut [Folder], id: &str, kept: bool) -> bool {
    for f in folders.iter_mut() {
        if f.id == id {
            f.set_all(kept);
            return true;
        }
        if set_in(&mut f.children, id, kept) {
            // Unchecking one folder inside a kept folder keeps the others, one by one.
            f.kept = !f.children.is_empty() && f.children.iter().all(|c| c.kept);
            return true;
        }
    }
    false
}

/// The tree with "a kept folder keeps everything in it" written out: a source may mark only
/// the top-most folder as kept, and the boxes inside it are checked all the same.
pub fn normalised(mut folders: Vec<Folder>) -> Vec<Folder> {
    fn under(folders: &mut [Folder], kept_above: bool) {
        for f in folders {
            f.kept |= kept_above;
            under(&mut f.children, f.kept);
        }
    }
    under(&mut folders, false);
    folders
}

fn open_in(folders: &mut [Folder], id: &str) -> bool {
    folders.iter_mut().any(|f| {
        if f.id == id {
            f.open = !f.open;
            true
        } else {
            open_in(&mut f.children, id)
        }
    })
}

/// What a choice does once applied, on the folder's own row.
#[derive(Clone, PartialEq, Debug)]
pub enum Change {
    /// Its downloaded copies leave this PC.
    Leaves,
    /// It downloads.
    Downloads,
}

/// The choices not applied yet. `base` is the tree as the person saw it when the dialog
/// opened; `folders` is the copy the dialog edits. A change is a difference between the two,
/// never a difference from what the source says by now.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct KeepDraft {
    pub base: Vec<Folder>,
    pub folders: Vec<Folder>,
    /// The account's size in megabytes when the dialog opened (the foot's sum).
    pub total_mb: f32,
}

impl KeepDraft {
    /// A draft of `folders` with nothing changed yet.
    pub fn of(folders: Vec<Folder>, total_mb: f32) -> Self {
        let folders = normalised(folders);
        Self {
            base: folders.clone(),
            folders,
            total_mb,
        }
    }
    /// Checks or unchecks folder `id` and everything in it.
    pub fn toggle(&mut self, id: &str) {
        if let Some(keep) = find(&self.folders, id).map(|f| f.check() != Check::On) {
            set_in(&mut self.folders, id, keep);
        }
    }
    pub fn toggle_open(&mut self, id: &str) {
        open_in(&mut self.folders, id);
    }
    /// The folders whose choice differs from what the dialog opened on, top-most only: a
    /// folder inside one that changed the same way is part of that change. A folder above one
    /// that was unchecked is NOT a change (it goes mixed; what else is in it stays as it is).
    pub fn changes(&self) -> Vec<(&Folder, Change)> {
        let stored: &[Folder] = &self.base;
        fn walk<'a>(folders: &'a [Folder], stored: &[Folder], out: &mut Vec<(&'a Folder, Change)>) {
            for (i, f) in folders.iter().enumerate() {
                // The draft is a copy of what it opened on: a folder stands at the same place in both.
                let was = stored.get(i).filter(|s| s.id == f.id).or_else(|| find(stored, &f.id));
                match (was.is_some_and(|s| s.kept), f.kept) {
                    (true, false) if f.check() == Check::Off => out.push((f, Change::Leaves)),
                    (false, true) => out.push((f, Change::Downloads)),
                    (true, true) => {}
                    _ => walk(&f.children, was.map_or(&[], |s| &s.children), out),
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.folders, stored, &mut out);
        out
    }
    /// What Apply tells the source: the ids newly kept, and the ids newly not kept. Nothing
    /// about any folder the person did not change.
    pub fn delta(&self) -> (Vec<String>, Vec<String>) {
        let (mut keep, mut release) = (Vec::new(), Vec::new());
        for (folder, change) in self.changes() {
            match change {
                Change::Downloads => keep.push(folder.id.clone()),
                Change::Leaves => release.push(folder.id.clone()),
            }
        }
        (keep, release)
    }
    pub fn kept_mb(&self) -> f32 {
        self.folders.iter().map(Folder::kept_mb).fold(0.0, |a, b| a + b)
    }
}

/// Open the dialog on the stored choices (a fresh draft). The source reads its folder list now, when what it holds is
/// old: what it holds shows meanwhile, else that it loads.
pub fn open(ui: &mut SettingsUi) {
    ui.drive.keep_opened();
    ui.more.keep = match ui.drive.keep() {
        Keep::Ready { folders, total_mb } => KeepDraft::of(folders, total_mb),
        Keep::Failed | Keep::Loading => KeepDraft::default(),
    };
    ui.dialog = Some(Dialog::Keep);
}

/// The draft to edit. A list that arrived after the dialog opened (it opened on "couldn't
/// load", or before the source had answered) becomes the draft at the first press: what the
/// person sees is what they change.
fn adopted(ui: &mut SettingsUi) -> &mut KeepDraft {
    if ui.more.keep.base.is_empty()
        && let Keep::Ready { folders, total_mb } = ui.drive.keep()
    {
        ui.more.keep = KeepDraft::of(folders, total_mb);
    }
    &mut ui.more.keep
}

/// A folder list landed (`DriveSettings::keep_landed`): the open dialog shows it, unless the person has touched the one
/// they see (opened or checked a folder), which stays theirs.
pub fn landed(ui: &mut SettingsUi) {
    if ui.dialog == Some(Dialog::Keep)
        && ui.more.keep.folders == ui.more.keep.base
        && let Keep::Ready { folders, total_mb } = ui.drive.keep()
    {
        ui.more.keep = KeepDraft::of(folders, total_mb);
    }
}

/// The gate closed: no folder's name stays, and the dialog that shows them is not open when it opens again.
pub fn forget(ui: &mut SettingsUi) {
    if matches!(ui.dialog, Some(Dialog::Keep | Dialog::KeepConfirm)) {
        ui.dialog = None;
    }
    if !ui.more.keep.base.is_empty() {
        ui.more.keep = KeepDraft::default();
    }
}

/// The question (DW-0784b) was asked for by its frame id. Without a choice that removes
/// copies there is nothing to ask: the tree opens instead (on the draft, if there is one).
pub fn open_question(ui: &mut SettingsUi) {
    if ui.more.keep.changes().iter().any(|(_, c)| *c == Change::Leaves) {
        ui.dialog = Some(Dialog::KeepConfirm);
    } else if ui.more.keep.base.is_empty() {
        open(ui);
    } else {
        ui.dialog = Some(Dialog::Keep);
    }
}

/// Apply was pressed in the dialog: asked first when copies leave this PC (DW-0784b);
/// checking folders alone applies without a question.
fn apply(s: &mut State) {
    let ui = &mut s.settings;
    let changes = ui.more.keep.changes();
    if changes.is_empty() {
        return;
    }
    if changes.iter().any(|(_, c)| *c == Change::Leaves) {
        ui.dialog = Some(Dialog::KeepConfirm);
    } else {
        confirm(s);
    }
}

/// The person's changes go to the source, and only those; the dialog closes on Sync and File
/// Explorer. Nothing changed (no draft, or a draft equal to what it opened on): no call.
fn confirm(s: &mut State) {
    let ui = &mut s.settings;
    let (keep, release) = ui.more.keep.delta();
    if !keep.is_empty() || !release.is_empty() {
        ui.drive.apply_keep(&keep, &release);
    }
    ui.more.keep = KeepDraft::default();
    ui.dialog = None;
}

/// 13px/500 on a 17px line: a folder's name.
const NAME: TextStyle = type_::LIST_ITEM;
/// 13px/400 on a 17px line: what a choice does ("Leaves this Mac"), and "Some folders kept".
const NOTE: TextStyle = crate::theme::scale::text::READ;
/// 13px/400 on a 17px line: a folder's size ("48 items · 1.4 GB").
const SIZE: TextStyle = crate::theme::scale::text::READ;
/// A dialog row is 36 high, its content 16 from the card's edge: the End of a row ends at -16.
const ROW_H: f32 = 36.0;
const ROW_PAD: f32 = 16.0;
/// The tree shows ten rows at once, what the smallest window has room for: more scroll inside its frame, so the sum and
/// the buttons stay in sight.
const TREE_MAX_H: f32 = 10.0 * ROW_H;
/// From more rows than this only the rows in view are built.
const LONG: usize = 100;
/// The widths of the two dialogs.
const KEEP_W: f32 = 600.0;
const STOP_W: f32 = 440.0;

/// A folder's box (`.mk-ck`), 15 pt: a check when kept, a dash when some inside are kept.
fn check_mark(key: &str, state: Check, t: &Theme) -> El {
    let b = el().key(key.to_string()).size(15.0, 15.0).radius(rad::SM).center();
    match state {
        Check::On => b
            .fill(t.text)
            .child(kit::glyph(format!("{key}-mark"), &ic::CHECK, 11.0, t.paper)),
        Check::Mixed => b
            .fill(t.text)
            .child(el().key(format!("{key}-mark")).size(7.0, 1.6).radius(1.0).fill(t.paper)),
        Check::Off => b
            .fill(t.card)
            // `box-shadow: inset 0 0 0 1px` in the board's `--color-line-strong`.
            .box_shadow(rune::Shadow {
                spread: 1.0,
                ..kit::ring_inset(t.separator_strong)
            }),
    }
}

/// One row of the tree: 36 high, its content 16 from the card's edge on both sides, a hairline over it (not over the
/// first row) that starts and ends 16 in. `place`: its place in the whole list and how long that is, for a list that
/// builds only some of its rows.
fn tree_row(
    f: &Folder,
    depth: usize,
    change: Option<&Change>,
    first: bool,
    place: Option<(usize, usize)>,
    t: &Theme,
) -> El {
    let key = format!("tree-{}", f.id);
    let state = f.check();
    let (id_open, id_check) = (f.id.clone(), f.id.clone());
    let mut disclosure = el().key(format!("{key}-disc")).w(12.0).h(15.0).center_y();
    if f.expandable {
        disclosure = disclosure
            .role("button")
            .label(format!("{} {}", if f.open { "Close" } else { "Open" }, f.name))
            .expanded(f.open)
            .radius(rad::SM)
            .hover(t.hover)
            .focusable(true)
            // A list that grows past `LONG`, or shrinks to it, gives its rows another parent: focus stays on this arrow.
            .on_press_tx(move |s: &mut State, tx: &mut rune::Tx| {
                adopted(&mut s.settings).toggle_open(&id_open);
                tx.focus(format!("tree-{id_open}-disc"), tx.focus_visible());
            })
            .child(kit::glyph(
                format!("{key}-disc-icon"),
                if f.open { &ic::CARET_DOWN } else { &ic::CHEV_RIGHT_TREE },
                11.0,
                t.text_tertiary,
            ));
    }
    let said = match state {
        Check::On => concat!("kept on ", beebeeb_engine::device_word!()),
        Check::Mixed => "mixed",
        Check::Off => "online only",
    };
    let check = el()
        .key(format!("{key}-check"))
        .role("checkbox")
        .label(format!("{}, {said}", f.name));
    // Three states, also for assistive technology: Narrator reads "Lisbon trip, mixed".
    let check = match state {
        Check::Mixed => check.checked_mixed(),
        state => check.checked(state == Check::On),
    };
    let check = check
        .radius(rad::SM)
        .focusable(true)
        .on_press(move |s: &mut State| adopted(&mut s.settings).toggle(&id_check))
        .child(check_mark(&format!("{key}-ck"), state, t));
    let mut name = row()
        .key(format!("{key}-name"))
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .gap(sp::S7)
        .pl(22.0 * depth as f32)
        .child(disclosure)
        .child(check)
        .child(kit::glyph(format!("{key}-icon"), &ic::FOLDER, 15.0, t.text))
        .child(kit::label(format!("{key}-label"), f.name.clone(), NAME, t.text));
    match change {
        Some(change) => {
            let words = match change {
                Change::Leaves => concat!("Leaves ", beebeeb_engine::device_word!()),
                Change::Downloads => "Downloads",
            };
            name = name.child(kit::label(format!("{key}-note-text"), words, NOTE, t.text_tertiary));
        }
        None if state == Check::Mixed => {
            name = name.child(kit::label(
                format!("{key}-mixed"),
                "Some folders kept",
                NOTE,
                t.text_tertiary,
            ));
        }
        None => {}
    }
    let hair = if first { 0.0 } else { kit::HAIR };
    let mut inner = row()
        .key(key.clone())
        .role("treeitem")
        .label(f.name.clone())
        .w_full()
        .h(ROW_H)
        .center_y()
        // The hairline takes room (a CSS border): the row's content is centred under it.
        .border_sides([hair, 0.0, 0.0, 0.0], t.separator)
        .border_layout()
        .child(name)
        .child(
            kit::label(
                format!("{key}-size"),
                format!("{} · {}", f.count, size(f.mb)),
                SIZE,
                t.text_tertiary,
            )
            .align(Align::End),
        );
    if let Some((n, of)) = place {
        inner = inner.position_in_set(n, of);
    }
    el().key(format!("{key}-wrap")).w_full().px(ROW_PAD).child(inner)
}

/// A row that shows: the way to its folder (its place at each depth), and what its choice does.
struct Shown {
    way: Vec<u32>,
    change: Option<Change>,
}

impl Shown {
    /// How many folders it is in.
    fn depth(&self) -> usize {
        self.way.len().saturating_sub(1)
    }
}

/// The folder at `way`. `None`: the tree changed since.
fn at<'a>(folders: &'a [Folder], way: &[u32]) -> Option<&'a Folder> {
    let (first, rest) = way.split_first()?;
    let folder = folders.get(*first as usize)?;
    if rest.is_empty() { Some(folder) } else { at(&folder.children, rest) }
}

/// The rows that show, top to bottom: a folder, then, only when it is open, what is in it. `way` is the way to `folders`.
fn shown_rows(folders: &[Folder], changes: &HashMap<&str, &Change>, way: &mut Vec<u32>, out: &mut Vec<Shown>) {
    for (i, f) in folders.iter().enumerate() {
        way.push(i as u32);
        out.push(Shown {
            way: way.clone(),
            change: changes.get(f.id.as_str()).map(|c| (*c).clone()),
        });
        if f.open {
            shown_rows(&f.children, changes, way, out);
        }
        way.pop();
    }
}

/// The rows of a long tree, built as they come into view (`virtual_rows`), each from the draft as it is then.
fn long_rows(folders: &[Folder], shown: Vec<Shown>, t: &Theme) -> El {
    // The ids in the order drawn: another number whenever a folder opens, closes or comes.
    let mut order = std::hash::DefaultHasher::new();
    for f in shown.iter().filter_map(|r| at(folders, &r.way)) {
        f.id.hash(&mut order);
    }
    let version = order.finish();
    let (count, t) = (shown.len(), *t);
    let shown = Arc::new(shown);
    let keys = Arc::clone(&shown);
    col()
        .key("tree-rows-long")
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            ROW_H,
            move |s: &State, i| {
                let folder = keys.get(i).and_then(|r| at(&s.settings.more.keep.folders, &r.way));
                Cow::Owned(folder.map_or_else(|| format!("tree-oob-{i}"), |f| format!("tree-{}-wrap", f.id)))
            },
            move |s: &State, i| {
                let row = shown
                    .get(i)
                    .and_then(|r| Some((r, at(&s.settings.more.keep.folders, &r.way)?)));
                match row {
                    Some((r, f)) => tree_row(f, r.depth(), r.change.as_ref(), i == 0, Some((i + 1, count)), &t),
                    None => el().key("empty"),
                }
            },
        )
        .virtual_rows_version(version)
}

/// The frame of the tree: a card with an inset hairline, round at 10, around `content`.
fn framed(content: El, t: &Theme) -> El {
    col()
        .key("tree")
        .w_full()
        .radius(rad::LG)
        .fill(t.card)
        .child(content.clip_rounded(10.0))
        // The hairline is inside the card's edge and over the rows.
        .child(
            el().key("tree-ring")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(rad::LG)
                .box_shadow(kit::ring_inset(t.separator)),
        )
}

/// What stands in the card while there is no tree: a tile, what is the matter, and a sentence.
fn state_card(
    tone: Tone,
    icon: &'static rune::Icon,
    title: &str,
    body: Option<&str>,
    action: Option<El>,
    t: &Theme,
) -> El {
    let mut c = col()
        .key("tree-state")
        .role("group")
        .label(title.to_string())
        .w_full()
        .py(32.0)
        .px(24.0)
        .gap(6.0)
        .items_center()
        .child(notices::tile_sized(0, tone, icon, 40.0, t))
        .child(el().key("tree-state-gap").h(6.0))
        .child(kit::label("tree-state-title", title, type_::HEAD, t.text));
    if let Some(body) = body {
        c = c.child(
            kit::label("tree-state-text", body, NOTE, t.text_tertiary)
                .wrap()
                .w(340.0)
                .align(Align::Center),
        );
    }
    if let Some(a) = action {
        c = c.child(el().key("tree-state-gap2").h(6.0)).child(a);
    }
    c
}

/// The dialog on its scrim for `skin`, with only the buttons it is given (a sheet under the title bar on
/// macOS, centred on Windows). `Skin::dialog` is for the pair of Cancel and an action; Close alone is not one.
fn single(skin: Skin, name: &str, title: &str, sub: &str, body: Vec<El>, close: El, t: &Theme) -> El {
    use crate::ui::dialog::{Dialog as Card, Foot, Head, Sub, dialog, scrim};
    let d = Card {
        enter: Some(0),
        attached: skin == Skin::Mac,
        // Both skins keep 20 from the card's edge: the tree is 560 in the 600 card (win-26).
        side: Some(crate::ui::dialog::SETTINGS_SIDE),
        head: Head::Title {
            title,
            sub: Some(Sub::Wrap(sub)),
        },
        body,
        foot: Foot::Row(vec![close]),
        ..Card::new("dlg", name, KEEP_W)
    };
    let card = dialog(d, t);
    match skin {
        Skin::Windows => scrim(0.0, card, t),
        Skin::Mac => row()
            .key("scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .justify_center()
            .items_start()
            .fill(dialogs::scrim_color(t))
            .child(card),
    }
}

/// The numbers of a Cancel and an action button, in the order the skin draws them (macOS: Cancel first).
fn numbers(skin: Skin, first: usize) -> (usize, usize) {
    match skin {
        Skin::Mac => (first, first + 1),
        Skin::Windows => (first + 1, first),
    }
}

/// The tree of `draft` with the sum under it, and whether anything in it is changed. `long`: `draft` is the state's own,
/// so a long tree may build its rows from the state as they come into view.
fn choices(draft: &KeepDraft, long: bool, t: &Theme) -> (Vec<El>, bool) {
    let changes = draft.changes();
    let by_id: HashMap<&str, &Change> = changes.iter().map(|(f, c)| (f.id.as_str(), c)).collect();
    let mut shown = Vec::new();
    shown_rows(&draft.folders, &by_id, &mut Vec::new(), &mut shown);
    let mut list = col().key("tree-rows").role("tree").label("Folders").w_full();
    if long && shown.len() > LONG {
        list = list.child(long_rows(&draft.folders, shown, t));
    } else {
        for (i, r) in shown.iter().enumerate() {
            if let Some(f) = at(&draft.folders, &r.way) {
                list = list.child(tree_row(f, r.depth(), r.change.as_ref(), i == 0, None, t));
            }
        }
    }
    let list = el()
        .key("tree-scroll")
        .w_full()
        .max_h(TREE_MAX_H)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .child(list);
    let on_pc = draft.kept_mb();
    let sum = format!(
        concat!(
            "After Apply: {} on ",
            beebeeb_engine::device_word!(),
            " · {} online only. Changes that haven't uploaded yet stay on ",
            beebeeb_engine::device_word!(),
            " until they have."
        ),
        size(on_pc),
        size((draft.total_mb - on_pc).max(0.0))
    );
    let note = kit::label("dlg-sum", sum, dialog_sub(), t.text_secondary).wrap();
    let framed = framed(el().key("tree-clip").w_full().child(list), t);
    (vec![framed, note], !changes.is_empty())
}

/// The dialog (SYN-09, KEP-01..03, KEP-05). `first`: the number of its first button, after the pane's own.
pub fn dialog(ui: &SettingsUi, first: usize, t: &Theme) -> El {
    let skin = skin::current();
    let draft = &ui.more.keep;
    let name = concat!("Keep on ", beebeeb_engine::device_word!());
    let sub = concat!(
        "Folders you choose stay on ",
        beebeeb_engine::device_word!(),
        ". Everything else downloads when you open it."
    );
    let (cancel_n, action_n) = numbers(skin, first);
    // The tree and its sums are the draft's: what the person saw when it opened. The source is asked only while there is
    // none (its answer is a copy of the whole list): a list that arrived after that is shown as it is, and adopted at
    // the first press.
    let held = if draft.base.is_empty() { Some(ui.drive.keep()) } else { None };
    let (body, changed) = match held {
        None => choices(draft, true, t),
        Some(Keep::Loading) => (
            vec![framed(
                state_card(Tone::Neutral, &ic::SYNC, "Loading your folders…", None, None, t),
                t,
            )],
            false,
        ),
        Some(Keep::Failed) => {
            let again = try_again("tree-state", t).on_press(|s: &mut State| {
                s.settings.drive.reload_keep();
                open(&mut s.settings);
            });
            let b = framed(
                state_card(
                    Tone::Red,
                    &ic::WARN_CIRCLE,
                    "Couldn't load your folders",
                    Some(concat!(
                        "Nothing was changed. The folders you keep stay on ",
                        beebeeb_engine::device_word!(),
                        "."
                    )),
                    Some(again),
                    t,
                ),
                t,
            );
            (vec![b], false)
        }
        Some(Keep::Ready { folders, .. }) if folders.is_empty() => {
            let b = framed(
                state_card(
                    Tone::Neutral,
                    &ic::FOLDER,
                    "No folders yet",
                    Some(concat!(
                        "Once you add folders, you can choose which ones stay on ",
                        beebeeb_engine::device_word!(),
                        ". Files you keep one by one are in Available offline."
                    )),
                    None,
                    t,
                ),
                t,
            );
            // Nothing to choose: the one way out is Close.
            let close =
                dialogs::button(first, "Close", Weight::Quiet, t).on_press(|s: &mut State| s.settings.dialog = None);
            return single(skin, name, name, sub, vec![b], close, t)
                .modal(false, |s: &mut State| s.settings.dialog = None);
        }
        // Its folders are not in the state's draft yet, so every row is built here.
        Some(Keep::Ready { folders, total_mb }) => choices(&KeepDraft::of(folders, total_mb), false, t),
    };
    // Apply is dimmed until something changed.
    let mut apply_button = dialogs::button(action_n, "Apply", Weight::Primary, t);
    apply_button = if changed {
        apply_button.default_button().on_press(apply)
    } else {
        apply_button.opacity(0.45).disabled(true)
    };
    let cancel =
        dialogs::button(cancel_n, "Cancel", Weight::Quiet, t).on_press(|s: &mut State| s.settings.dialog = None);
    skin.dialog(name, KEEP_W, name, Some(sub), body, cancel, apply_button, t)
        .modal(false, |s: &mut State| s.settings.dialog = None)
}

/// The sub line's style of an attached sheet (13 on 17).
fn dialog_sub() -> TextStyle {
    crate::ui::dialog::ATTACHED_SUB
}

/// The question before downloaded copies leave this Mac (KEP-04): what leaves, that nothing is deleted from Beebeeb,
/// that changes not uploaded yet stay, and what downloads.
pub fn question(ui: &SettingsUi, first: usize, t: &Theme) -> El {
    let skin = skin::current();
    let changes = ui.more.keep.changes();
    let of = |kind: Change| -> Vec<&Folder> { changes.iter().filter(|(_, c)| *c == kind).map(|(f, _)| *f).collect() };
    let (leaves, downloads) = (of(Change::Leaves), of(Change::Downloads));
    let (title, mut says) = match leaves.as_slice() {
        [one] => (
            format!(
                concat!("Stop keeping {} on ", beebeeb_engine::device_word!(), "?"),
                one.name
            ),
            format!("Its {} ({}) become online only.", one.count, size(one.mb)),
        ),
        many => (
            format!(
                concat!("Stop keeping {} folders on ", beebeeb_engine::device_word!(), "?"),
                many.len()
            ),
            format!(
                "{} ({}) become online only.",
                many.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", "),
                size(many.iter().map(|f| f.mb).sum())
            ),
        ),
    };
    says.push_str(concat!(
        " They stay in Beebeeb and download again when you open them. Changes that haven't uploaded yet stay on ",
        beebeeb_engine::device_word!(),
        " until they have."
    ));
    match downloads.as_slice() {
        [] => {}
        [one] => says.push_str(&format!(" {} ({}) downloads now.", one.name, size(one.mb))),
        many => says.push_str(&format!(
            " {} folders ({}) download now.",
            many.len(),
            size(many.iter().map(|f| f.mb).sum())
        )),
    }
    let (cancel_n, action_n) = numbers(skin, first);
    let action = dialogs::button(action_n, "Apply", Weight::Primary, t)
        .default_button()
        .on_press(confirm);
    // Back to the dialog, with the choices kept.
    let cancel = dialogs::button(cancel_n, "Cancel", Weight::Secondary, t)
        .on_press(|s: &mut State| s.settings.dialog = Some(Dialog::Keep));
    skin.dialog(
        concat!("Stop keeping folders on ", beebeeb_engine::device_word!()),
        STOP_W,
        &title,
        Some(&says),
        Vec::new(),
        cancel,
        action,
        t,
    )
    .modal(false, |s: &mut State| s.settings.dialog = Some(Dialog::Keep))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: &str, mb: f32) -> Folder {
        Folder {
            id: id.into(),
            name: id.into(),
            count: String::new(),
            mb,
            kept: false,
            expandable: false,
            open: false,
            children: vec![],
        }
    }

    #[test]
    fn keeping_and_unkeeping_a_folder_reads_zero_mb_never_negative() {
        let mut d = KeepDraft::of(vec![folder("a", 12.3), folder("b", 4.0)], 16.3);
        d.toggle("a");
        d.toggle("a");
        assert_eq!(size(d.kept_mb()), "0.0 MB");
        assert_eq!(size(16.3 - d.kept_mb()), "16.3 MB");
        assert_eq!(size(-0.0), "0.0 MB");
        assert_eq!(size(-0.04), "0.0 MB");
    }
}
