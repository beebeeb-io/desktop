//! The office editor in the window (the board's "Office on Windows": DW-1507 and its states): the
//! window's own toolbar with the file's path, the ribbon (tabs, command search, Share, Save, the
//! tab's tools), the outline, the page on its stage, and the status line.
//!
//! What is here is the editor's FRAME. The page is drawn from what [`super::source::ViewerSource::open`]
//! hands over ([`WordDoc`]: the board's sample in a development build), and every command a control stands for is
//! asked of the live editor (`frames::office::edit`) when one runs on the document, else of the app around it as
//! [`super::Intent::Office`], which says "Not built yet" for the board's sample. Nothing is typed, saved or changed by
//! this file.
//!
//! Keys: the window's caption, sidebar and toolbar keep the keys every window has. The editor's
//! own are `rib*` (the ribbon), `rt-<N>` / `rp-<N>` / `rsep-<N>` (its tools, pop-up buttons and
//! hairlines, in order), `ol*` (the outline), `stage`, `page`, `pg-<N>` (the page's lines),
//! `float`, `ft-<N>` (the selection's tools) and `st-<N>` (the status line's parts).

use std::fmt;

use rune::tok::Family;
use rune::{col, el, rich, row, Color, Cx, El, Icon, Span, TextStyle};
use zeroize::Zeroize;

use super::office_icons as oi;
use super::source::OpenFile;
use super::{style, Intent, Ui};
use crate::frames::office::docs::DocBody;
use crate::theme::icons;
use crate::theme::scale;
use crate::theme::tokens::{self, type_, Theme};
use crate::ui::button::{button, keys, ButtonState, Size, Variant};
use crate::ui::toolbar::{self as tb, press, Bar, Details, New, Sort, View};
use crate::ui::{caption, kit, sidebar, status_bar};
use crate::State;

/// 12px/600 on 15px: the ribbon's tab that is open.
const TAB_ON: TextStyle = type_::BODY_SEMI;
/// 12px/500 on 15px: the other tabs.
const TAB: TextStyle = TextStyle::new(12.0, 500.0).lh(15.0);
/// 11px/500 on 14px (`.t-cap`): the command search's words.
const CAP: TextStyle = type_::CAPTION;
/// 12.5px/400 on 17px: a pop-up button's choice.
const POP: TextStyle = type_::SEARCH;
/// 10px mono, 500: a shortcut inside a button.
const HINT: TextStyle = TextStyle::new(10.0, 500.0)
    .family(Family::Mono)
    .lh(14.2857)
    .tracking(-0.06);
/// 10px/600 on 13px, tracked 0.7px, capitals (`.t-label`).
const PANE_LABEL: TextStyle = type_::SECTION_LABEL;
/// 12px on 15px: an outline line.
const OUTLINE: TextStyle = scale::text::SUB;
const OUTLINE_TOP: TextStyle = type_::BODY_SEMI;
/// The page's own type: the document's, not the app's.
const DOC_TITLE: TextStyle = TextStyle::new(20.0, 650.0).lh(26.0);
const DOC_BYLINE: TextStyle = TextStyle::new(11.0, 400.0).lh(17.0);
const DOC_HEADING: TextStyle = TextStyle::new(14.0, 650.0).lh(17.0);
const DOC_BODY: TextStyle = TextStyle::new(12.5, 400.0).lh(20.0);
/// 11.5px/600 on 17px: "Encrypted" in the status line.
const STATUS_ENC: TextStyle = scale::text::STATUS_SEMI;
const STATUS_MONO: TextStyle = scale::text::META_MONO_LOOSE;
/// The letters of Bold, Italic, Underline and Strikethrough.
pub(crate) const LETTER_HEAVY: TextStyle = TextStyle::new(13.5, 800.0).lh(17.0);
pub(crate) const LETTER: TextStyle = TextStyle::new(13.5, 700.0).lh(17.0);

/// The page's ink: a document is near-black on white in both themes.
fn ink() -> Color {
    rune::color::hex("#0D0D0D").unwrap_or(Color::BLACK)
}

/// A selection in the document, as the editor reports it.
#[derive(Clone, PartialEq)]
pub struct Selection {
    /// Which section's paragraph, and the bytes of it that are selected.
    pub section: usize,
    pub range: std::ops::Range<usize>,
    /// Where the selection's tools go, from the page's top-left corner.
    pub tools_at: (f32, f32),
}

/// One section of a document: its heading, its paragraph, and a table under it if it has one
/// (rows of cells, the first row the headings).
#[derive(Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub text: String,
    pub table: Option<Vec<Vec<String>>>,
}

/// Whether what is on screen is what is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// The version in the status line is what is on screen.
    Saved,
    /// There are changes no version holds yet (DW-1552).
    Unsaved,
}

/// A text document as the editor shows it (DW-1507).
#[derive(Clone, PartialEq)]
pub struct WordDoc {
    pub title: String,
    pub byline: String,
    /// The sections on the page in view.
    pub sections: Vec<Section>,
    /// The document's headings, the title first; `at` is the one the caret is in.
    pub outline: Vec<String>,
    pub at: usize,
    pub pages: u32,
    pub words: u32,
    pub language: String,
    /// When this version was saved ("09:12").
    pub saved_at: String,
    pub selection: Option<Selection>,
    pub kept: Kept,
    /// An older Word file (.doc): it opens and saves in the same format (DW-1511).
    pub older: bool,
}

/// Its counts, never a word of it.
impl fmt::Debug for WordDoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WordDoc({} pages, {} words)", self.pages, self.words)
    }
}

impl WordDoc {
    /// Overwrite the decrypted words held here (see [`OpenFile::wipe`]).
    pub fn wipe(&mut self) {
        self.title.zeroize();
        self.byline.zeroize();
        for section in &mut self.sections {
            section.heading.zeroize();
            section.text.zeroize();
            for cell in section.table.iter_mut().flatten().flatten() {
                cell.zeroize();
            }
        }
        for line in &mut self.outline {
            line.zeroize();
        }
        self.selection = None;
    }
}

/// The ribbon's tabs of a text document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Home,
    Insert,
    Layout,
    Review,
    /// A live workbook's third tab (DW-1559).
    Data,
    /// A live workbook's fourth tab (DW-1559).
    Formulas,
}

impl Tab {
    /// A text document's row (and a deck's, under its own words: `edit::slide::tab_label`).
    pub const ALL: [Tab; 4] = [Tab::Home, Tab::Insert, Tab::Layout, Tab::Review];
    /// A live workbook's row.
    pub const SHEET: [Tab; 4] = [Tab::Home, Tab::Insert, Tab::Data, Tab::Formulas];
    pub fn label(self) -> &'static str {
        match self {
            Tab::Home => "Home",
            Tab::Insert => "Insert",
            Tab::Layout => "Layout",
            Tab::Review => "Review",
            Tab::Data => "Data",
            Tab::Formulas => "Formulas",
        }
    }

    /// The row and its words for what is open: a live workbook has Data and Formulas, a live deck Design and
    /// Transitions.
    pub fn row_of(kind: Option<beebeeb_office_protocol::office::EditKind>) -> [(Tab, &'static str); 4] {
        use beebeeb_office_protocol::office::EditKind;
        match kind {
            Some(EditKind::Xlsx) => Tab::SHEET.map(|tab| (tab, tab.label())),
            Some(EditKind::Pptx) => Tab::ALL.map(|tab| (tab, crate::frames::office::edit::slide::tab_label(tab))),
            _ => Tab::ALL.map(|tab| (tab, tab.label())),
        }
    }
}

/// What is open inside the editor's frame.
pub struct OfficeUi {
    pub tab: Tab,
    /// The outline pane shows.
    pub outline: bool,
    /// The question after a save, or the command search (`office_over.rs`).
    pub over: Option<super::office_over::Over>,
    /// The live editor's state (`frames/office/edit`); `None` while the file is only viewed.
    pub edit: Option<crate::frames::office::edit::EditUi>,
    /// The live word ribbon's open pop-up and link field (`frames/office/edit/word_ribbon.rs`).
    pub ribbon: crate::frames::office::edit::word_ribbon::Pops,
    /// The room the recovery banner takes above the stage (its height and top margin, as last laid out): the fit-page
    /// zoom counts it back in, so a banner that comes or goes never changes the zoom (`edit/recovery.rs`,
    /// `docs_scroll::viewport`).
    pub banner_room: f32,
    /// The save asked and not yet answered (`frames/office/edit/save.rs`).
    pub save: Option<crate::frames::office::edit::save::Sent>,
    /// An unsaved editing of the open file that this PC kept, read when the editor started (`edit/recovery.rs`).
    pub recovery: Option<super::source::RecoveryOffer>,
    /// The sheet cell editor's grid state (`frames/office/edit/sheet.rs`).
    pub grid: crate::frames::office::edit::sheet::SheetGrid,
    /// How many saves were begun on this opening of the document: the "save N" of the log's "save N landed as version V".
    pub saves: u32,
    /// The file on screen is the copy a Keep both made in a folder somebody else shared: nothing sends it.
    pub copy_only_here: bool,
    /// The other version was opened over a draft that was kept first: it is offered once this one can be edited.
    pub reopened: bool,
    /// The place on screen that the editor's helper is still to be told (`place::tell`).
    pub back: Option<super::place::Back>,
}

impl Default for OfficeUi {
    fn default() -> Self {
        OfficeUi {
            tab: Tab::Home,
            outline: true,
            over: None,
            edit: None,
            ribbon: Default::default(),
            banner_room: 0.0,
            save: None,
            recovery: None,
            grid: Default::default(),
            saves: 0,
            copy_only_here: false,
            reopened: false,
            back: None,
        }
    }
}

/// The editor's icons, for the live ribbon (`frames/office/edit`), which is outside `viewers`.
pub(crate) mod ico {
    pub use super::super::office_icons::*;
}

/// A command a control of the editor stands for. The editor takes it; until it does the press says
/// "Not built yet" ([`Ui::intent`]).
pub(crate) fn ask(command: &'static str) -> impl Fn(&mut State) + 'static {
    move |s: &mut State| {
        if let Some(ui) = super::ui(s) {
            ui.intent(Intent::Office(command));
        }
    }
}

/// How a tool of the ribbon shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tool {
    Idle,
    /// Chosen (the paragraph's alignment).
    On,
    /// Nothing to do now (Redo with nothing undone).
    Off,
}

pub(crate) enum Face {
    Glyph(&'static Icon, f32),
    Letter(&'static str, TextStyle),
}

/// A tool button (`.mk-tbtn`): 28 square, its glyph or its letter. Keys: `<key>`, `-icon` or `-letter`.
pub(crate) fn tool(key: &str, name: &'static str, face: Face, state: Tool, command: &'static str, t: &Theme) -> El {
    let ask = ask(command);
    tool_with(key, name, face, state, move |s: &mut State, _: &mut rune::Tx| ask(s), t)
}

/// [`tool`] whose press is `act`. A press leaves the keyboard where it was (the page keeps typing).
pub(crate) fn tool_with(
    key: &str,
    name: &'static str,
    face: Face,
    state: Tool,
    act: impl Fn(&mut State, &mut rune::Tx) + 'static,
    t: &Theme,
) -> El {
    if let Face::Glyph(icon, size) = face {
        let shown = match state {
            Tool::Idle => tb::ToolState::Idle,
            Tool::On => tb::ToolState::On,
            Tool::Off => tb::ToolState::Off,
        };
        let b = tb::tool_button(key, name, icon, size, shown, t);
        // A press leaves the keyboard where it was (the page keeps typing).
        return match state {
            Tool::Off => b,
            Tool::On => b.checked(true).preserve_focus_on_press(true).on_press_tx(act),
            Tool::Idle => b.preserve_focus_on_press(true).on_press_tx(act),
        };
    }
    let ink = match state {
        Tool::Idle => t.text_secondary,
        Tool::On => t.text,
        Tool::Off => t.text_quaternary,
    };
    let mut b = row()
        .key(key.to_string())
        .role("button")
        .label(name)
        .size(28.0, 28.0)
        .center()
        .radius(tokens::radius::CONTROL)
        .fill(if state == Tool::On {
            t.selection
        } else {
            Color::TRANSPARENT
        });
    b = if state == Tool::Off {
        b.disabled(true)
    } else {
        b.hover(t.hover)
            .press(t.press)
            .focusable(true)
            .preserve_focus_on_press(true)
            .on_press_tx(act)
    };
    if state == Tool::On {
        b = b.checked(true);
    }
    b.child(match face {
        Face::Glyph(..) => unreachable!("a glyph tool is ui::toolbar::tool_button"),
        Face::Letter(letter, text_style) => {
            // Underline is drawn underlined and Italic slanted, as the board's letters are.
            let key = format!("{key}-letter");
            let span = match letter {
                "U" => vec![Span::new(0, 1).underline(ink)],
                "I" => vec![Span::new(0, 1).italic()],
                _ => Vec::new(),
            };
            kit::note_text(&key, &key, letter, text_style, ink);
            rich(letter, span)
                .key(key)
                .font(text_style)
                .color(ink)
                .w(rune::text::advance(letter, text_style))
                .a11y_hidden()
        }
    })
}

/// A hairline between groups of tools (`.mk-sep`). Key: `<key>`.
pub(crate) fn hairline(key: String, t: &Theme) -> El {
    el().key(key).w(kit::HAIR).h(18.0).mx(2.0).fill(t.separator)
}

/// The raised look of a pop-up button and of the command search (`.mk-pop2`).
pub(crate) fn raised(e: El, t: &Theme) -> El {
    e.fill(t.card)
        .box_shadow(kit::drop(0.5, 1.5, Color::BLACK.alpha(0.18)))
        .box_shadow(kit::ring(kit::HAIR, t.separator))
}

/// A pop-up button of the ribbon (`.mk-pop2`): the choice, a caret. Keys: `<key>`, `-label`, `-caret`.
pub(crate) fn pop(key: &str, name: &'static str, choice: &str, w: f32, command: &'static str, t: &Theme) -> El {
    let ask = ask(command);
    pop_with(key, name, choice, w, move |s: &mut State, _: &mut rune::Tx| ask(s), t)
}

/// [`pop`] whose press is `act`.
pub(crate) fn pop_with(
    key: &str,
    name: &'static str,
    choice: &str,
    w: f32,
    act: impl Fn(&mut State, &mut rune::Tx) + 'static,
    t: &Theme,
) -> El {
    raised(
        row()
            .key(key.to_string())
            .role("combobox")
            .label(format!("{name}, {choice}"))
            .w(w)
            .h(24.0)
            .pl(9.0)
            .pr(6.0)
            .gap(scale::space::S4)
            .center_y()
            .radius(tokens::radius::MD),
        t,
    )
    .focusable(true)
    .on_press_tx(act)
    .child(style::fitted(format!("{key}-label"), choice, POP, t.text).a11y_hidden())
    .child(el().key(format!("{key}-gap")).grow(1.0))
    .child(kit::glyph(format!("{key}-caret"), &oi::CARET, 11.0, t.text_tertiary))
}

/// A small button of the ribbon's first row: the Secondary Sm button, with the shortcut's hint after its words.
/// Keys: `<key>`, `-icon`, `-label`, `-hint`.
pub(crate) fn small_button(
    key: &str,
    label: &'static str,
    icon: &'static Icon,
    hint: Option<&'static str>,
    t: &Theme,
) -> El {
    let mut b = button(
        keys(key),
        label,
        Some(icon),
        Variant::Secondary,
        Size::Sm,
        ButtonState::Enabled,
        t,
    );
    if let Some(hint) = hint {
        b = b.shortcut_hint(hint).child(
            el().key(format!("{key}-hint-box"))
                .ml(-3.0)
                .opacity(0.6)
                .child(style::fitted(format!("{key}-hint"), hint, HINT, t.text).a11y_hidden()),
        );
    }
    b
}

/// The ribbon's first row: the tabs, the command search, Share, Save.
pub(crate) fn tabs_row(ui: &Ui, unsaved: bool, t: &Theme) -> El {
    let mut r = row()
        .key("rib-tabs")
        .w_full()
        .h(32.0)
        .px(scale::space::S12)
        .gap(scale::space::S4)
        .center_y();
    for (i, (tab, word)) in Tab::row_of(ui.office.edit.as_ref().map(|e| e.kind))
        .into_iter()
        .enumerate()
    {
        // A text document's editor has nothing under Layout (nothing answers "Page layout"): no empty tab.
        if tab == Tab::Layout && ui.office.edit.as_ref().is_some_and(|e| e.kind == beebeeb_office_protocol::office::EditKind::Docx) {
            continue;
        }
        let on = ui.office.tab == tab;
        let mut cell = el()
            .key(format!("rib-tab-{i}-cell"))
            .role("tab")
            .label(word)
            .checked(on)
            .h_full()
            .px(scale::space::S10)
            .center()
            .focusable(true)
            .on_press(move |s: &mut State| {
                if let Some(ui) = super::ui(s) {
                    ui.office.tab = tab;
                }
            })
            .child(
                style::fitted(
                    format!("rib-tab-{i}"),
                    word,
                    if on { TAB_ON } else { TAB },
                    if on { t.text } else { t.text_tertiary },
                )
                .a11y_hidden(),
            );
        if on {
            // Ink, not Amber: selection in the window is neutral.
            cell = cell.child(
                el().key("rib-tab-on")
                    .pin(Some(8.0), None, Some(8.0), Some(0.0))
                    .h(2.0)
                    .corners([4.0, 4.0, 0.0, 0.0])
                    .fill(t.text),
            );
        }
        r = r.child(cell);
    }
    let find = raised(
        row()
            .key("rib-find")
            .role("button")
            .label("Search commands, styles, files")
            .shortcut_hint(crate::frames::files::key_label("K"))
            .h(24.0)
            .pl(9.0)
            .pr(6.0)
            .gap(scale::space::S6)
            .center_y()
            .radius(scale::radius::DIALOG),
        t,
    )
    .focusable(true)
    .on_press(|s: &mut State| {
        if let Some(ui) = super::ui(s) {
            ui.office_palette();
        }
    })
    .child(kit::glyph("rib-find-icon", &oi::FIND, 12.0, t.text_tertiary))
    .child(style::fitted(
        "rib-find-text",
        "Search commands, styles, files\u{2026}",
        CAP,
        t.text_tertiary,
    ))
    // `.kit-kbd`, as wide as its letters (the toolbar's own rounds up to half a point).
    .child(
        el().key("rib-find-kbd-box")
            .h(20.0)
            .px(scale::space::S6)
            .radius(tokens::radius::MD)
            .fill(t.card)
            .box_shadow(kit::ring_inset(t.separator))
            .box_shadow(kit::drop(1.0, 0.0, t.separator))
            .center()
            .child(style::fitted(
                "rib-find-kbd",
                crate::frames::files::key_label("K"),
                type_::KBD,
                t.text_tertiary,
            )),
    );
    let share = small_button("rib-btn-0", "Share", &oi::SHARE, None, t)
        .focusable(true)
        .on_press(|s: &mut State| {
            if let Some(ui) = super::ui(s) {
                ui.intent(Intent::Share);
            }
        });
    let save = small_button(
        "rib-btn-1",
        "Save",
        &oi::PADLOCK,
        Some(crate::frames::files::key_label("S")),
        t,
    );
    // Save is off, at 45 %, while there is nothing to save.
    let save = if unsaved {
        el().key("rib-save")
            .child(save.focusable(true).on_press(|s: &mut State| {
                if let Some(ui) = super::ui(s) {
                    ui.office_save();
                }
            }))
    } else {
        el().key("rib-save").opacity(0.45).child(save.disabled(true))
    };
    r.child(el().key("rib-tabs-gap").grow(1.0))
        .child(find)
        .child(share)
        .child(save)
}

/// Home's tools, in the board's order.
fn home_tools(t: &Theme) -> Vec<El> {
    let glyph = |icon: &'static Icon| Face::Glyph(icon, 15.0);
    let mut n = 0;
    let mut seps = 0;
    let mut next = |name: &'static str, face: Face, state: Tool, command: &'static str| {
        let key = format!("rt-{n}");
        n += 1;
        tool(&key, name, face, state, command, t)
    };
    let mut sep = || {
        seps += 1;
        hairline(format!("rsep-{}", seps - 1), t)
    };
    vec![
        next("Undo", glyph(&oi::UNDO), Tool::Idle, "Undo"),
        next("Redo", glyph(&oi::REDO), Tool::Off, "Redo"),
        sep(),
        pop("rp-0", "Style", "Normal text", 112.0, "Styles", t),
        pop("rp-1", "Font", "Inter", 92.0, "Fonts", t),
        pop("rp-2", "Size", "11", 48.0, "Font size", t),
        sep(),
        next("Bold", Face::Letter("B", LETTER_HEAVY), Tool::Idle, "Bold"),
        next("Italic", Face::Letter("I", LETTER), Tool::Idle, "Italic"),
        next("Underline", Face::Letter("U", LETTER), Tool::Idle, "Underline"),
        next("Strikethrough", Face::Letter("S", LETTER), Tool::Idle, "Strikethrough"),
        next("Text colour", glyph(&oi::TEXT_COLOUR), Tool::Idle, "Text colour"),
        next("Highlight", glyph(&oi::HIGHLIGHT), Tool::Idle, "Highlight"),
        sep(),
        next("Bulleted list", glyph(&oi::LIST_BULLETS), Tool::Idle, "Bulleted list"),
        next("Numbered list", glyph(&oi::LIST_NUMBERS), Tool::Idle, "Numbered list"),
        sep(),
        next("Align left", glyph(&oi::ALIGN_LEFT), Tool::On, "Align left"),
        next("Align centre", glyph(&oi::ALIGN_CENTRE), Tool::Idle, "Align centre"),
        next("Align right", glyph(&oi::ALIGN_RIGHT), Tool::Idle, "Align right"),
        next("Justify", glyph(&oi::JUSTIFY), Tool::Idle, "Justify"),
        sep(),
        next("Decrease indent", glyph(&oi::OUTDENT), Tool::Idle, "Decrease indent"),
        next("Increase indent", glyph(&oi::INDENT), Tool::Idle, "Increase indent"),
        sep(),
        next("Link", glyph(&oi::LINK), Tool::Idle, "Link"),
        next("Image", glyph(&oi::IMAGE), Tool::Idle, "Image"),
        next("Table", glyph(&oi::TABLE), Tool::Idle, "Table"),
    ]
}

/// The ribbon (the tabs' row over the open tab's tools).
pub(crate) fn ribbon(ui: &Ui, unsaved: bool, t: &Theme) -> El {
    let tools = match ui.office.tab {
        Tab::Home => home_tools(t),
        Tab::Insert => super::office_over::insert_tools(t),
        // Layout's and Review's tools are on no board frame: not drawn. Data and Formulas are a live workbook's.
        Tab::Layout | Tab::Review | Tab::Data | Tab::Formulas => Vec::new(),
    };
    ribbon_of(ui, unsaved, tools, t)
}

/// The ribbon's frame around `tools` (the live word ribbon brings its own).
pub(crate) fn ribbon_of(ui: &Ui, unsaved: bool, tools: Vec<El>, t: &Theme) -> El {
    col()
        .key("rib")
        .role("toolbar")
        .label("Editor")
        .w_full()
        .fill(t.surface)
        .border_sides([0.0, 0.0, kit::HAIR, 0.0], t.separator)
        .border_layout()
        .child(tabs_row(ui, unsaved, t))
        .child(
            row()
                .key("rib-tools")
                .w_full()
                .h(38.0)
                .px(scale::space::S8)
                .gap(scale::space::S2)
                .center_y()
                .fill(t.card)
                .border_sides([kit::HAIR, 0.0, 0.0, 0.0], t.separator)
                .border_layout()
                .clip_rounded(0.0)
                .children(tools),
        )
        // A kept editing, or what a stopped editor says (`edit/recovery.rs`): under the tools of every live ribbon.
        .children(crate::frames::office::edit::recovery::row_of(ui, t))
}

/// The outline pane: the document's headings, the one the caret is in marked.
fn outline(doc: &WordDoc, t: &Theme) -> El {
    let close = tool(
        "ol-close",
        "Hide the outline",
        Face::Glyph(&oi::CLOSE_PANE, 13.0),
        Tool::Idle,
        // Not hidden here: its way back (Show outline, in Layout) is not built, and a pane that
        // cannot be shown again is not taken away.
        "Hide the outline",
        t,
    );
    let mut pane = col()
        .key("ol")
        .role("navigation")
        .label("Outline")
        .w(210.0)
        .h_full()
        .py(scale::space::S12)
        .px(scale::space::S8)
        .gap(scale::space::S4)
        .fill(t.surface)
        .border_sides([0.0, kit::HAIR, 0.0, 0.0], t.separator)
        .border_layout()
        .clip_rounded(0.0)
        .child(
            row()
                .key("ol-head")
                .w_full()
                .px(scale::space::S8)
                .pb(4.0)
                .center_y()
                .child(kit::label("ol-title", "OUTLINE", PANE_LABEL, t.text_tertiary))
                .child(el().key("ol-head-gap").grow(1.0))
                .child(close),
        );
    for (i, heading) in doc.outline.iter().enumerate() {
        let here = i == doc.at;
        let (text_style, ink, indent) = match (i, here) {
            (0, _) => (OUTLINE_TOP, t.text_secondary, 8.0),
            (_, true) => (OUTLINE, t.text, 20.0),
            (_, false) => (OUTLINE, t.text_secondary, 20.0),
        };
        pane = pane.child(
            row()
                .key(format!("ol-{i}-row"))
                .role("link")
                .label(heading.clone())
                .w_full()
                .h(23.0)
                .pl(indent)
                .center_y()
                .radius(tokens::radius::MD)
                .fill(if here { t.selection } else { Color::TRANSPARENT })
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .on_press(ask("Go to a heading"))
                .child(
                    kit::label(format!("ol-{i}"), heading.clone(), text_style, ink)
                        .truncate()
                        .a11y_hidden(),
                ),
        );
    }
    pane
}

/// The page on its stage, and the selection's tools over it.
fn stage(doc: &WordDoc, t: &Theme) -> El {
    let mut page = col()
        .key("page")
        .role("document")
        .label("Page 1")
        .w(520.0)
        .min_h(700.0)
        .px(48.0)
        .py(44.0)
        .gap(scale::space::S10)
        .radius(2.0)
        .fill(Color::WHITE)
        .box_shadow(kit::drop(4.0, 18.0, Color::BLACK.alpha(0.16)))
        .child(kit::label("pg-0", doc.title.clone(), DOC_TITLE, ink()).w_full())
        .child(
            el().key("pg-1-box")
                .w_full()
                .opacity(0.6)
                .child(kit::label("pg-1", doc.byline.clone(), DOC_BYLINE, ink()).w_full()),
        );
    for (i, section) in doc.sections.iter().enumerate() {
        let key = format!("pg-{}", 3 + 2 * i);
        let selected: Vec<Span> = doc
            .selection
            .iter()
            .filter(|sel| sel.section == i)
            .map(|sel| Span::new(sel.range.start, sel.range.end).bg(Color::BLACK.alpha(0.14), 0.0))
            .collect();
        kit::note_text(&key, &key, &section.text, DOC_BODY, ink());
        page = page
            .child(
                el().key(format!("pg-{}-box", 2 + 2 * i)).w_full().pt(8.0).child(
                    kit::label(format!("pg-{}", 2 + 2 * i), section.heading.clone(), DOC_HEADING, ink())
                        .role("heading")
                        .level(2)
                        .w_full(),
                ),
            )
            .child(
                rich(&section.text, selected)
                    .key(key)
                    .font(DOC_BODY)
                    .color(ink())
                    .wrap()
                    .w_full(),
            );
        if let Some(rows) = &section.table {
            page = page.child(super::office_over::table(rows, 424.0, ink()));
        }
    }
    let mut stage = row()
        .key("stage")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .pt(24.0)
        .justify_center()
        .items_start()
        .fill(style::stage(t))
        .clip_rounded(0.0)
        .child(page);
    if let Some(selection) = &doc.selection {
        let letter = |key: &str, name: &'static str, letter: &'static str, text_style| {
            tool(key, name, Face::Letter(letter, text_style), Tool::Idle, name, t)
        };
        // 520 wide, centred: the page's left edge on the stage.
        stage = stage.child(
            row()
                .key("float-at")
                .pin(Some(0.0), Some(24.0), Some(0.0), None)
                .h(0.0)
                .justify_center()
                .child(
                    el().key("float-page").w(520.0).h(0.0).child(
                        row()
                            .key("float")
                            .role("toolbar")
                            .label("Selection")
                            .absolute(selection.tools_at.0, selection.tools_at.1)
                            .h(34.0)
                            .px(scale::space::S4)
                            .gap(scale::space::S2)
                            .center_y()
                            .radius(tokens::radius::LG)
                            .fill(t.card.alpha(if t.dark { 0.68 } else { 0.72 }))
                            .border(kit::HAIR, t.separator)
                            .border_layout()
                            .backdrop_blur(22.0)
                            .box_shadow(kit::drop(6.0, 22.0, Color::BLACK.alpha(0.10)))
                            .child(letter("ft-0", "Bold", "B", LETTER_HEAVY))
                            .child(letter("ft-1", "Italic", "I", LETTER))
                            .child(letter("ft-2", "Underline", "U", LETTER))
                            .child(tool(
                                "ft-3",
                                "Text colour",
                                Face::Glyph(&oi::TEXT_COLOUR, 15.0),
                                Tool::Idle,
                                "Text colour",
                                t,
                            ))
                            .child(tool(
                                "ft-4",
                                "Insert link",
                                Face::Glyph(&oi::LINK, 15.0),
                                Tool::Idle,
                                "Link",
                                t,
                            )),
                    ),
                ),
        );
    }
    stage
}

/// How the document is kept, as the status line and Save show it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keeping {
    Saved,
    Unsaved,
    /// A save is on its way: the status stays on the old version until it lands (DW-1553).
    Saving,
    /// The last save is kept on this PC only: it uploads when Beebeeb can be reached.
    Queued,
    /// The last save is kept on this PC and uploading now (online).
    Uploading,
    /// The last save is kept on this PC only, and nothing sends it.
    OnlyHere,
    /// The last save is a new file in Files: the one that is open can not be changed any more.
    InFiles,
    /// The last save found a newer version; the question is open (DW-1554).
    Conflict,
    /// The editor did not start: the file is shown by nothing here (DW-1556).
    NoEditor,
}

/// 11.5px/500 on 17px: a state's words at the start of the status line.
const STATUS_STATE: TextStyle = type_::STATUS_STRONG;
/// The board's words in the status line of DW-1556.
pub const PREPARING: &str = concat!("Preparing the editor on ", beebeeb_engine::device_word!(), "\u{2026}");
pub const OLDER_FORMAT: &str = "An older Word file (.doc). It opens and saves in the same format.";

/// The status line: what the document is, how it is kept, the zoom, About. Its parts are keyed
/// `st-<N>` in order. With no `doc` and a live Word document as the file's body, it says that document's
/// page, words and language and its version (the editor's `chrome` calls it so); the saved time comes with
/// [`status_live`], which has the window's [`Ui`].
pub(crate) fn status(file: &OpenFile, doc: Option<&WordDoc>, keeping: Keeping, t: &Theme) -> El {
    status_at(file, doc, keeping, None, t)
}

/// [`status`] of a live document, with the time of the last save this session made.
#[allow(dead_code)]
pub(crate) fn status_live(ui: &Ui, keeping: Keeping, t: &Theme) -> El {
    status_at(&ui.file, None, keeping, ui.saved_at.as_deref(), t)
}

fn status_at(file: &OpenFile, doc: Option<&WordDoc>, keeping: Keeping, saved_at: Option<&str>, t: &Theme) -> El {
    // A live document the editor holds: its numbers, never "Preparing".
    let live = match (&file.body, doc, keeping) {
        (
            super::source::Body::Doc(d),
            None,
            Keeping::Saved | Keeping::Queued | Keeping::Uploading | Keeping::OnlyHere | Keeping::InFiles | Keeping::Unsaved | Keeping::Saving | Keeping::Conflict,
        ) => Some(d),
        _ => None,
    };
    let plain = |key: String, words: &str| style::fitted(key, words, type_::STATUS, t.text_tertiary);
    let sep = |key: &str| el().key(key.to_string()).w(kit::HAIR).h(18.0).mx(2.0).fill(t.separator);
    let mut n = 0;
    let mut next = || {
        n += 1;
        format!("st-{}", n - 1)
    };
    let mut bar: Vec<El> = Vec::new();
    let counts = |bar: &mut Vec<El>, next: &mut dyn FnMut() -> String, pages: String, words: String, language: &str| {
        let what = format!("{pages}, {words}, {language}");
        bar.push(plain(next(), &pages));
        bar.push(plain(next(), "\u{00B7}"));
        bar.push(plain(next(), &words));
        bar.push(plain(next(), "\u{00B7}"));
        bar.push(plain(next(), language));
        what
    };
    let what = match (doc, live) {
        (Some(doc), _) => counts(
            &mut bar,
            &mut next,
            format!("Page 1 of {}", doc.pages.max(1)),
            format!("{} words", thousands(doc.words)),
            &doc.language,
        ),
        (None, Some(d)) => counts(
            &mut bar,
            &mut next,
            format!("Page {} of {}", d.page, d.view.pages.max(1)),
            format!("{} words", thousands(d.view.words)),
            &d.language,
        ),
        (None, None) => {
            bar.push(el().key("status-dot").size(7.0, 7.0).radius(3.5).fill(style::warn(t)));
            bar.push(kit::label("status-text", PREPARING, STATUS_STATE, t.text_secondary));
            PREPARING.to_string()
        }
    };
    // The time of the save, when it is known: a figure, so mono.
    let stamp = match (doc, live) {
        (Some(doc), _) => Some(doc.saved_at.as_str()),
        (None, Some(_)) => saved_at,
        (None, None) => None,
    };
    let kept = match (keeping, stamp) {
        (Keeping::Saved, Some(at)) => format!("saved as version {} \u{00B7} {at}", file.version),
        (Keeping::Saved, None) if live.is_some() => format!("saved as version {}", file.version),
        (Keeping::Unsaved, _) => "unsaved changes".to_string(),
        (Keeping::Saving, _) => "saving\u{2026}".to_string(),
        (Keeping::Queued, _) => crate::frames::office::edit::save::QUEUED_STATUS.to_string(),
        (Keeping::Uploading, _) => crate::frames::office::edit::save::UPLOADING_TOAST.to_string(),
        (Keeping::OnlyHere, _) => crate::frames::office::edit::save::ONLY_HERE_TOAST.to_string(),
        (Keeping::InFiles, _) => crate::frames::office::edit::save::IN_FILES_STATUS.to_string(),
        (Keeping::Conflict, _) => "not saved \u{00B7} conflict".to_string(),
        (Keeping::NoEditor, _) | (Keeping::Saved, None) => "read-only for now".to_string(),
    };
    let enc = next();
    let dot = next();
    let kept_key = next();
    let kept_el = match (keeping, stamp) {
        (Keeping::Saved, Some(at)) => {
            let from = kept.len() - at.len();
            kit::note_text(&kept_key, &kept_key, &kept, type_::STATUS, t.text_tertiary);
            rich(&kept, vec![Span::new(from, kept.len()).mono()])
                .key(kept_key)
                .font(type_::STATUS)
                .color(t.text_tertiary)
                .w(rune::text::advance(&kept[..from], type_::STATUS) + rune::text::advance(at, STATUS_MONO))
        }
        _ => plain(kept_key, &kept),
    };
    let zoom = next();
    let about = next();
    let per_cent = live.map_or(100, |d| d.view.zoom);
    // The zoom's two steps move the live document's stage; the board's own (no engine) have no press.
    let step = |key: String, icon: &'static Icon, name: &'static str, act: Option<fn(&mut DocBody)>| {
        let g = kit::glyph(key.clone(), icon, 12.0, t.text_tertiary);
        match act {
            Some(act) => row()
                .key(format!("{key}-btn"))
                .role("button")
                .label(name)
                .size(18.0, 18.0)
                .center()
                .radius(5.0)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_press_tx(crate::frames::office::docs::scroll::with_doc_tx(act))
                .child(g),
            None => g,
        }
    };
    let (less, more) = if live.is_some() {
        (
            Some(DocBody::zoom_out as fn(&mut DocBody)),
            Some(DocBody::zoom_in as fn(&mut DocBody)),
        )
    } else {
        (None, None)
    };
    bar.push(el().key("st-gap").grow(1.0));
    bar.push(
        row()
            .key(format!("{enc}-box"))
            .gap(scale::space::S4)
            .center_y()
            .child(kit::glyph(format!("{enc}-icon"), &oi::PADLOCK, 11.0, t.accent_deep))
            .child(style::fitted(enc, "Encrypted", STATUS_ENC, t.accent_deep)),
    );
    bar.push(plain(dot, "\u{00B7}"));
    bar.push(kept_el);
    bar.push(sep("st-sep-0"));
    bar.push(
        row()
            .key(zoom.clone())
            .role("group")
            .label(format!("Zoom, {per_cent} per cent"))
            .gap(scale::space::S4)
            .center_y()
            .child(step(format!("{zoom}-less"), &oi::LESS, "Zoom out", less))
            .child(style::fitted(
                format!("{zoom}-zoom"),
                &format!("{per_cent}%"),
                STATUS_MONO,
                t.text_tertiary,
            ))
            .child(step(format!("{zoom}-more"), &oi::MORE, "Zoom in", more)),
    );
    bar.push(sep("st-sep-1"));
    bar.push(
        el().key(format!("{about}-box"))
            .role("link")
            .label("About this editor")
            .focusable(true)
            .on_press(|s: &mut State| {
                if let Some(ui) = super::ui(s) {
                    ui.office_about();
                }
            })
            .child({
                kit::note_text(&about, &about, "About", type_::STATUS, t.text_tertiary);
                rich("About", vec![Span::new(0, 5).underline(t.text_tertiary)])
                    .key(about)
                    .font(type_::STATUS)
                    .color(t.text_tertiary)
                    .w(rune::text::advance("About", type_::STATUS))
            }),
    );
    status_bar::frame(bar, t).label(format!("{what}. Encrypted, {kept}"))
}

/// `1284` as "1,284".
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The window's toolbar with the document's path where a folder's title is (`ui::toolbar::bar`).
pub(crate) fn toolbar(_s: &State, ui: &Ui, unsaved: bool, t: &Theme) -> El {
    let file = &ui.file;
    let mut crumbs = row()
        .key("crumbs")
        .role("navigation")
        .label("Path")
        .center_y()
        .gap(scale::space::S4)
        .min_w(0.0);
    for (i, folder) in file.path.iter().enumerate() {
        crumbs = crumbs
            .child(kit::label(
                format!("crumb-{i}"),
                folder.clone(),
                style::CRUMB,
                t.text_tertiary,
            ))
            .child(kit::glyph(
                format!("crumb-sep-{i}"),
                &icons::CHEVRON_RIGHT,
                12.0,
                t.text_tertiary,
            ));
    }
    let name = kit::label(
        if unsaved { "crumb-name" } else { "crumb-here" },
        file.name.clone(),
        style::CRUMB_NAME,
        t.text_tertiary,
    )
    .truncate()
    .min_w(0.0);
    crumbs = crumbs.child(if unsaved {
        // The dot after the name: changes no version holds yet.
        kit::note_text(
            "crumb-here",
            "crumb-here-row",
            &file.name,
            style::CRUMB_NAME,
            t.text_tertiary,
        );
        row()
            .key("crumb-here-row")
            .gap(scale::space::S6)
            .center_y()
            .min_w(0.0)
            .child(name)
            .child(
                el().key("crumb-dot")
                    .role("img")
                    .label("Unsaved changes")
                    .size(7.0, 7.0)
                    .radius(3.5)
                    .fill(t.text),
            )
    } else {
        name
    });
    let title = col()
        .key("folder-info")
        .role("group")
        .label(format!("{}, {}", file.name, file.facts))
        .px(scale::space::S4)
        .min_w(0.0)
        .child(crumbs)
        .child(kit::label(
            "item-count",
            file.facts.clone(),
            type_::TITLE_SUB,
            t.text_tertiary,
        ));
    const SEARCH_PLACEHOLDER: &str = "Search names";
    // An open document has no list to search: the field is drawn off, and its keys stay for the bar.
    let search = tb::search_box(
        "search-input",
        SEARCH_PLACEHOLDER,
        row()
            .key("search-input")
            .a11y_hidden()
            .grow(1.0)
            .center_y()
            .child(rune::text(SEARCH_PLACEHOLDER).font(type_::SEARCH).color(t.text_tertiary)),
        t,
    )
    .opacity(0.5);
    let bar = tb::bar(
        Bar {
            name: file.name.clone(),
            back: (true, press(|s, _| super::close(s))),
            forward: (false, None),
            title,
            slot: None,
            slot_sep: false,
            // A document has one layout and nothing to sort: drawn dimmed, never left out.
            view: View::NotHere,
            on_view: None,
            sort: Sort::NotHere,
            on_sort: None,
            details: if ui.show_details {
                Details::Open
            } else {
                Details::Closed
            },
            on_details: press(|s, _| {
                if let Some(ui) = super::ui(s) {
                    ui.toggle_details();
                }
            }),
            inert: false,
            gate_closed: false,
            // The file's folder, this file selected (the board's folder button, DW-1563).
            on_explorer: Box::new(|s, _| {
                let Some((id, name)) = super::ui(s).map(|ui| (ui.file.id.clone(), ui.file.name.clone())) else {
                    return;
                };
                let answer = super::super::show_in_folder::show(s, &id, &name);
                if let Some(ui) = super::ui(s) {
                    ui.toast = answer.err().map(str::to_string);
                }
            }),
            new: New::Idle,
            on_new: press(|s, _| {
                if let Some(ui) = super::ui(s) {
                    ui.intent(Intent::NewMenu);
                }
            }),
            search,
            trailing_inset: 12.0,
        },
        t,
    );
    match guard_notice(ui, t) {
        Some(notice) => col().key("toolbar-notice").w_full().child(bar).child(notice),
        None => bar,
    }
}

/// The button of the guard's notice: the app the system opens the type with, by name, when the system says one.
pub(crate) fn open_in_words(app: Option<&str>) -> String {
    match app {
        Some(app) => format!("Open in {app}"),
        None => super::refusal_text::OPEN_ELSEWHERE.to_string(),
    }
}

/// The editor's guard refused the open file (`EditGuarded`): it is open read-only here. The banner under the toolbar
/// says, per part, what editing here would drop (`DroppedPart::notice`), with "Open in <app>" through the viewer's
/// "Open in another app…" (`Intent::OpenInAnotherApp`). `None`: not guarded.
pub(crate) fn guard_notice(ui: &Ui, t: &Theme) -> Option<El> {
    use crate::ui::banner::{self, Banner, Run, Tone};
    let guarded = ui.source.edit_guarded(&ui.file.id);
    if guarded.is_empty() {
        return None;
    }
    let words = guarded.iter().map(|part| part.notice()).collect::<Vec<_>>().join(" ");
    let action = open_in_words(ui.source.default_app(&ui.file.id).as_deref());
    let runs = [Run::Words(words)];
    let open: banner::Handler = |s, _| {
        if let Some(ui) = super::ui(s) {
            ui.intent(Intent::OpenInAnotherApp);
        }
    };
    Some(banner::banner(
        &Banner {
            tone: Tone::Neutral,
            icon: &super::icons::INFO,
            runs: &runs,
            action: Some((&action, open)),
            dismiss: None,
        },
        t,
    ))
}

/// The window with the editor's frame: a text document (`doc`), or what is shown when the editor
/// did not start (`None`, DW-1556).
pub fn window(s: &State, cx: &mut Cx<State>, ui: &Ui, doc: Option<&WordDoc>) -> El {
    let t = tokens::theme(crate::theme::dark(cx));
    let keeping = match (doc, &ui.office.over) {
        (None, _) => Keeping::NoEditor,
        (Some(_), Some(super::office_over::Over::Conflict(_))) => Keeping::Conflict,
        (Some(_), _) if ui.office.edit.as_ref().is_some_and(|edit| edit.saving) => Keeping::Saving,
        (Some(doc), _) if doc.kept == Kept::Unsaved => Keeping::Unsaved,
        (Some(_), _)
            if ui
                .office
                .edit
                .as_ref()
                .is_some_and(|edit| edit.queued == Some(ui.file.version)) =>
        {
            if ui.office.edit.as_ref().is_some_and(|edit| edit.only_here) {
                Keeping::OnlyHere
            } else if ui.office.edit.as_ref().is_some_and(|edit| edit.uploading) {
                Keeping::Uploading
            } else {
                Keeping::Queued
            }
        }
        (Some(_), _) => Keeping::Saved,
    };
    // Save is off while it saves; the dot stays (what is typed meanwhile is still unsaved).
    let unsaved = matches!(keeping, Keeping::Unsaved | Keeping::Conflict);
    let dot = unsaved || keeping == Keeping::Saving;
    let mut body = row().key("viewer-row").grow(1.0).min_h(0.0).w_full();
    body = match doc {
        Some(doc) => {
            if ui.office.outline {
                body = body.child(outline(doc, &t));
            }
            body.child(stage(doc, &t))
        }
        None => body.child(super::office_over::no_editor(&t)),
    };
    if ui.show_details {
        body = body.child(super::details::panel(&ui.file, ui.knows_offline(), &t));
    }
    let mut main = col()
        .key("content-area")
        .role("main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .child(toolbar(s, ui, dot, &t));
    if doc.is_some_and(|doc| doc.older) {
        main = main.child(super::text::banner_el(&super::icons::INFO, OLDER_FORMAT, None, &t));
    }
    let ribbon = ribbon(ui, unsaved, &t);
    main = main
        .child(match doc {
            Some(_) => ribbon,
            // No editor: its controls are drawn at 45 % and take no press and no key.
            None => el().key("rib-dim").w_full().opacity(0.45).inert().child(ribbon),
        })
        .child(body)
        .child(status(&ui.file, doc, keeping, &t));
    let mut under = el().key("under-caption").grow(1.0).min_h(0.0).w_full().child(
        row()
            .key("body")
            .w_full()
            .h_full()
            .child(sidebar::sidebar(s, &t))
            .child(main),
    );
    if let Some(over) = super::office_over::over(ui, cx, &t) {
        under = under.child(over);
    }
    // Over the question too: "not saved" is said where it is read.
    if let Some(words) = &ui.toast {
        under = under.child(super::dialogs::toast(words, &t));
    }
    col()
        .key("window")
        .role("window")
        .label(s.identity.main_window_title())
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(caption::caption_bar(s.identity.main_window_title(), &t, cx))
        .child(under)
}

/// The board's sample documents, for the fixture source.
pub use super::office_board as board;
