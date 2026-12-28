//! New file (DW-1520 to DW-1522): New's menu in the Files window offers "New file…" (Ctrl+N), and
//! this dialog, over the Files window, picks the type (DW-1521) and names the file (DW-1522).
//!
//! **Nothing is made here.** Create file is an [`Intent::CreateFile`] that Files takes
//! (`frames::files::create_file`): the engine makes the file in the folder shown, encrypted on this
//! PC before it uploads. Opening it in the editor (DW-1523) is not bound yet. Word, Excel and
//! PowerPoint go on to New document (DW-1558) as an [`Intent::NewDocument`]. This group writes no
//! file and keeps no name it was not asked to.
//!
//! The dialog is drawn over whatever the Files window shows ([`over`], the registry's one line)
//! and holds the keyboard while it is open: a key it does not use stops at it, so nothing typed
//! here reaches the list under it (Delete there would move the selected file to Trash).

use rune::{col, el, row, text_input, Color, Cx, El, Key, KeyEvent, Shadow, TextEdit, TextStyle, Tx};

use super::{style, Intent};
use crate::frames::files::names::{self, NameError};
use crate::shell::app::{Screen, Section};
use crate::theme::scale;
use crate::theme::tokens::{self, type_, Theme};
use crate::ui::dialog::{self, Sub};
use crate::ui::settings_dialog::{button, Weight};
use crate::ui::{banner, field, kit, pill};
use crate::State;

/// Whether this build offers the Office editor's way to make a file: "New document…" (DW-1520) and the
/// Word, Excel and PowerPoint tiles (DW-1521). On since the editor landed (lock 4 of D-OV-3 is off).
pub const OFFICE_EDITOR: bool = true;

/// What a new file can be (DW-1521), in the board's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Markdown,
    Text,
    Word,
    Excel,
    PowerPoint,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Markdown, Kind::Text, Kind::Word, Kind::Excel, Kind::PowerPoint];

    /// The types the dialog offers in this build, in the board's order: the office ones only with
    /// [`OFFICE_EDITOR`].
    pub fn offered() -> &'static [Kind] {
        if OFFICE_EDITOR {
            &Kind::ALL
        } else {
            &Kind::ALL[..2]
        }
    }

    /// The type's word under its tile.
    pub fn word(self) -> &'static str {
        match self {
            Kind::Markdown => "Markdown",
            Kind::Text => "Text",
            Kind::Word => "Word",
            Kind::Excel => "Excel",
            Kind::PowerPoint => "PowerPoint",
        }
    }

    /// The extension a new file of this type gets.
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Markdown => ".md",
            Kind::Text => ".txt",
            Kind::Word => ".docx",
            Kind::Excel => ".xlsx",
            Kind::PowerPoint => ".pptx",
        }
    }

    /// An office document: made from a template in New document (DW-1558), not named here.
    pub fn office(self) -> bool {
        matches!(self, Kind::Word | Kind::Excel | Kind::PowerPoint)
    }

    /// The naming dialog's title (DW-1522).
    fn title(self) -> &'static str {
        match self {
            Kind::Markdown => "New Markdown file",
            _ => "New text file",
        }
    }

    fn index(self) -> usize {
        Kind::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }
}

/// The extensions a text file is offered (DW-1522), in the board's order.
pub const TEXT_EXTENSIONS: [&str; 7] = [".txt", ".py", ".js", ".json", ".sh", ".log", ".csv"];

/// The name a new file starts with, selected so typing replaces it.
pub const UNTITLED: &str = "Untitled";

/// The key of the name's text field, and of the extension's.
pub const NAME_INPUT: &str = "new-file-name";
pub const EXT_INPUT: &str = "new-file-ext";

/// Which question the dialog asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// DW-1521: what to make.
    Pick,
    /// DW-1522: its name, and its extension as a field of its own.
    Name,
    /// DW-1558: New document (`frames::office::edit::new_document`): Docs, Sheets or Slides, a template, a name.
    Document,
}

/// The New file dialog while it is open (`State::viewer`).
pub struct NewFile {
    pub step: Step,
    /// The type picked (outlined in ink: selection is neutral, never Amber).
    pub kind: Kind,
    /// The folder the file is made in: the one Files showed when New was pressed (`None`: the
    /// top of Files).
    pub folder: Option<String>,
    pub name: TextEdit,
    pub ext: TextEdit,
    /// Why the whole name (the name and its extension, [`NewFile::full_name`]) as it was when Create
    /// file was pressed can't be given. Typing in either field takes it away.
    pub error: Option<(String, NameError)>,
    /// The control that takes the keyboard once this change is on screen.
    pub(crate) focus: Option<&'static str>,
    /// New document's own state (`Step::Document`).
    pub(crate) doc: Option<crate::frames::office::edit::new_document::Doc>,
}

impl NewFile {
    /// The dialog on New document (DW-1558): `kind` is an office type, the name its default.
    pub(crate) fn document(
        folder: Option<String>,
        kind: Kind,
        doc: crate::frames::office::edit::new_document::Doc,
    ) -> NewFile {
        let mut nf = NewFile::new(folder);
        nf.step = Step::Document;
        nf.kind = kind;
        nf.name = TextEdit::new(crate::frames::office::edit::new_document::default_name(kind));
        nf.name
            .set_selection(0, crate::frames::office::edit::new_document::UNTITLED.len());
        // The field has the keyboard from the frame that shows it: a letter typed at once is the name's.
        nf.name.focused = true;
        nf.focus = None;
        nf.doc = Some(doc);
        nf
    }

    fn new(folder: Option<String>) -> NewFile {
        NewFile {
            step: Step::Pick,
            kind: Kind::Markdown,
            folder,
            name: TextEdit::new(""),
            ext: TextEdit::new(""),
            error: None,
            focus: Some(type_key(0)),
            doc: None,
        }
    }

    /// The name as it would be made: the name, then the extension (a dot added if it has none).
    pub fn full_name(&self) -> String {
        let ext = self.ext.text.trim();
        let ext = if ext.is_empty() || ext.starts_with('.') {
            ext.to_string()
        } else {
            format!(".{ext}")
        };
        format!("{}{ext}", self.name.text.trim())
    }
}

/// The key of a type's tile (the focus target is a `&'static str`).
fn type_key(i: usize) -> &'static str {
    ["type-0", "type-1", "type-2", "type-3", "type-4"]
        .get(i)
        .copied()
        .unwrap_or("type-0")
}

fn chip_key(i: usize) -> &'static str {
    ["chip-0", "chip-1", "chip-2", "chip-3", "chip-4", "chip-5", "chip-6"]
        .get(i)
        .copied()
        .unwrap_or("chip-0")
}

pub(crate) fn ui(s: &mut State) -> Option<&mut NewFile> {
    s.viewer.new_file.as_mut()
}

/// The Files window is on screen, behind no settings and no open file: where the dialog belongs.
fn in_files(s: &State) -> bool {
    matches!(s.shell.app.screen(), Screen::Drive(route) if route.item.is_none() && route.section == Section::Files)
}

/// New file… (DW-1520's item, Ctrl+N): the dialog on the type, Markdown chosen. `false`: the
/// folder shown takes no new files (Backups, a service's folder: New is dimmed there).
pub fn begin(s: &mut State) -> bool {
    // Open already (a second Ctrl+N in the same frame): it stays as it is, nothing typed is lost.
    if s.viewer.new_file.is_some() || !in_files(s) || !s.can_add() {
        return false;
    }
    s.actions.menu = None;
    s.viewer.new_file = Some(NewFile::new(s.listing.folder.id.clone()));
    true
}

/// New document (DW-1558): the dialog over the Files window on `kind`. `false`: not here (Files is not shown, the
/// folder takes no new files, or a dialog is open already). The source that makes the document is the window's own.
pub(crate) fn begin_document(s: &mut State, kind: Kind, folder: Option<String>) -> bool {
    if s.viewer.new_file.is_some() || !in_files(s) || !s.can_add() {
        return false;
    }
    s.actions.menu = None;
    let source = super::route_source(s);
    let doc = crate::frames::office::edit::new_document::Doc::new(source);
    s.viewer.new_file = Some(NewFile::document(folder, kind, doc));
    true
}

/// A New document the engine answered: the new file `id` opens in the editor from the source that made it.
pub(crate) fn open_made(s: &mut State, source: Box<dyn super::ViewerSource>, id: &str) -> bool {
    s.viewer.new_file = None;
    s.viewer.refocus_list = false;
    super::open_from(s, source, id)
}

/// Cancel, Esc, a press on the scrim, and after Create file or an office type's Continue: the
/// dialog closes and the keyboard goes back to the Files list, as Files' own dialogs give it back.
pub fn close(s: &mut State) {
    if s.viewer.new_file.take().is_some() {
        s.viewer.refocus_list = true;
    }
}

/// Where the keyboard goes back to in the Files window: the list (Files' `focus_list`).
pub fn list_key(s: &State) -> &'static str {
    if s.list_error.is_some() {
        "file-list-error"
    } else if s.listing.items.is_empty() && s.can_add() {
        "empty-area"
    } else {
        "rows"
    }
}

/// Choose a type (a press on its tile, or the arrows).
pub fn choose(s: &mut State, kind: Kind) {
    if let Some(nf) = ui(s) {
        nf.kind = kind;
        nf.focus = Some(type_key(kind.index()));
    }
}

fn step_kind(s: &mut State, delta: isize) {
    let Some(kind) = s.viewer.new_file.as_ref().map(|nf| nf.kind) else {
        return;
    };
    let offered = Kind::offered();
    let at = offered.iter().position(|k| *k == kind).unwrap_or(0) as isize;
    let next = (at + delta).rem_euclid(offered.len() as isize) as usize;
    choose(s, offered[next]);
}

/// Continue (DW-1521): Markdown and Text are named next (DW-1522); an office type goes on to New
/// document with that app's templates (DW-1558), which the shell opens.
pub fn go_on(s: &mut State) {
    let Some(nf) = ui(s) else { return };
    if nf.kind.office() && OFFICE_EDITOR {
        let kind = nf.kind;
        close(s);
        s.viewer.asked.push(Intent::NewDocument(kind));
        return;
    }
    nf.step = Step::Name;
    nf.name = TextEdit::new(UNTITLED);
    nf.name.set_selection(0, UNTITLED.len());
    nf.ext = TextEdit::new(nf.kind.ext());
    nf.error = None;
    // The field has the keyboard from the frame that shows it: a letter typed at once is the name's.
    nf.name.focused = true;
    nf.focus = None;
}

/// A suggested extension (DW-1522's chips): it goes into the extension's field.
pub fn choose_ext(s: &mut State, ext: &str) {
    if let Some(nf) = ui(s) {
        nf.ext = TextEdit::new(ext);
        nf.error = None;
    }
}

/// Create file (DW-1522): the name is checked by the rules of Rename (DW-0410b) against what the
/// folder holds; a name that can be given is asked of the engine ([`Intent::CreateFile`]) and the
/// dialog closes. Nothing is written here.
pub fn create(s: &mut State) {
    let Some(nf) = s.viewer.new_file.as_ref() else { return };
    if nf.step != Step::Name {
        return;
    }
    let full = nf.full_name();
    let others = s.listing.items.iter().map(|i| (i.name.as_str(), i.is_folder));
    // The extension alone is not a name: a blank name would make a hidden file called `.txt`.
    let checked = if nf.name.text.trim().is_empty() {
        Err(NameError::Empty)
    } else {
        // The host the Files window checks its names for (Rename and New folder do the same).
        names::check_on(s.actions.host, &full, others)
    };
    match checked {
        Ok(name) => {
            let folder = nf.folder.clone();
            close(s);
            s.viewer.asked.push(Intent::CreateFile { folder, name });
        }
        Err(why) => {
            if let Some(nf) = ui(s) {
                nf.error = Some((full, why));
                nf.focus = Some(NAME_INPUT);
            }
        }
    }
}

/// The control the dialog wants focused once its change is on screen (for `viewers::poll`).
pub fn take_focus(s: &mut State) -> Option<&'static str> {
    ui(s).and_then(|nf| nf.focus.take())
}

/// The route left Files (another section, settings, a file): the dialog goes with it.
pub fn sync(s: &mut State) {
    crate::frames::office::edit::new_document::poll(s);
    if s.viewer.new_file.is_some() && !in_files(s) {
        s.viewer.new_file = None;
    }
}

/// The dialog's keys while focus is on one of its controls (a tile, a chip, a button): the arrows
/// choose, Esc closes; Tab, Space and Enter are Rune's (move focus, press). Every other key stops
/// here: none reaches the Files window under the dialog.
fn dialog_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(step) = s.viewer.new_file.as_ref().map(|nf| nf.step) else {
        return false;
    };
    let delta = match &ev.key {
        Key::Tab | Key::Enter => return false,
        Key::Text(t) if t == " " && !ev.mods.cmd && !ev.mods.alt => return false,
        Key::Escape => {
            close(s);
            return true;
        }
        Key::Left | Key::Up if step == Step::Document => {
            return crate::frames::office::edit::new_document::arrow(s, ev, tx, -1);
        }
        Key::Right | Key::Down if step == Step::Document => {
            return crate::frames::office::edit::new_document::arrow(s, ev, tx, 1);
        }
        Key::Left | Key::Up => -1,
        Key::Right | Key::Down => 1,
        _ => return true,
    };
    if ev.mods.cmd || ev.mods.alt {
        return true;
    }
    let focused = tx.focused().map(str::to_string);
    match step {
        Step::Pick if focused.as_deref().is_some_and(|k| k.starts_with("type-")) => step_kind(s, delta),
        Step::Name => {
            if let Some(i) = focused
                .as_deref()
                .and_then(|k| k.strip_prefix("chip-"))
                .and_then(|n| n.parse::<usize>().ok())
            {
                let n = TEXT_EXTENSIONS.len() as isize;
                let next = (i as isize + delta).rem_euclid(n) as usize;
                choose_ext(s, TEXT_EXTENSIONS[next]);
                if let Some(nf) = ui(s) {
                    nf.focus = Some(chip_key(next));
                }
            }
        }
        Step::Pick | Step::Document => {}
    }
    if let Some(key) = take_focus(s) {
        tx.focus(key, true);
    }
    true
}

/// A field's keys before the field edits (Rune gives a focused field's keys to no ancestor): Esc
/// closes; what a one-line field edits, Tab and Enter (Create file, the default button) go on;
/// anything else (F2, Ctrl+N, Up, Page Down …) stops here, so it never reaches the list behind.
pub(crate) fn field_key(s: &mut State, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Escape => {
            close(s);
            true
        }
        Key::Text(_)
        | Key::Left
        | Key::Right
        | Key::Home
        | Key::End
        | Key::Backspace
        | Key::Delete
        | Key::Tab
        | Key::Enter => false,
        Key::Command(c) => !matches!(c, 'a' | 'c' | 'x' | 'v' | 'z' | 'y'),
        _ => true,
    }
}

/// The name's field. An edit that arrives after the dialog closed (two keys in one frame) goes to a
/// field nobody shows, never to the Files window's search.
pub(crate) fn name_edit(s: &mut State) -> &mut TextEdit {
    match s.viewer.new_file.as_mut() {
        Some(nf) => &mut nf.name,
        None => &mut s.viewer.stray,
    }
}

fn ext_edit(s: &mut State) -> &mut TextEdit {
    match s.viewer.new_file.as_mut() {
        Some(nf) => &mut nf.ext,
        None => &mut s.viewer.stray,
    }
}

// ---------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------

/// The extension inside a type's document outline: mono 10px on a 17px line.
const DOC_EXT: TextStyle = TextStyle::new(10.0, 400.0).family(rune::tok::Family::Mono).lh(17.0);
/// The extension's field (`.kit-field-value.font-mono`): mono 11.5px on a 17px line.
const EXT_VALUE: TextStyle = scale::text::META_MONO_LOOSE;
/// A suggested extension (`.kit-chip`): 12px/600 on a 17px line.
const CHIP: TextStyle = scale::text::BODY_SEMI_LOOSE;
/// A type's tile: the dialog's 512 across five, 12 apart.
const TILE_W: f32 = (512.0 - 4.0 * 12.0) / 5.0;
/// The outline of a document in a type's tile.
const DOC_W: f32 = 44.0;

/// Where the browser paints a box laid out at `x`, `w` wide (points, from a parent on a whole
/// device pixel): both edges rounded to the device pixel of a 200 % display, each on its own. The
/// dialog's card is drawn at its exact place, a quarter point down as the board's
/// (`pixel_snap(false)`), so the boxes in it are put on the board's edges here: across, at whole
/// device pixels; down, where the card's half pixel puts them, as there.
fn snapped(x: f32, w: f32) -> (f32, f32) {
    let left = field::snap(x);
    (left, field::snap(x + w) - left)
}

/// A row of boxes at the browser's painted edges: `boxes` are (laid-out x, laid-out width, the
/// box); each is placed by its margin from the last one's painted right edge. The words in a box
/// stay where the browser draws them (text is not snapped): the caller offsets them by [`drift`].
fn snapped_row(key: &'static str, boxes: Vec<(f32, f32, El)>) -> El {
    let mut r = row().key(key);
    let mut right = 0.0;
    for (x, w, b) in boxes {
        let (left, width) = snapped(x, w);
        r = r.child(b.w(width).ml(left - right));
        right = left + width;
    }
    r
}

/// How far the middle of a box laid out at `x`, `w` wide is from the middle of where it is
/// painted: the words centred in it are moved back by this, to the browser's place.
fn drift(x: f32, w: f32) -> f32 {
    let (left, width) = snapped(x, w);
    (x + w / 2.0) - (left + width / 2.0)
}

/// An inset ring `width` wide (CSS `box-shadow: inset 0 0 0 <width>`).
fn inset(width: f32, color: Color) -> Shadow {
    Shadow {
        x: 0.0,
        y: 0.0,
        blur: 0.0,
        spread: width,
        color,
        inset: true,
    }
}

/// An inset ring as the board's browser paints one in this dialog, for the first child of the box it
/// rings (it takes no room; content drawn after it lies over it, as over a CSS inset shadow). The
/// dialog is centred on a quarter point, so a box's top and bottom edges fall on half a device pixel.
/// There the browser clips the shadow to the box and also anti-aliases the shadow's own edge: the
/// outer, half-covered row gets a quarter of the ring's colour, the inner one half (measured on
/// DW-1521's tiles: 186 over the selection's 242 for the dark ring, 200 over 232 for a document's
/// outline). A ring drawn under a hard-edged clip of the same box mixes the same way, and on whole
/// pixels (the left and right edges) it is as before.
fn ring_under_clip(key: String, width: f32, radius: f32, color: Color) -> El {
    el().key(key)
        .a11y_hidden()
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .clip_rounded(0.0)
        .child(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radius(radius)
                .box_shadow(inset(width, color)),
        )
}

/// One type (DW-1521): a tile with the outline of a document holding the extension, the word under
/// it. `x`: where the board lays the tile out, from the body's left edge.
fn type_tile(kind: Kind, on: bool, x: f32, t: &Theme) -> El {
    let i = kind.index();
    let key = type_key(i);
    let (tile_left, _) = snapped(x, TILE_W);
    let doc_x = x + (TILE_W - DOC_W) / 2.0;
    let (doc_left, _) = snapped(doc_x, DOC_W);
    let doc = el()
        .key(format!("{key}-doc"))
        .size(DOC_W, 54.0)
        .ml(doc_left - tile_left)
        .radius(tokens::radius::SM)
        .center()
        .child(ring_under_clip(format!("{key}-doc-ring"), 1.5, 4.0, t.text_tertiary))
        .child(kit::label(format!("{key}-ext"), kind.ext(), DOC_EXT, t.text_secondary).offset(doc_x - doc_left, 0.0));
    let (ring_width, ring_color) = if on { (2.0, t.text) } else { (kit::HAIR, t.separator) };
    let tile = col()
        .key(key)
        .role("radio")
        .label(format!("{}, {}", kind.word(), kind.ext()))
        .checked(on)
        .h(101.0)
        .py(scale::space::S12)
        .gap(scale::space::S8)
        .items_start()
        .radius(tokens::radius::LG)
        .focusable(true)
        .focus_ring(2.0, 2.0, t.accent_deep)
        .cursor(rune::Cursor::Pointer)
        .child(ring_under_clip(format!("{key}-ring"), ring_width, 10.0, ring_color))
        .child(doc)
        .child(
            row().key(format!("{key}-word")).w_full().justify_center().child(
                kit::label(
                    format!("type-{i}-label"),
                    kind.word(),
                    style::SUB,
                    if on { t.text_secondary } else { t.text_tertiary },
                )
                .offset(drift(x, TILE_W), 0.0),
            ),
        )
        .on_press(move |s: &mut State| choose(s, kind))
        .on_double_press(move |s: &mut State| {
            choose(s, kind);
            go_on(s);
        });
    if on {
        tile.fill(t.selection)
    } else {
        tile.hover(t.hover)
    }
}

/// Both steps' Cancel: Enter on it is its own, never the main button's (the Files window has no web focus).
fn cancel(t: &Theme) -> El {
    banner::pressable(button(1, "Cancel", Weight::Quiet, t), |s: &mut State, _: &mut Tx| close(s))
}

/// DW-1521: what to make.
fn pick(nf: &NewFile, t: &Theme) -> El {
    let label = kit::label("dlg-label", "PICK A TYPE", type_::SECTION_LABEL, t.text_tertiary).w_full();
    let tiles = snapped_row(
        "types",
        Kind::offered()
            .iter()
            .copied()
            .enumerate()
            .map(|(i, kind)| {
                let x = i as f32 * (TILE_W + 12.0);
                (x, TILE_W, type_tile(kind, kind == nf.kind, x, t))
            })
            .collect(),
    )
    .role("radiogroup")
    .label("Pick a type")
    .w_full();
    let foot = row()
        .center_y()
        .justify_end()
        .child(
            banner::pressable(button(0, "Continue", Weight::Primary, t), |s: &mut State, _: &mut Tx| go_on(s))
                .default_button(),
        )
        .child(cancel(t));
    dialog::card(
        "New file",
        560.0,
        "New file",
        Some(Sub::Wrap(concat!(
            "Encrypted on ",
            beebeeb_engine::device_word!(),
            " before it leaves"
        ))),
        vec![label, tiles],
        foot,
        t,
    )
}

/// The extension's field: its own, beside the name (`.kit-field`, recessed at rest).
fn ext_field(nf: &NewFile, t: &Theme) -> El {
    let focused = nf.ext.focused;
    kit::note_text("field-1-value", "field-1-value-box", &nf.ext.text, EXT_VALUE, t.text);
    let input = text_input(&nf.ext, EXT_VALUE)
        .key(EXT_INPUT)
        .label("Extension")
        .single_line()
        .color(t.text)
        .caret(t.accent_deep, field::selection(t))
        .selection_style(rune::SelectionStyle::new(field::selection(t)))
        .on_edit(ext_edit)
        .on_input_key(field_key)
        .grow(1.0)
        .min_w(0.0);
    let main = row()
        .key("field-1-main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .center_y()
        .child(input)
        // The value's box, for the gate: the board's value span is as wide as the field's inside.
        .child(
            el().key("field-1-value-box")
                .a11y_hidden()
                .absolute(0.0, 0.0)
                .w_full()
                .h_full(),
        );
    let well = row()
        .key("field-1")
        .w(90.0)
        .h(28.0)
        .px(scale::space::S8)
        .center_y()
        .radius(tokens::radius::MD)
        .fill(if focused { t.card } else { t.field })
        .border(1.0, if focused { t.accent_deep } else { Color::TRANSPARENT })
        .border_layout()
        .child(main);
    if focused {
        field::ringed(well, "field-1-ring", 3.0, 6.0, t.accent.alpha(0.30))
    } else {
        well.box_shadow(kit::ring_inset(t.separator))
    }
}

/// A suggested extension (`.kit-chip.tone-neutral`); the chosen one is ink with paper words. `x`, `w`:
/// where the board lays it out (its words' width and 10 on each side).
fn chip(i: usize, ext: &'static str, on: bool, _x: f32, _w: f32, t: &Theme) -> El {
    let tone = if on { pill::Tone::Accent } else { pill::Tone::Neutral };
    pill::pill(chip_key(i), ext, tone, false, t)
        .role("radio")
        .h(26.0)
        .checked(on)
        .focusable(true)
        .focus_ring(2.0, 2.0, t.accent_deep)
        .cursor(rune::Cursor::Pointer)
        .on_press(move |s: &mut State| choose_ext(s, ext))
}

/// DW-1522: the name, the extension as its own field, and the extensions a text file is offered.
fn name(nf: &NewFile, t: &Theme) -> El {
    let error = nf
        .error
        .as_ref()
        .filter(|(given, _)| given == &nf.full_name())
        .map(|(_, why)| why.message());
    let name_field = field::bare_field(
        field::Bare {
            key: "field-0",
            name: "Name",
            message: error.as_deref(),
            error: error.is_some(),
        },
        &nf.name,
        NAME_INPUT,
        name_edit,
        |input| input.on_input_key(field_key),
        t,
    );
    let fields = row()
        .key("name-row")
        .w_full()
        .gap(scale::space::S8)
        .items_start()
        .child(el().key("name-cell").grow(1.0).min_w(0.0).child(name_field))
        .child(ext_field(nf, t));
    let mut body = vec![fields];
    if nf.kind == Kind::Text {
        // The seven fit on one line of the dialog's 412.
        let mut x = 0.0;
        let mut boxes = Vec::new();
        for (i, ext) in TEXT_EXTENSIONS.into_iter().enumerate() {
            let w = rune::text::advance(ext, CHIP) + 20.0;
            boxes.push((x, w, chip(i, ext, nf.ext.text == ext, x, w, t)));
            x += w + 6.0;
        }
        body.push(
            snapped_row("chips", boxes)
                .role("radiogroup")
                .label("Extension")
                .w_full(),
        );
    }
    let foot = row()
        .center_y()
        .justify_end()
        .child(
            banner::pressable(button(0, "Create file", Weight::Primary, t), |s: &mut State, _: &mut Tx| create(s))
                .default_button(),
        )
        .child(cancel(t));
    dialog::card(nf.kind.title(), 460.0, nf.kind.title(), None, body, foot, t)
}

/// The Files window with the New file dialog over it, while it is open; else `behind` as it is.
/// The registry's one line (`shell/registry.rs`, `view`).
pub fn over(s: &State, cx: &mut Cx<State>, behind: El) -> El {
    if !in_files(s) {
        return behind;
    }
    // One parent whether the dialog is open or not: the list behind it keeps its identity (its
    // scroll position, hover and focus) when the dialog opens and closes.
    let window = el().key("window-with-new-file").w_full().h_full().child(behind);
    let Some(nf) = s.viewer.new_file.as_ref() else {
        return window;
    };
    let t = tokens::theme(crate::theme::dark(cx));
    let card = match nf.step {
        Step::Pick => pick(nf, &t),
        Step::Name => name(nf, &t),
        Step::Document => crate::frames::office::edit::new_document::card(nf, &t),
    };
    // Under the caption: the window can still be moved and closed (`.mk-scrim`).
    let layer = el()
        .key("dialog-new-file")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(dialog::scrim(crate::TITLEBAR_H, card, &t))
        .on_key(dialog_key)
        .modal_tx(false, |s: &mut State, _tx: &mut Tx| close(s))
        // Its opener (the New menu's row, Ctrl+N in the list) is gone or is the list: the keyboard goes back to the
        // list, as after Files' own dialogs (`ui::dialog::modal_back`'s fallback).
        .focus_return(list_key(s));
    window.child(layer)
}
