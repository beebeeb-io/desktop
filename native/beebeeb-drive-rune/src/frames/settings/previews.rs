//! Thumbnails and previews (DW-0744): how photos preview, the size and format of the stored
//! previews, and what that costs. Over it: the confirm of a new size or format with its cost
//! (DW-0744b), and the compare view (DW-0745), a large dialog that hangs from the caption.
//!
//! Nothing changes until Apply: a segment (or Done in the compare view) only DRAFTS a choice
//! (`PreviewsUi::draft`); the pane keeps drawing the stored one until the source has it.
//!
//! The compare view is the one of first-run setup (DW-0209, `frames::signin::setup`), whose
//! drawing is private to that group: the photo, the options and the PNG decoder are repeated
//! here with this pane's keys. One shared component is the follow-up.

use crate::frames::signin::setup::source::{Sample, BUNDLED_SAMPLE_PNG};
use crate::theme::icons_settings as ic;
use crate::theme::scale::space as sp;
use crate::theme::tokens::radius as rad;
use crate::theme::tokens::{type_, Theme};
use crate::ui::button as ui_button;
use crate::ui::kit;
use crate::ui::menu::{self, Entry};
use crate::ui::settings_dialog::{self as dialogs, Weight};
use crate::ui::settings_grid::{
    self as grid, buttons_under, empty_card, group, page, row as grid_row, skeleton, summary_with_symbol, Back, End,
    Header, Row, SkelGroup, Summary,
};
use crate::ui::settings_meter as meters;
use crate::ui::settings_notice as notices;
use crate::ui::settings_shell::{self as shell, PANE_TITLE, SUB};
use crate::ui::setup::{self, SegInk, SegSize};
use crate::ui::view_state::try_again;
use crate::State;
use rune::{col, el, row, Align, Color, El, KeyEvent, Pixels, Side, TextStyle, Tx};

pub use crate::frames::signin::setup::source::{PreviewFormat, PreviewSize};
pub use crate::frames::signin::setup::{Compare, CompareMode};

use super::drive::{Control, Kept};
use super::{Dialog, Intent, SettingsUi};

/// The compare view at 1440 (`A-previews-compare-1440`): 900 x 640, hanging from the caption. In a smaller window it
/// keeps 80 free on each side and 48 under it (`A-previews-compare-960`: 800 x 554).
pub const SHEET: (f32, f32) = (900.0, 640.0);
/// Free space on each side of the compare view, and under it.
const SHEET_SIDE: f32 = 80.0;
const SHEET_BELOW: f32 = 48.0;
/// The photo in the compare view: 16:10, as large as the stage leaves room for.
pub const PHOTO_RATIO: f32 = 1.6;
/// One arrow key moves the wipe line this much of the photo's width.
pub const WIPE_STEP: f32 = 0.05;
/// What the pane says once new previews are being made.
pub const REBUILDING: &str = "Making new previews in the background";

/// What stands where a weight would, for a size and format not measured yet.
pub const NOT_MEASURED: &str = "not measured yet";

/// 11px/500 mono: what a choice weighs, in the compare view (`.t-cap.font-mono`).
const CAP_MONO: TextStyle = type_::KBD;

/// What Thumbnails and previews shows. Every figure is the engine's, as words.
#[derive(Clone, PartialEq, Debug)]
pub struct Previews {
    /// Photo previews are made at all.
    pub on: bool,
    /// The stored choice.
    pub size: PreviewSize,
    pub format: PreviewFormat,
    /// How many photos have previews: "2,431".
    pub photos: String,
    /// The sample's original: "30.9 MB".
    pub original: String,
    /// What a preview of the sample weighs at a size and format, where it has been measured.
    pub weights: Vec<(PreviewSize, PreviewFormat, String)>,
    /// How many of the account's photos the average was measured on.
    pub measured_on: u32,
    /// What it uses of the account's storage: all of it, then previews, fallback previews
    /// and grid thumbnails. A row with no figure (`None`) is not drawn.
    pub total: String,
    pub uses: [Option<String>; 3],
    /// On this PC: what is kept, the limit, and whether every photo fits under it. `None`:
    /// nothing is kept on this PC, and the list is not drawn.
    pub on_pc: Option<OnPc>,
    /// A sentence the Format caption adds (what this PC makes); `None`: the board's caption.
    pub format_note: Option<&'static str>,
    /// "Made automatically" lists the fallback preview made with HEIC, and says why. `false`:
    /// neither is drawn (no app makes one).
    pub fallback: bool,
    /// What the pane says by itself while it holds (previews being made, or why that stopped).
    pub notice: Option<&'static str>,
    /// The person's own photo to compare, measured on this PC. `None`: the picture that ships
    /// inside the app.
    pub sample: Option<Sample>,
}

/// "Make missing thumbnails" (drive-complete-RS-d): what the run says, in words the pane draws as they are.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ThumbRepairView {
    /// A run is going: the row offers Stop.
    pub running: bool,
    /// Files handled, of `total`, and how many got thumbnails.
    pub done: u32,
    pub total: u32,
    pub made: u32,
    /// Why the last run ended early, or that it was stopped. `None`: it did not.
    pub note: Option<&'static str>,
    /// A run ended in this app's life (the line under the row says what it came to).
    pub ran: bool,
}

impl ThumbRepairView {
    /// The line under the row.
    pub fn words(&self) -> String {
        if self.running {
            if self.total == 0 {
                return "Looking for photos without thumbnails".into();
            }
            return format!("Making thumbnails: {} of {}", self.done, self.total);
        }
        if let Some(note) = self.note {
            return format!("{} Made {} of {}", note.trim_end_matches('.'), self.made, self.total);
        }
        if self.ran {
            return match self.made {
                0 if self.total == 0 => "Every photo has a thumbnail".into(),
                1 => "Made 1 missing thumbnail".into(),
                n => format!("Made {n} missing thumbnails"),
            };
        }
        "For photos uploaded without one, for example from the web".into()
    }
}

/// What is kept on this PC, against its limit.
#[derive(Clone, PartialEq, Debug)]
pub struct OnPc {
    pub kept: String,
    pub limit: String,
    pub all_fit: bool,
}

impl Previews {
    pub fn weight(&self, size: PreviewSize, format: PreviewFormat) -> Option<String> {
        self.weights
            .iter()
            .find(|(s, f, _)| *s == size && *f == format)
            .map(|(_, _, w)| w.clone())
    }
}

/// "4K HEIC".
pub fn name(size: PreviewSize, format: PreviewFormat) -> String {
    format!("{} {}", size.label(), format.label())
}

/// What the source answers for this pane.
#[derive(Clone, PartialEq, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum PhotoPreviews {
    /// Nothing answers yet (the default of `DriveSettings::photo_previews`): no value is drawn.
    Unavailable,
    /// The source is reading: the pane draws a loading state, never a value.
    Loading,
    /// The read failed: the pane says why (a fixed sentence) and offers Try again.
    Failed(&'static str),
    /// The vault is not this account's (locked, or signed out): the pane says why and what to do, never a
    /// loading state that does not end. The sentence says both.
    NotBound(&'static str),
    Ready(Previews),
}

/// What is open or drafted inside Thumbnails and previews.
pub struct PreviewsUi {
    /// A size and format chosen and not applied yet (DW-0744b asks; DW-0745 chooses).
    pub draft: Option<(PreviewSize, PreviewFormat)>,
    /// How the open compare view shows the two pictures (DW-0745).
    pub compare: Compare,
    original: Pixels,
    preview: Pixels,
    /// The sample the two pictures were decoded from (`None`: the bundled one). Shared: compared
    /// without reading its bytes.
    shown: std::sync::Mutex<Option<Sample>>,
}

impl PreviewsUi {
    /// The two pictures of `sample` (the bundled ones for `None`), decoded only when it changed.
    fn show(&self, sample: Option<&Sample>) {
        let mut shown = self.shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if shown.as_ref() == sample {
            return;
        }
        let bundled = bundled_decoded;
        for (pixels, png) in [
            (&self.original, sample.map(|s| &s.original_png)),
            (&self.preview, sample.map(|s| &s.preview_png)),
        ] {
            match png.and_then(|png| decode_rgba(png)) {
                Some((w, h, rgba)) => pixels.set(w, h, rgba),
                None => {
                    if let Some((w, h, rgba)) = bundled() {
                        pixels.set(w, h, rgba);
                    }
                }
            }
        }
        *shown = sample.cloned();
    }
}

impl Default for PreviewsUi {
    fn default() -> Self {
        Self {
            draft: None,
            compare: fresh_compare(),
            // The sample that ships inside the app; the engine lane hands over the person's own.
            original: bundled_sample(),
            preview: bundled_sample(),
            shown: std::sync::Mutex::new(None),
        }
    }
}

/// The bundled sample as pixels of the caller's own. The PNG is decoded once per process (every window state
/// holds two of these, and a decode is the slowest step of building one); each call copies the decoded bytes.
fn bundled_sample() -> Pixels {
    let pixels = Pixels::new();
    if let Some((width, height, rgba)) = bundled_decoded() {
        pixels.set(width, height, rgba);
    }
    pixels
}

/// The bundled sample, decoded once per process; each call copies the decoded bytes.
fn bundled_decoded() -> Option<(u32, u32, Vec<u8>)> {
    static DECODED: std::sync::OnceLock<Option<(u32, u32, Vec<u8>)>> = std::sync::OnceLock::new();
    DECODED.get_or_init(|| decode_rgba(BUNDLED_SAMPLE_PNG)).clone()
}

fn fresh_compare() -> Compare {
    Compare {
        mode: CompareMode::Wipe,
        wipe: 0.5,
        original_showing: false,
    }
}

/// Decode a PNG into RGBA bytes Rune draws (width, height, bytes). `None`: a file that does not decode draws
/// nothing.
fn decode_rgba(png_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png_bytes)).read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => bytes.to_vec(),
        (png::ColorType::Rgb, png::BitDepth::Eight) => bytes
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        _ => return None,
    };
    Some((info.width, info.height, rgba))
}

impl SettingsUi {
    fn stored_previews(&self) -> Option<(PreviewSize, PreviewFormat)> {
        match self.drive.photo_previews() {
            PhotoPreviews::Ready(p) => Some((p.size, p.format)),
            _ => None,
        }
    }

    /// The choice in hand: the draft, or what is stored.
    pub fn previews_choice(&self) -> Option<(PreviewSize, PreviewFormat)> {
        self.previews.draft.or(self.stored_previews())
    }

    /// A choice from the Preview size or Format menu: draft this size or format. The page then offers Apply, which
    /// asks with the cost (DW-0744b). The stored choice drafts nothing.
    pub fn choose_previews(&mut self, size: Option<PreviewSize>, format: Option<PreviewFormat>) {
        let Some(stored) = self.stored_previews() else {
            return;
        };
        self.toast = None;
        let want = (size.unwrap_or(stored.0), format.unwrap_or(stored.1));
        if want == stored {
            self.previews.draft = None;
            return;
        }
        self.previews.draft = Some(want);
    }

    /// "Apply to 2,431 photos…" under the card: ask, with what it costs (DW-0744b).
    pub fn ask_apply(&mut self) {
        if self.previews.draft.is_some() {
            self.pages.previews.menu = None;
            self.dialog = Some(Dialog::ApplyPreviews);
        }
    }

    /// The Preview size or Format row: its menu opens on the choice in hand.
    pub fn open_previews_menu(&mut self, field: Field) {
        let Some(now) = self.previews_choice() else {
            return;
        };
        let at = match field {
            Field::Size => PreviewSize::ALL.iter().position(|s| *s == now.0),
            Field::Format => PreviewFormat::ALL.iter().position(|f| *f == now.1),
        };
        self.dialog = None;
        self.pages.previews.menu = Some((field, at.unwrap_or(0)));
    }

    /// Take entry `index` of the open menu, and close it.
    pub fn pick_previews_menu(&mut self, index: usize) {
        let Some((field, _)) = self.pages.previews.menu.take() else {
            return;
        };
        match field {
            Field::Size => {
                if let Some(size) = PreviewSize::ALL.get(index) {
                    self.choose_previews(Some(*size), None);
                }
            }
            Field::Format => {
                if let Some(format) = PreviewFormat::ALL.get(index) {
                    self.choose_previews(None, Some(*format));
                }
            }
        }
    }

    /// "Compare" (DW-0745): the view opens on the stored choice, wiping.
    pub fn open_compare(&mut self) {
        if self.stored_previews().is_none() {
            return;
        }
        self.toast = None;
        self.previews.draft = None;
        self.previews.compare = fresh_compare();
        self.dialog = Some(Dialog::Compare);
    }

    /// A size or a format in the compare view: the choice in hand, nothing stored.
    pub fn pick_in_compare(&mut self, size: Option<PreviewSize>, format: Option<PreviewFormat>) {
        if let Some(now) = self.previews_choice() {
            self.previews.draft = Some((size.unwrap_or(now.0), format.unwrap_or(now.1)));
        }
    }

    /// Done or Esc in the compare view: back, with the choice set. A choice that differs from the stored one stays
    /// drafted: the page offers Apply, which confirms it with its cost (DW-0744b).
    pub fn close_compare(&mut self) {
        if self.dialog != Some(Dialog::Compare) {
            return;
        }
        self.dialog = None;
        if self.previews.draft == self.stored_previews() {
            self.previews.draft = None;
        }
    }

    /// "Apply to 2,431 photos": the source makes the new previews in the background.
    pub fn apply_previews(&mut self) {
        if let Some((size, format)) = self.previews.draft.take() {
            self.drive.apply_previews(size, format);
            self.toast = Some(REBUILDING);
        }
        self.dialog = None;
    }

    /// Cancel under the card: the stored choice stays.
    pub fn cancel_previews(&mut self) {
        self.previews.draft = None;
        self.dialog = None;
    }

    /// Cancel in the question, or Esc: back to the page, the choice still drafted.
    pub fn dismiss_apply(&mut self) {
        if self.dialog == Some(Dialog::ApplyPreviews) {
            self.dialog = None;
        }
    }

    pub fn set_compare_mode(&mut self, mode: CompareMode) {
        self.previews.compare.mode = mode;
        self.previews.compare.original_showing = false;
    }

    /// Move the wipe line by `by` of the photo's width.
    pub fn move_wipe(&mut self, by: f32) {
        let compare = &mut self.previews.compare;
        if compare.mode == CompareMode::Wipe {
            compare.wipe = (compare.wipe + by).clamp(0.0, 1.0);
        }
    }

    pub fn flip(&mut self) {
        let compare = &mut self.previews.compare;
        if compare.mode == CompareMode::Flip {
            compare.original_showing = !compare.original_showing;
        }
    }
}

/// The back button goes up one level: to Storage (`settings_shell::esc_up`, the route's Esc).
fn up(s: &mut State) {
    shell::esc_up(s);
}

/// Which menu of the page is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Size,
    Format,
}

impl Field {
    fn anchor(self) -> &'static str {
        match self {
            Field::Size => "row-previews-size-menu-at",
            Field::Format => "row-previews-format-menu-at",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Field::Size => "Preview size",
            Field::Format => "Format",
        }
    }
    fn labels(self) -> Vec<&'static str> {
        match self {
            Field::Size => PreviewSize::ALL.iter().map(|s| s.label()).collect(),
            Field::Format => PreviewFormat::ALL.iter().map(|f| f.label()).collect(),
        }
    }
}

/// This page's own state (set-01's slot): the open Preview size or Format menu, and the entry under the pointer or keys.
#[derive(Default)]
pub struct Local {
    pub menu: Option<(Field, usize)>,
}

const HEAD_SUB: &str = "Photos open instantly from a saved preview, instead of downloading the full original.";
/// The Format row's line on the board.
const FORMAT_CAPTION: &str = "HEIC is about half the size. JPEG opens anywhere";
/// What a drafted choice promises.
const OLD_STAY: &str = "The old ones stay until the new ones have uploaded.";
const CLEARED: &str = "Thumbnails and previews cleared";

/// The loading shape (`A-previews-loading-1440`): the sample's card, then three groups.
const SHAPE: [SkelGroup; 3] = [
    SkelGroup { title: false, rows: 3 },
    SkelGroup { title: false, rows: 3 },
    SkelGroup { title: false, rows: 2 },
];

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let header = Header::new("Thumbnails and previews").description(HEAD_SUB).back(Back {
        label: "Storage",
        go: up,
    });
    let p = match ui.drive.photo_previews() {
        PhotoPreviews::Ready(p) => p,
        // Not drawn: `settings::view` shows the shell's "not built yet" frame for a source that does not answer for
        // this pane. Never a value, never a false error.
        PhotoPreviews::Unavailable => return (page(header, Vec::new(), t), None),
        PhotoPreviews::Loading => {
            return (page(header, vec![sample_skeleton(t), skeleton(&SHAPE, t)], t), None);
        }
        PhotoPreviews::Failed(why) => {
            let mut body = vec![failed(why, t)];
            body.extend(saved_group(ui, None, t));
            return (page(header, body, t), overlay(ui, None, t));
        }
        PhotoPreviews::NotBound(words) => {
            let body = vec![empty_card(
                "previews-locked",
                &ic::PADLOCK,
                "Preview settings are locked",
                words,
                t,
            )];
            return (page(header, body, t), None);
        }
    };
    ui.previews.show(p.sample.as_ref());

    let mut body = Vec::new();
    if p.on {
        body.push(sample_card(ui, &p, t));
    }
    body.push(options_group(ui, &p, t));
    if ui.previews.draft.is_some() && p.on {
        body.push(apply_buttons(&p, t));
    }
    body.extend(uses_group(&p, t));
    body.extend(saved_group(ui, Some(&p), t));
    if p.on {
        body.push(again_group(ui, t));
    }
    (page(header, body, t), overlay(ui, Some(&p), t))
}

/// The choice in hand: the draft, or what is stored.
fn in_hand(ui: &SettingsUi, p: &Previews) -> (PreviewSize, PreviewFormat) {
    ui.previews.draft.unwrap_or((p.size, p.format))
}

/// The sample: the photo, what its preview weighs against the original, and Compare… (`A-previews-1440`).
fn sample_card(ui: &SettingsUi, p: &Previews, t: &Theme) -> El {
    let (size, format) = in_hand(ui, p);
    // A size and format nobody has measured yet says so, in words.
    let weight = p.weight(size, format).unwrap_or_else(|| NOT_MEASURED.to_string());
    let title = format!("{} \u{b7} {weight}", name(size, format));
    let line = format!("The original is {}", p.original);
    let compare = ui_button::button(
        ui_button::keys("previews-compare"),
        "Compare\u{2026}",
        None,
        ui_button::Variant::Secondary,
        ui_button::Size::Md,
        ui_button::ButtonState::Enabled,
        t,
    )
    .on_press(|s: &mut State| s.settings.open_compare());
    let thumb = el()
        .key("summary-previews-sample-thumb")
        .role("image")
        .label("Sample photo")
        .size(grid::grid::SYMBOL, grid::grid::SYMBOL)
        .radius(rad::MD)
        .pixels(&ui.previews.original);
    summary_with_symbol(
        "summary-previews-sample",
        Summary {
            symbol: &ic::IMAGE,
            title,
            line,
            button: Some(compare),
        },
        thumb,
        t,
    )
}

/// The same card while it loads: a tile and two bars, 72 high.
fn sample_skeleton(t: &Theme) -> El {
    let bar = |key: &str, w: f32, h: f32| el().key(key.to_string()).w(w).h(h).radius(h / 2.0).fill(t.paper3);
    row()
        .key("skeleton-sample")
        .w_full()
        .px(grid::grid::SUMMARY_PAD)
        .py(grid::grid::SUMMARY_PAD)
        .gap(14.0)
        .center_y()
        .radius(grid::grid::CARD_RADIUS)
        .fill(t.card)
        .box_shadow(kit::ring(kit::HAIR, t.separator))
        .child(bar("skeleton-sample-tile", grid::grid::SYMBOL, grid::grid::SYMBOL).radius(rad::MD))
        .child(
            col()
                .grow(1.0)
                .gap(8.0)
                .child(bar("skeleton-sample-a", 240.0, 12.0))
                .child(bar("skeleton-sample-b", 340.0, 8.0)),
        )
}

/// Photo previews, Preview size and Format.
fn options_group(ui: &SettingsUi, p: &Previews, t: &Theme) -> El {
    let on = p.on;
    let switch = grid_row(
        "row-previews-on",
        Row::new(&ic::IMAGE, "Photo previews", End::Switch { on, enabled: true }).description(if on {
            "Photos open instantly, without downloading the original"
        } else {
            "Off: opening a photo downloads the original"
        }),
        t,
    )
    .checked(on)
    // The rows under it come and go with the switch, which rebuilds the card: focus stays on the switch.
    .on_press_tx(move |s: &mut State, tx: &mut Tx| {
        s.settings.drive.set_photo_previews(!on);
        tx.focus("row-previews-on", true);
    });
    let mut rows = vec![switch];
    if on {
        let (size, format) = in_hand(ui, p);
        rows.push(
            grid_row(
                "row-previews-size",
                Row::new(
                    &ic::SLIDERS,
                    "Preview size",
                    End::Menu {
                        choice: size.label().into(),
                        menu_at: Field::Size.anchor().into(),
                    },
                ),
                t,
            )
            .on_press(|s: &mut State| s.settings.open_previews_menu(Field::Size)),
        );
        rows.push(
            grid_row(
                "row-previews-format",
                Row::new(
                    &ic::DOCUMENT,
                    "Format",
                    End::Menu {
                        choice: format.label().into(),
                        menu_at: Field::Format.anchor().into(),
                    },
                )
                .description(match p.format_note {
                    Some(note) => format!("{FORMAT_CAPTION}. {note}"),
                    None => FORMAT_CAPTION.to_string(),
                }),
                t,
            )
            .on_press(|s: &mut State| s.settings.open_previews_menu(Field::Format)),
        );
    }
    let drafted = on && ui.previews.draft.is_some();
    group("group-previews-options", None, rows, drafted.then_some(OLD_STAY), t)
}

/// Cancel and "Apply to 2,431 photos…" under the card: the choice is drafted.
fn apply_buttons(p: &Previews, t: &Theme) -> El {
    let button = |key: &str, label: String, variant| {
        ui_button::button(
            ui_button::keys(key),
            &label,
            None,
            variant,
            ui_button::Size::Md,
            ui_button::ButtonState::Enabled,
            t,
        )
    };
    let apply = button(
        "previews-apply",
        format!("Apply to {} photos\u{2026}", p.photos),
        ui_button::Variant::Primary,
    )
    .on_press(|s: &mut State| s.settings.ask_apply());
    let cancel = button("previews-cancel", "Cancel".to_string(), ui_button::Variant::Secondary)
        .on_press(|s: &mut State| s.settings.cancel_previews());
    buttons_under("buttons-previews-apply", apply, vec![cancel], t)
}

/// What previews use of the account. A row with no figure is not drawn (the engine has none for fallback previews or
/// grid thumbnails).
fn uses_group(p: &Previews, t: &Theme) -> Option<El> {
    let rows: Vec<El> = [
        ("row-previews-uses-previews", &ic::IMAGE, "Previews", None),
        (
            "row-previews-uses-fallback",
            &ic::COPY,
            "Fallback previews",
            Some("WebP, 720p, for devices that can't open HEIC"),
        ),
        (
            "row-previews-uses-grid",
            &ic::GRID,
            "Grid thumbnails",
            Some("WebP, 384 and 768 px, made for every photo"),
        ),
    ]
    .into_iter()
    .zip(&p.uses)
    .enumerate()
    .filter_map(|(i, ((key, icon, title, desc), value))| {
        // The fallback preview is made with HEIC only.
        if i == 1 && !p.fallback {
            return None;
        }
        let mut r = Row::new(icon, title, End::Value(value.clone()?));
        if let Some(desc) = desc {
            r = r.description(desc);
        }
        Some(grid_row(key, r, t))
    })
    .collect();
    if rows.is_empty() {
        return None;
    }
    let mut note = String::from("This counts toward your storage.");
    if p.on {
        note.push_str(&format!(" All {} photos at {}", p.photos, name(p.size, p.format)));
        match p.weight(p.size, p.format) {
            Some(average) => note.push_str(&format!(
                "; average {average} per preview, measured on {} of your photos.",
                p.measured_on
            )),
            None => note.push('.'),
        }
    }
    Some(group(
        "group-previews-uses",
        Some("What it uses in your account"),
        rows,
        Some(&note),
        t,
    ))
}

/// Whether a size ("3.1 GB", "0 GB") is none.
fn nothing_saved(used: &str) -> bool {
    used.split_whitespace()
        .next()
        .and_then(|n| n.parse::<f64>().ok())
        .is_some_and(|n| n == 0.0)
}

/// A button that cannot be pressed now: Clear with nothing saved (`A-previews-cleared-1440`).
fn dim_button(key: &str, words: &str, t: &Theme) -> El {
    row()
        .key(key.to_string())
        .h(grid::grid::CONTROL_H)
        .px(12.0)
        .center_y()
        .justify_center()
        .radius(rad::MD)
        .fill(if t.dark { t.paper3 } else { t.paper })
        .box_shadow(kit::ring(1.0, t.card_border))
        .opacity(0.5)
        .child(kit::label(
            format!("{key}-label"),
            words,
            ui_button::LABEL_MD,
            t.text_tertiary,
        ))
}

/// On this Mac: the saved copies and their limit.
fn saved_group(ui: &SettingsUi, p: Option<&Previews>, t: &Theme) -> Option<El> {
    let st = ui.drive.storage().previews;
    // Only where previews report a size and a limit: otherwise it would read " of 0 GB".
    if !ui.drive.shows(Control::PreviewsRow) || st.used.is_empty() || st.limit.max_gb == 0 {
        return None;
    }
    let empty = nothing_saved(&st.used);
    let clear = if empty {
        grid_row(
            "row-previews-saved",
            Row::new(
                &ic::DATABASE,
                "Saved copies",
                End::Code(dim_button("row-previews-saved-clear", "Clear", t)),
            )
            .description("Nothing saved. Photos download again when you open them"),
            t,
        )
    } else {
        grid_row(
            "row-previews-saved",
            Row::new(
                &ic::DATABASE,
                "Saved copies",
                End::Button {
                    label: "Clear".into(),
                    asks: false,
                },
            )
            .description(format!("{}. They download again when you open a photo", st.used)),
            t,
        )
        .on_press(|s: &mut State| {
            s.settings.drive.clear(Kept::Previews);
            s.settings.toast = Some(CLEARED);
        })
    };
    let fit = p.and_then(|p| {
        p.on_pc.as_ref().map(|on_pc| {
            if on_pc.all_fit {
                format!("All {} photos fit", p.photos)
            } else {
                "Not every photo fits".to_string()
            }
        })
    });
    let limit_says = match fit {
        Some(fit) => format!("{} GB. {fit}", st.limit.gb),
        None => format!("{} GB", st.limit.gb),
    };
    let limit = grid_row(
        "row-previews-limit",
        Row::new(
            &ic::SLIDERS,
            "Limit for saved copies",
            End::Button {
                label: "Change".into(),
                asks: true,
            },
        )
        .description(limit_says),
        t,
    )
    .on_press(|s: &mut State| s.settings.open_limit(Kept::Previews));
    Some(group(
        "group-previews-saved",
        Some(concat!("On ", beebeeb_engine::device_word!())),
        vec![clear, limit],
        None,
        t,
    ))
}

/// Make again: Rebuild previews, and Make missing thumbnails with its progress and Stop while it runs
/// (drive-complete-RS-d).
fn again_group(ui: &SettingsUi, t: &Theme) -> El {
    let mut rows = vec![grid_row(
        "row-previews-rebuild",
        Row::new(
            &ic::REBUILD,
            "Rebuild previews",
            End::Button {
                label: "Rebuild".into(),
                asks: false,
            },
        )
        .description("Makes every preview again from the originals"),
        t,
    )
    .on_press(|s: &mut State| {
        s.settings.drive.rebuild_previews();
        s.settings.toast = Some(REBUILDING);
    })];
    if let Some(repair) = ui.drive.thumbnail_repair() {
        let (label, press): (&str, fn(&mut State)) = if repair.running {
            ("Stop", |s| s.settings.drive.stop_thumbnail_repair())
        } else {
            ("Make", |s| s.settings.drive.start_thumbnail_repair())
        };
        rows.push(
            grid_row(
                "row-previews-missing",
                Row::new(
                    &ic::GRID,
                    "Missing thumbnails",
                    End::Button {
                        label: label.into(),
                        asks: false,
                    },
                )
                .description(repair.words()),
                t,
            )
            .on_press(press),
        );
    }
    group("group-previews-again", Some("Make again"), rows, None, t)
}

/// The read failed: said plainly, with a Try again that reads again (`A-previews-error-1440`).
fn failed(why: &'static str, t: &Theme) -> El {
    let again = try_again("previews-failed", t).on_press(|s: &mut State| s.settings.drive.reload_previews());
    let tile = el()
        .key("previews-failed-tile")
        .w(grid::grid::SYMBOL)
        .h(grid::grid::SYMBOL)
        .center()
        .radius(rad::MD)
        .fill(t.red.alpha(0.08))
        .box_shadow(kit::ring(kit::HAIR, t.red.alpha(0.30)))
        .child(kit::glyph(
            "previews-failed-mark",
            &ic::WARN_CIRCLE,
            20.0,
            crate::theme::tokens::red_text(t.dark),
        ));
    summary_with_symbol(
        "previews-failed",
        Summary {
            symbol: &ic::WARN_CIRCLE,
            title: "Couldn't load your preview settings".into(),
            line: why.into(),
            button: Some(again),
        },
        tile,
        t,
    )
}

/// What is open over the page: the Preview size or Format menu, the question, the compare view, the limit, or a toast.
fn overlay(ui: &SettingsUi, p: Option<&Previews>, t: &Theme) -> Option<El> {
    if let (Some((field, hot)), Some(p)) = (ui.pages.previews.menu, p) {
        return Some(options_menu(ui, p, field, hot, t));
    }
    match (ui.dialog.as_ref(), p) {
        (Some(Dialog::ApplyPreviews), Some(p)) => Some(apply_question(ui, p, t)),
        (Some(Dialog::Compare), Some(p)) => Some(compare_view(ui, p, t)),
        (Some(Dialog::Limit(Kept::Previews)), p) => Some(limit_dialog(ui, p, t)),
        _ => ui
            .toast
            .or(p.and_then(|p| p.notice))
            .map(|words| notices::toast(0, words, t)),
    }
}

/// The open Preview size or Format menu, the choice in hand checked.
fn options_menu(ui: &SettingsUi, p: &Previews, field: Field, hot: usize, t: &Theme) -> El {
    let (size, format) = in_hand(ui, p);
    let now = match field {
        Field::Size => PreviewSize::ALL.iter().position(|s| *s == size),
        Field::Format => PreviewFormat::ALL.iter().position(|f| *f == format),
    };
    let entries: Vec<Entry> = field
        .labels()
        .into_iter()
        .enumerate()
        .map(|(i, label)| Entry::check(label, label, Some(i) == now))
        .collect();
    menu::menu_compact(
        "menu-previews",
        field.name(),
        120.0,
        &entries,
        Some(hot),
        t,
        |s: &mut State, i: usize, _: &mut Tx| s.settings.pick_previews_menu(i),
        |s: &mut State, i: usize| {
            if let Some((field, _)) = s.settings.pages.previews.menu {
                s.settings.pages.previews.menu = Some((field, i));
            }
        },
        |s: &mut State, _: &mut Tx| s.settings.pages.previews.menu = None,
    )
    .anchored(field.anchor(), Side::Bottom, Align::End, 5.0)
    .focusable(true)
    .no_focus_ring()
    .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| menu_key(s, ev))
}

/// The menu's keys: the arrows, Home and End move, Enter takes, Esc closes. `true`: taken.
fn menu_key(s: &mut State, ev: &KeyEvent) -> bool {
    use rune::Key;
    let Some((field, hot)) = s.settings.pages.previews.menu else {
        return false;
    };
    let last = field.labels().len() - 1;
    let hot = match ev.key {
        Key::Down => (hot + 1).min(last),
        Key::Up => hot.saturating_sub(1),
        Key::Home => 0,
        Key::End => last,
        Key::Enter => {
            s.settings.pick_previews_menu(hot);
            return true;
        }
        Key::Escape => {
            s.settings.pages.previews.menu = None;
            return true;
        }
        Key::Tab => {
            s.settings.pages.previews.menu = None;
            return false;
        }
        _ => return false,
    };
    s.settings.pages.previews.menu = Some((field, hot));
    true
}

/// DW-0744b: a change of size or format, confirmed with its cost (`A-previews-apply-1440`).
fn apply_question(ui: &SettingsUi, p: &Previews, t: &Theme) -> El {
    let (size, format) = in_hand(ui, p);
    let says = match ui.drive.previews_cost(size, format) {
        Some(cost) => format!(
            "Previews go from about {} to about {cost} of your storage. {OLD_STAY}",
            p.total
        ),
        None => OLD_STAY.to_string(),
    };
    let foot = vec![
        dialogs::button(1, &format!("Apply to {} photos", p.photos), Weight::Primary, t)
            .default_button()
            .on_press(|s: &mut State| s.settings.apply_previews()),
        dialogs::button(2, "Cancel", Weight::Quiet, t).on_press(|s: &mut State| s.settings.dismiss_apply()),
    ];
    dialogs::dialog(
        "Apply new previews",
        440.0,
        &format!("Apply {} to {} photos?", name(size, format), p.photos),
        Some(&says),
        Vec::new(),
        foot,
        t,
    )
    .modal(false, |s: &mut State| s.settings.dismiss_apply())
}

/// The limit for saved copies (DW-0713, `A-previews-limit-1440`): the figure, a slider over the range this PC allows,
/// and what the limit means.
fn limit_dialog(ui: &SettingsUi, p: Option<&Previews>, t: &Theme) -> El {
    const W: f32 = 392.0;
    let _ = p;
    let l = ui.drive.storage().previews.limit;
    let gb = ui.draft_gb.clamp(l.min_gb, l.max_gb);
    let (lo, hi) = (l.min_gb, l.max_gb);
    let range = l.clone();
    let slider = meters::slider("Limit for saved copies", W, l.at_for(gb), t)
        .range_value(f64::from(gb), f64::from(lo), f64::from(hi))
        .range_step(1.0)
        .on_step(move |s: &mut State, d: i32, _| {
            let now = i64::from(s.settings.draft_gb) + i64::from(d);
            s.settings.draft_gb = now.clamp(i64::from(lo), i64::from(hi)) as u32;
        })
        .on_step_limit(move |s: &mut State, max: bool, _| s.settings.draft_gb = if max { hi } else { lo })
        .on_drag(move |s: &mut State, drag: &mut rune::Drag, _| {
            if drag.w > 0.0 {
                s.settings.draft_gb = range.gb_at(drag.x / drag.w);
            }
        });
    let mono_cap = |key: &str, gb: u32| kit::label(key, format!("{gb} GB"), type_::KBD, t.text_tertiary);
    let body = vec![
        kit::label("dlg-figure", format!("{gb} GB"), PANE_TITLE, t.text),
        col().key("slider-box").w_full().gap(sp::S4).child(slider).child(
            row()
                .key("slider-ends")
                .w_full()
                .child(mono_cap("slider-min", lo))
                .child(el().key("slider-ends-gap").grow(1.0))
                .child(mono_cap("slider-max", hi)),
        ),
        kit::label("dlg-text-0", l.says.clone(), SUB, t.text_tertiary).wrap(),
    ];
    let foot = vec![
        dialogs::button(1, "Save", Weight::Primary, t)
            .default_button()
            .on_press(|s: &mut State| {
                let gb = s.settings.draft_gb;
                s.settings.drive.set_limit(Kept::Previews, gb);
                s.settings.dialog = None;
            }),
        dialogs::button(2, "Cancel", Weight::Quiet, t).on_press(|s: &mut State| s.settings.dialog = None),
    ];
    dialogs::dialog(
        "Limit for saved copies",
        440.0,
        "Limit for saved copies",
        None,
        body,
        foot,
        t,
    )
    .modal(false, |s: &mut State| s.settings.dialog = None)
}

/// The compare view's ground: "color-mix(in oklch, black 88%, paper)".
fn stage(t: &Theme) -> Color {
    if t.dark {
        Color::BLACK
    } else {
        rune::color::hex("#060505").unwrap_or(Color::BLACK)
    }
}

fn tag(key: &str, words: &str) -> El {
    el().key(format!("{key}-box"))
        .h(18.0)
        .px(sp::S8)
        .center()
        .radius(rad::SM)
        .fill(Color::BLACK.alpha(0.5))
        .child(kit::label(key.to_string(), words, type_::CAPTION, Color::WHITE))
}

fn photo(ui: &SettingsUi, p: &Previews, t: &Theme) -> El {
    let (original, preview) = (&ui.previews.original, &ui.previews.preview);
    let compare = ui.previews.compare;
    let (size, format) = ui.previews.draft.unwrap_or((p.size, p.format));
    let original_tag = format!("Original \u{b7} {}", p.original);
    let preview_tag = match p.weight(size, format) {
        Some(weight) => format!("{} \u{b7} {weight}", name(size, format)),
        None => name(size, format),
    };
    // 16:10, as large as the stage leaves room for: the wipe is a share of the width, not a number of points.
    let frame = |key: &str| el().key(key.to_string()).aspect_fit(PHOTO_RATIO).radius(rad::SM);
    match compare.mode {
        CompareMode::Wipe => {
            let at = compare.wipe.clamp(0.0, 0.995);
            frame("cmp-photo")
                .role("slider")
                .label("Wipe between the original and the preview")
                .range_value(f64::from(compare.wipe * 100.0), 0.0, 100.0)
                .on_step(|s: &mut State, delta: i32, _: &mut rune::Tx| {
                    s.settings.move_wipe(delta as f32 * WIPE_STEP);
                })
                .focusable(true)
                .focus_ring(2.0, 2.0, t.accent_deep)
                .pixels(original)
                // The preview from the line to the right edge, cut from the same picture box: the picture is as wide
                // as the whole photo, so its share of the part right of the line is 1 / (1 - at).
                .child(
                    row()
                        .key("cmp-wipe-row")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .child(
                            el().key("cmp-wipe-before").w_frac(at).h_full().child(
                                el().key("cmp-wipe")
                                    .pin(None, Some(0.0), Some(-1.0), Some(0.0))
                                    .w(2.0)
                                    .fill(Color::WHITE),
                            ),
                        )
                        .child(
                            el().key("cmp-preview-at")
                                .grow(1.0)
                                .h_full()
                                .clip_corners([0.0, 4.0, 4.0, 0.0])
                                .child(
                                    el().key("cmp-preview-pic")
                                        .pin(None, Some(0.0), Some(0.0), Some(0.0))
                                        .w_frac(1.0 / (1.0 - at))
                                        .pixels(preview),
                                ),
                        ),
                )
                .child(el().absolute(12.0, 12.0).child(tag("cmp-tag-0", &original_tag)))
                .child(
                    el().pin(None, Some(12.0), Some(12.0), None)
                        .child(tag("cmp-tag-1", &preview_tag)),
                )
        }
        CompareMode::Stacked => {
            // Two pictures of half the height, the original above the preview.
            let one = |key: &str, pixels: &Pixels, words: &str, name: &str| {
                el().key(format!("{key}-pic"))
                    .role("image")
                    .label(name.to_string())
                    .grow(1.0)
                    .min_h(0.0)
                    .aspect_fit(PHOTO_RATIO)
                    .radius(rad::SM)
                    .pixels(pixels)
                    .child(el().absolute(12.0, 12.0).child(tag(key, words)))
            };
            col()
                .key("cmp-photo")
                .w_full()
                .h_full()
                .gap(sp::S10)
                .items_center()
                .child(one("cmp-tag-0", original, &original_tag, "The original"))
                .child(one("cmp-tag-1", preview, &preview_tag, "The preview"))
        }
        CompareMode::Flip => {
            let (pixels, key, words) = if compare.original_showing {
                (original, "cmp-tag-0", original_tag.as_str())
            } else {
                (preview, "cmp-tag-1", preview_tag.as_str())
            };
            frame("cmp-photo")
                .role("button")
                .label(if compare.original_showing {
                    "Showing the original. Press to show the preview."
                } else {
                    "Showing the preview. Press to show the original."
                })
                .focusable(true)
                .focus_ring(2.0, 2.0, t.accent_deep)
                .cursor(rune::Cursor::Pointer)
                .pixels(pixels)
                .on_press(|s: &mut State| s.settings.flip())
                .child(el().absolute(12.0, 12.0).child(tag(key, words)))
        }
    }
}

/// One choice at the foot of the compare view: a size or a format, with what it weighs.
fn option(j: usize, label: &str, weight: Option<String>, on: bool, t: &Theme) -> El {
    let dim = Color::WHITE.alpha(0.7);
    let mut o = col()
        .key(format!("cmp-opt-{j}-tab"))
        .role("radio")
        .label(match &weight {
            Some(weight) => format!("{label}, {weight}"),
            None => label.to_string(),
        })
        .checked(on)
        // As wide as its wider line, to the fraction of a point: the row is centred.
        .w(24.0
            + rune::text::advance(label, type_::HEAD)
                .max(weight.as_deref().map_or(0.0, |w| rune::text::advance(w, CAP_MONO))))
        .h(43.0)
        .py(sp::S6)
        .items_center()
        .radius(rad::CONTROL)
        .focusable(true)
        .focus_ring(2.0, 0.0, t.accent_deep)
        .cursor(rune::Cursor::Pointer)
        .child(
            kit::label(format!("cmp-opt-{j}"), label, type_::HEAD, Color::WHITE)
                .w(rune::text::advance(label, type_::HEAD))
                .a11y_hidden(),
        );
    if on {
        o = o.fill(Color::WHITE.alpha(0.18));
    }
    if let Some(weight) = weight {
        let wide = rune::text::advance(&weight, CAP_MONO);
        o = o.child(
            kit::label(format!("cmp-opt-{j}-bytes"), weight, CAP_MONO, dim)
                .w(wide)
                .a11y_hidden(),
        );
    }
    o
}

/// DW-0745: a preview against the original, before choosing a size.
fn compare_view(ui: &SettingsUi, p: &Previews, t: &Theme) -> El {
    let dim = Color::WHITE.alpha(0.7);
    let compare = ui.previews.compare;
    let (now_size, now_format) = ui.previews.draft.unwrap_or((p.size, p.format));
    let modes: Vec<&str> = CompareMode::ALL.iter().map(|m| m.label()).collect();
    let mode = CompareMode::ALL.iter().position(|m| *m == compare.mode).unwrap_or(1);
    let head = row()
        .key("cmp-head")
        .w_full()
        .h(55.0)
        .px(sp::S16)
        .gap(sp::S12)
        .center_y()
        .child(
            ui_button::button(
                ui_button::keys("btn-1"),
                "Done",
                None,
                ui_button::Variant::Secondary,
                ui_button::Size::Sm,
                ui_button::ButtonState::Enabled,
                t,
            )
            .default_button()
            .on_press(|s: &mut State| s.settings.close_compare()),
        )
        .child(setup::segmented(
            "cmp-seg",
            "How to compare",
            &modes,
            mode,
            SegSize::Sm,
            Some(SegInk {
                track: Color::WHITE.alpha(0.14),
                rest: Color::WHITE.alpha(0.75),
            }),
            t,
            |j, tab| tab.on_press(move |s: &mut State| s.settings.set_compare_mode(CompareMode::ALL[j])),
        ))
        .child(el().grow(1.0))
        .child(kit::label(
            "cmp-hint",
            match compare.mode {
                CompareMode::Wipe => "Pinch to zoom \u{b7} double-click for 1:1",
                CompareMode::Stacked => "The original above, the preview below",
                CompareMode::Flip => "Press the photo to flip",
            },
            type_::CAPTION,
            dim,
        ));
    let mut foot = row()
        .key("cmp-foot")
        .w_full()
        .pt(21.0)
        .pb(12.0)
        .gap(sp::S24)
        .center()
        .role("group")
        .focus_group()
        .label("Preview size and format");
    for (j, size) in PreviewSize::ALL.iter().enumerate() {
        let size = *size;
        foot = foot.child(
            option(j, size.label(), p.weight(size, now_format), size == now_size, t)
                .position_in_set(j + 1, PreviewSize::ALL.len())
                .on_press(move |s: &mut State| s.settings.pick_in_compare(Some(size), None)),
        );
    }
    foot = foot.child(
        el().key("cmp-sep")
            .a11y_hidden()
            .size(kit::HAIR, 18.0)
            .mx(2.0)
            .fill(Color::WHITE.alpha(0.3)),
    );
    for (j, format) in PreviewFormat::ALL.iter().enumerate() {
        let format = *format;
        foot = foot.child(
            option(
                PreviewSize::ALL.len() + j,
                format.label(),
                p.weight(now_size, format),
                format == now_format,
                t,
            )
            .position_in_set(j + 1, PreviewFormat::ALL.len())
            .on_press(move |s: &mut State| s.settings.pick_in_compare(None, Some(format))),
        );
    }
    foot = foot.child(
        ui_button::button(
            ui_button::keys("btn-2"),
            "Choose photo…",
            None,
            ui_button::Variant::Secondary,
            ui_button::Size::Sm,
            ui_button::ButtonState::Enabled,
            t,
        )
        .on_press(|s: &mut State| s.settings.ask(Intent::Open("choose-photo"))),
    );
    // The buttons are the light theme's paper on the dark ground in both themes, as the
    // board draws them; the sheet hangs from the caption, centred across the window.
    let sheet = setup::sheet(
        "Compare a preview with the original",
        SHEET.0,
        SHEET.1,
        col()
            .key("cmp")
            .w_full()
            .h_full()
            .corners([0.0, 0.0, 14.0, 14.0])
            .fill(stage(t))
            .child(head)
            .child(
                el().key("cmp-stage")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .px(48.0)
                    .pt(6.0)
                    .center()
                    .child(photo(ui, p, t)),
            )
            .child(foot),
        t,
    )
    // In a smaller window it keeps its free space on each side and under it.
    .w_full()
    .max_w(SHEET.0)
    .shrink();
    col()
        .key("scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .px(SHEET_SIDE)
        .pb(SHEET_BELOW)
        .items_center()
        // The sheet hangs from the caption: its shadow and ring never reach over it.
        .clip_rounded(0.0)
        .fill(dialogs::scrim_color(t))
        .child(sheet)
        .modal(false, |s: &mut State| s.settings.close_compare())
}

/// The board's sample content for Thumbnails and previews (DW-0744).
pub struct BoardPreviews {
    pub previews: Previews,
}

/// The board's 2,431 photos.
const BOARD_PHOTOS: f32 = 2431.0;

/// What a preview of the board's sample weighs, in KB, where the board says.
fn board_kb(size: PreviewSize, format: PreviewFormat) -> Option<f32> {
    Some(match (size, format) {
        (PreviewSize::P720, PreviewFormat::Heic) => 213.0,
        (PreviewSize::P1080, PreviewFormat::Heic) => 420.0,
        (PreviewSize::K2, PreviewFormat::Heic) => 640.0,
        (PreviewSize::K4, PreviewFormat::Heic) => 1000.0,
        (PreviewSize::K4, PreviewFormat::Jpeg) => 2100.0,
        _ => return None,
    })
}

fn words_of(kb: f32) -> String {
    if kb >= 1_000_000.0 {
        format!("{:.1} GB", kb / 1_000_000.0)
    } else if kb >= 1000.0 {
        format!("{:.1} MB", kb / 1000.0)
    } else {
        format!("{kb:.0} KB")
    }
}

impl BoardPreviews {
    pub fn new() -> Self {
        let mut weights = Vec::new();
        for size in PreviewSize::ALL {
            for format in PreviewFormat::ALL {
                if let Some(kb) = board_kb(size, format) {
                    weights.push((size, format, words_of(kb)));
                }
            }
        }
        Self {
            previews: Previews {
                on: true,
                size: PreviewSize::K4,
                format: PreviewFormat::Heic,
                photos: "2,431".into(),
                original: "30.9 MB".into(),
                weights,
                measured_on: 50,
                total: "3.1 GB".into(),
                uses: [Some("2.4 GB".into()), Some("420 MB".into()), Some("300 MB".into())],
                on_pc: Some(OnPc {
                    kept: "3.1 GB".into(),
                    limit: "20 GB".into(),
                    all_fit: true,
                }),
                format_note: None,
                fallback: true,
                notice: None,
                sample: None,
            },
        }
    }

    /// What all previews would take at a size and format: the board's own figure where it
    /// gives one (DW-0744b: 2K HEIC, about 1.6 GB), otherwise the photos times the sample's
    /// weight, plus the fallback previews (with HEIC) and the grid thumbnails.
    pub fn cost(&self, size: PreviewSize, format: PreviewFormat) -> Option<String> {
        if (size, format) == (PreviewSize::K2, PreviewFormat::Heic) {
            return Some("1.6 GB".into());
        }
        let fallback = if format == PreviewFormat::Heic { 420_000.0 } else { 0.0 };
        board_kb(size, format).map(|kb| words_of(kb * BOARD_PHOTOS + fallback + 300_000.0))
    }

    pub fn apply(&mut self, size: PreviewSize, format: PreviewFormat) {
        if let Some(total) = self.cost(size, format) {
            self.previews.total = total.clone();
            if let Some(on_pc) = &mut self.previews.on_pc {
                on_pc.kept = total;
            }
        }
        self.previews.uses[0] = Some(match board_kb(size, format) {
            Some(kb) => words_of(kb * BOARD_PHOTOS),
            None => "Not measured yet".into(),
        });
        self.previews.uses[1] = Some(if format == PreviewFormat::Heic {
            "420 MB".into()
        } else {
            "0 MB".into()
        });
        self.previews.size = size;
        self.previews.format = format;
    }
}
