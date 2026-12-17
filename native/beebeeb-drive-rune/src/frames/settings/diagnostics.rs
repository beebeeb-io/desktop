//! Diagnostics (DW-0790): what Beebeeb is doing on this PC, and a support bundle a person can
//! read before sending it. State: the bundle is saved (DW-0790b), with the two other ways the
//! export can end (no email app opened; the file could not be saved).
//!
//! A page of General (General › Help › Diagnostics). Nothing is sent by Beebeeb: the person
//! attaches the file to the draft.

use crate::engine_host::drive_settings::tools::Topic;
use crate::theme::icons_settings as ic;
use crate::theme::scale::{space as sp, text};
use crate::theme::tokens::Theme;
use crate::ui::kit;
use crate::ui::settings_controls::{self as controls, Emphasis};
use crate::ui::settings_dialog::{self as dialogs, Weight};
use crate::ui::settings_grid::{self as grid, empty_card, group, row as grow, Back, End, Header, Row};
use crate::ui::settings_notice::{self as notices, NOTE};
use crate::State;
use rune::{canvas, col, el, rich, row, El, Shape, Span};

use super::{support, Dialog, Intent, SettingsUi};

/// What one row of App activity measures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Measure {
    Cpu,
    Memory,
    Upload,
    Download,
}

impl Measure {
    pub fn title(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Upload => "Upload",
            Self::Download => "Download",
        }
    }
    fn icon(self) -> &'static rune::Icon {
        match self {
            Self::Cpu => &ic::CPU,
            Self::Memory => &ic::MEMORY,
            Self::Upload => &ic::ARROW_UP,
            Self::Download => &ic::ARROW_DOWN,
        }
    }
}

/// One measure of Beebeeb's own use of this PC: its value now, in the words the row shows
/// ("3.1 %"), and the last samples, oldest first (the sparkline).
#[derive(Clone, PartialEq, Debug)]
pub struct Activity {
    pub measure: Measure,
    pub now: String,
    pub samples: Vec<f32>,
}

/// Where the last export of a support bundle ended (DW-0790b and its rules).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Bundle {
    /// Nothing was exported since the page opened.
    #[default]
    None,
    /// A press asked for the export and the answer is not here yet.
    Saving,
    /// Saved: the folder as the banner names it (an environment name, never a person's own
    /// path), the file's name, and whether a draft opened in the person's email app.
    Saved {
        folder: String,
        file: String,
        draft_opened: bool,
        /// The saved file in full, for "Show in File Explorer" (never drawn: a person's own path).
        path: std::path::PathBuf,
    },
    /// Not saved: the reason, in the engine's words.
    Failed(String),
}

/// The Diagnostics page.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Diagnostics {
    /// Empty: nothing is measured (the list is not drawn).
    pub activity: Vec<Activity>,
    pub bundle: Bundle,
}

/// What the page says under the log file and the export: what the bundle holds and what is taken out (index.md "New
/// wording"; made shorter than the engine's section list, which the report dialog still draws row by row).
pub const BUNDLE_SAYS: &str = "You can read the bundle before you send it. It holds versions, the state of sync, an error code and the last lines of Beebeeb's log. File names, sign-in tokens, keys, recovery words and email addresses are removed.";

pub fn bundle_says() -> String {
    BUNDLE_SAYS.to_string()
}

/// What a note after an export says next, in general: the email app, and the way to write to support without one. The
/// note itself names the file (`saved_words`).
#[cfg(test)]
pub const AFTER_SAVED_OPENED: &str = "Your email app is opening: attach the file to the draft.";
#[cfg(test)]
pub const AFTER_SAVED_NOT_OPENED: &str =
    "Your email app didn't open. Write to support yourself, below, and attach the file.";

/// The words under "Support bundle saved", split at the file's name (which is drawn bold): before, the file, after.
fn saved_words(file: &str, draft_opened: bool) -> (String, String, String) {
    if draft_opened {
        (
            "Your email app is opening: attach ".into(),
            file.into(),
            " to the draft.".into(),
        )
    } else {
        (
            "Your email app didn't open. Write to support yourself, below, and attach ".into(),
            file.into(),
            ".".into(),
        )
    }
}

/// 12px/400 mono on a 15px line: a measure's value (`.font-mono.t-sub`).
const VALUE: rune::TextStyle = text::MONO;
/// The width of a measure's value, so the sparklines of the four rows start at one x.
const VALUE_W: f32 = 72.0;

/// A sparkline (`.kit-spark.tone-ink`), 72 x 20: the samples left to right, the lowest 2 pt
/// above the foot and the highest 2 pt under the top, a faint wash under the line.
pub fn spark(key: &str, samples: &[f32], t: &Theme) -> El {
    const W: f32 = 72.0;
    const H: f32 = 20.0;
    let mut shape = Shape::new().view_box(W, H);
    if samples.len() >= 2 {
        let lo = samples.iter().copied().fold(f32::INFINITY, f32::min);
        let hi = samples.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let span = if hi > lo { hi - lo } else { 1.0 };
        let step = W / (samples.len() - 1) as f32;
        let line: Vec<[f32; 2]> = samples
            .iter()
            .enumerate()
            .map(|(i, v)| [i as f32 * step, H - 2.0 - (v - lo) / span * (H - 4.0)])
            .collect();
        let mut area = line.clone();
        area.push([W, H]);
        area.push([0.0, H]);
        shape = shape.fill(area, t.text.alpha(0.09)).stroke(line, 1.6, t.text);
    }
    canvas(shape).key(key.to_string()).a11y_hidden().size(W, H)
}

/// The note once an export ended: where the file is and what happens next, or why there is no file. `action` ends it
/// (Show in Finder, Try again). Keys: `note-0`, `note-0-icon`, `note-0-text`, `note-0-title`.
fn note_with(bundle: &Bundle, action: Option<El>, t: &Theme) -> Option<El> {
    let grey = (t.selection, t.separator);
    let red = (t.red.alpha(0.08), t.red.alpha(0.30));
    let (icon, icon_ink, (fill, line), strong, words, spans): (&'static rune::Icon, _, _, &str, String, Vec<Span>) =
        match bundle {
            Bundle::None | Bundle::Saving => return None,
            Bundle::Saved { file, draft_opened, .. } => {
                let (a, f, b) = saved_words(file, *draft_opened);
                let spans = vec![Span::new(a.len(), a.len() + f.len()).weight(600.0).color(t.text)];
                (
                    &ic::CHECK,
                    t.text_secondary,
                    grey,
                    "Support bundle saved",
                    format!("{a}{f}{b}"),
                    spans,
                )
            }
            Bundle::Failed(reason) => (
                &ic::WARN_CIRCLE,
                crate::theme::tokens::red_text(t.dark),
                red,
                "Couldn't save the support bundle",
                reason.clone(),
                Vec::new(),
            ),
        };
    kit::note_text("note-0-text", "note-0-text", &words, NOTE, t.text_secondary);
    let mut line = row()
        .key("note-0")
        .role("status")
        .label(format!("{strong}. {words}"))
        .w_full()
        .min_h(grid::grid::ROW_H_SHORT)
        .center_y()
        .gap(grid::grid::ROW_GAP)
        .py(10.0)
        .px(grid::grid::ROW_PAD)
        .radius(grid::grid::CARD_RADIUS)
        .fill(fill)
        .box_shadow(kit::ring(kit::HAIR, line))
        .child(kit::glyph("note-0-icon", icon, 20.0, icon_ink))
        .child(
            col()
                .key("note-0-body")
                .grow(1.0)
                .min_w(0.0)
                .gap(grid::grid::TITLE_TO_DESC)
                .child(kit::label("note-0-title", strong, grid::grid::ROW_TITLE, t.text))
                .child(
                    rich(words, spans)
                        .key("note-0-text")
                        .font(grid::grid::ROW_DESC)
                        .color(t.text_secondary)
                        .w_full(),
                ),
        );
    if let Some(a) = action {
        line = line.child(a);
    }
    Some(line)
}

/// The note of an export that ended (the report dialog's too): a saved bundle has Show in Finder, numbered `show`.
pub fn note(bundle: &Bundle, show: usize, t: &Theme) -> Option<El> {
    let action = matches!(bundle, Bundle::Saved { .. }).then(|| {
        controls::button(
            show,
            concat!("Show in ", beebeeb_engine::file_manager!()),
            None,
            Emphasis::Plain,
            t,
        )
        .on_press(|s: &mut State| s.settings.ask(Intent::Open("support-bundle")))
    });
    note_with(bundle, action, t)
}

/// A press of Export… (and of Try again): the export runs once; showing the page (`go`) never does.
fn export(s: &mut State) {
    s.settings.ask(Intent::SaveBundleAndWriteEmail);
    s.settings.drive.export_bundle();
    super::go(s, "DW-0790b");
}

fn up(s: &mut State) {
    super::go(s, "DW-0701");
}

/// The measures, as rows of one group: a sparkline and the value at the end (-16).
fn activity_rows(d: &Diagnostics, t: &Theme) -> Vec<El> {
    d.activity
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let figure = row()
                .key(format!("spark-{i}-box"))
                .center_y()
                .gap(sp::S12)
                .child(spark(&format!("spark-{i}"), &a.samples, t))
                .child(row().w(VALUE_W).justify_end().child(kit::label(
                    format!("spark-{i}-value"),
                    a.now.clone(),
                    VALUE,
                    t.text_tertiary,
                )));
            grow(
                &format!("row-diagnostics-{}", a.measure.title().to_lowercase()),
                Row::new(a.measure.icon(), a.measure.title(), End::Code(figure)),
                t,
            )
            .label(format!("{}, {}", a.measure.title(), a.now))
        })
        .collect()
}

/// The empty card under "App activity": nothing is measured yet.
fn activity_empty(t: &Theme) -> El {
    col()
        .key("group-diagnostics-activity")
        .w_full()
        .child(
            el().key("group-diagnostics-activity-title-box")
                .w_full()
                .px(grid::grid::GROUP_INSET)
                .pb(grid::grid::TITLE_TO_CARD)
                .child(
                    kit::label(
                        "group-diagnostics-activity-title",
                        "App activity",
                        grid::grid::GROUP_TITLE,
                        t.text,
                    )
                    .role("heading")
                    .level(2),
                ),
        )
        .child(empty_card(
            "activity-empty",
            &ic::ACTIVITY,
            "No measurements yet",
            "They appear about 2 seconds after this page opens, and stop when you leave it.",
            t,
        ))
}

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    // A state the render scenes hold (`scenes/diagnostics.rs`); the app itself never sets it.
    let d = ui
        .pages
        .diagnostics
        .shown
        .clone()
        .unwrap_or_else(|| ui.drive.diagnostics());
    let mut body: Vec<El> = Vec::new();

    let retry = matches!(d.bundle, Bundle::Failed(_))
        .then(|| controls::button(0, "Try again", None, Emphasis::Plain, t).on_press(export));
    // Buttons are numbered in the order the page draws them: the banner's comes first (Show in Finder is `btn-0`).
    let notice = match &d.bundle {
        Bundle::Failed(_) => note_with(&d.bundle, retry, t),
        _ => note(&d.bundle, 0, t),
    };
    body.extend(notice);
    // An export that ended (saved or not) is followed by the way to support that needs no email app: the email app a
    // press opened may have asked for an account, or a person may use webmail.
    match &d.bundle {
        Bundle::Saved { file, .. } => {
            body.push(support::block(8, 2, Topic::Problem, Some(file), ui.more.help.copied, t))
        }
        Bundle::Failed(_) => body.push(support::block(8, 2, Topic::Problem, None, ui.more.help.copied, t)),
        Bundle::None | Bundle::Saving => {}
    }

    if d.activity.is_empty() {
        body.push(activity_empty(t));
    } else {
        body.push(group(
            "group-diagnostics-activity",
            Some("App activity"),
            activity_rows(&d, t),
            Some(concat!("Beebeeb's own use of ", beebeeb_engine::device_word!(), ", sampled every 2 seconds while this page is open. Upload and download are the latest bandwidth sample, not a live rate.")),
            t,
        ));
    }

    // Export a support bundle, then the log file (LD-0087): where the rotating, redacted log lives, with Open folder.
    let saving = matches!(d.bundle, Bundle::Saving);
    let export_row = grow(
        "row-diagnostics-export",
        Row::new(
            &ic::BOX,
            "Export a support bundle",
            End::Button {
                label: if saving { "Saving".into() } else { "Export".into() },
                asks: true,
            },
        )
        .description(concat!(
            "A file on ",
            beebeeb_engine::device_word!(),
            ", then a draft to support"
        )),
        t,
    )
    .on_press(export);
    let log_row = if ui.pages.diagnostics.no_log || crate::log_file::dir().is_none() {
        grow(
            "row-diagnostics-log",
            Row::new(&ic::FOLDER, "Log file", End::Value("None".into()))
                .description("Beebeeb could not make its log folder, so nothing is written"),
            t,
        )
    } else {
        grow(
            "row-diagnostics-log",
            Row::new(
                &ic::FOLDER,
                "Log file",
                End::Button {
                    label: "Open folder".into(),
                    asks: false,
                },
            )
            .description("Two files of 5 MB at most, without sign-in tokens or file names"),
            t,
        )
        .on_press(|s: &mut State| s.settings.ask(Intent::Open("log-folder")))
    };
    body.push(group(
        "group-diagnostics-bundle",
        Some("Support bundle"),
        vec![export_row, log_row],
        Some(&bundle_says()),
        t,
    ));

    // Test connection speed stays hidden (DIA-08): the speed test is not drawn.
    body.push(group(
        "group-diagnostics-help",
        Some("Help"),
        vec![
            grow(
                "row-diagnostics-help",
                Row::new(
                    &ic::CHAT,
                    "Get help",
                    End::Button {
                        label: "Write".into(),
                        asks: true,
                    },
                )
                .description("Write to support, or copy its address"),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0782c")),
            grow(
                "row-diagnostics-report",
                Row::new(
                    &ic::INFO,
                    "Report a problem",
                    End::Button {
                        label: "Report".into(),
                        asks: true,
                    },
                )
                .description("Saves the bundle and opens an email"),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0782")),
        ],
        None,
        t,
    ));

    let overlay = match ui.dialog {
        Some(Dialog::GetHelp) => Some(get_help(ui, t)),
        _ => ui.toast.map(|words| notices::toast(0, words, t)),
    };
    let page = grid::page(
        Header::new("Diagnostics")
            .description(concat!(
                "What Beebeeb is doing on ",
                beebeeb_engine::device_word!(),
                ", and a file you can read before you send it to support."
            ))
            .back(Back {
                label: "General",
                go: up,
            }),
        body,
        t,
    );
    (page, overlay)
}

/// Close a dialog of this group: Done, Close, Cancel and Esc. Nothing says "Copied" the next time, and a toast that
/// the copy asked for (hidden behind the dialog while it was open) is not left for the page.
pub fn close(s: &mut State) {
    // A saved bundle holds the crash record: it is not attached to the next one. Closed after a failure, it stays.
    if matches!(s.settings.drive.diagnostics().bundle, Bundle::Saved { .. }) {
        s.settings.crash_record = None;
    }
    s.settings.dialog = None;
    s.settings.toast = None;
    support::reset(s);
}

/// What Get help says when Write email opened no email app.
pub const NOT_OPENED: &str =
    "Your email app didn't open. Copy the address and the message below and write from any email app or webmail.";

/// Get help's list and its first button: numbers the Diagnostics page under it does not use.
pub const GET_HELP_LIST: usize = 10;
pub const GET_HELP_BUTTONS: usize = 5;

/// Get help (fa2-support): the way to write to support. Write email opens a draft in the person's email app; the
/// address and the message can be copied for an email app that is not set up, or for webmail.
fn get_help(ui: &SettingsUi, t: &Theme) -> El {
    const WORDS: &str = "Write to support@beebeeb.io and say what you need. Beebeeb opens a draft in your email app, with the version of Beebeeb and of the system in it.";
    let at = WORDS.find(support::ADDRESS).unwrap_or(0);
    let address = at..at + support::ADDRESS.len();
    let mut body = vec![dialogs::para_rich(0, WORDS, std::slice::from_ref(&address), t).selectable(true)];
    if ui.more.help.not_opened {
        body.push(dialogs::caption(1, NOT_OPENED, t));
    }
    body.push(
        // Over the page: its own buttons are 0, 1 and 9, and its address block (after an export) is list 8 with the
        // buttons 2 and 3.
        support::block(
            GET_HELP_LIST,
            GET_HELP_BUTTONS + 2,
            Topic::Help,
            None,
            ui.more.help.copied,
            t,
        ),
    );
    let foot = vec![
        dialogs::button(GET_HELP_BUTTONS, "Write email", Weight::Primary, t)
            .default_button()
            .autofocus()
            .on_press(|s: &mut State| s.settings.ask(Intent::WriteToSupport)),
        dialogs::button(GET_HELP_BUTTONS + 1, "Close", Weight::Quiet, t).on_press(close),
    ];
    dialogs::dialog_scrolling("Get help", 460.0, "Get help", None, body, foot, t).modal(false, close)
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local {
    /// A state the render scenes show instead of the engine's (the failed export, no measurements).
    pub shown: Option<Diagnostics>,
    /// The scenes' no-log-folder state.
    pub no_log: bool,
}
