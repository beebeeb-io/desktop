//! Diagnostics (DW-0790): what Beebeeb is doing on this PC, and a support bundle a person can
//! read before sending it. State: the bundle is saved (DW-0790b), with the two other ways the
//! export can end (no email app opened; the file could not be saved).
//!
//! A page of General (General › Help › Diagnostics). Nothing is sent by Beebeeb: the person
//! attaches the file to the draft.

use crate::State;
use crate::engine_host::drive_settings::tools::Topic;
use crate::theme::icons_settings as ic;
use crate::theme::scale::{space as sp, text};
use crate::theme::tokens::Theme;
use crate::theme::tokens::radius as rad;
use crate::ui::kit;
use crate::ui::settings_controls::{self as controls, Emphasis};
use crate::ui::settings_dialog::{self as dialogs, Weight};
use crate::ui::settings_list::{self as lists, Item};
use crate::ui::settings_notice::{self as notices, NOTE};
use crate::ui::settings_shell as shell;
use crate::ui::view_state::{ViewState, view_state};
use rune::{El, Shape, Span, canvas, el, rich, row};

use super::drive::Control;
use super::{Dialog, Intent, SettingsUi, support};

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

/// The section of the bundle whose words start with the product's name, which keeps its capital in a sentence.
pub(super) const STARTS_WITH_THE_NAME: &str = "app";

/// A sentence's first letter in lower case, for a row of the list that goes on after a colon.
fn lower_first(words: &str) -> String {
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The sentences under Export…: made from the engine's own words for what the bundle holds, what is removed and what
/// stays (`support_bundle_api::{HOLDS, REMOVED, KEPT}`), so what the page says is what the file is: a test pins that
/// the words are the sections the writer writes.
pub fn bundle_says() -> String {
    use beebeeb_engine::app::support_bundle_api::{HOLDS, KEPT, REMOVED};
    let holds: Vec<String> = HOLDS
        .iter()
        .map(|(section, words)| {
            if *section == STARTS_WITH_THE_NAME {
                words.to_string()
            } else {
                lower_first(words)
            }
        })
        .collect();
    format!(
        "Saves a support bundle you can read before you send it: {}. {} are removed. {KEPT}",
        holds.join("; "),
        REMOVED.join("; "),
    )
}

/// What a note after an export says next (the page's banner and the dialog's note): the email app, and the way to
/// write to support without one.
pub const AFTER_SAVED_OPENED: &str = "Your email app is opening: attach the file to the draft. If it asks you to add an account, or you use webmail, write to support yourself, below.";
pub const AFTER_SAVED_NOT_OPENED: &str = "Your email app didn't open. Write to support yourself, below, and attach the file.";

/// 12px/400 mono on a 15px line: a measure's value (`.font-mono.t-sub`).
const VALUE: rune::TextStyle = text::MONO;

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

/// The note once an export ended (`.mk-banner`): where the file is and what happens next, or why there is no file.
/// `show`: the number of its "Show in File Explorer" button. Keys: `note-0`, `note-0-icon`, `note-0-text`,
/// `btn-<show>`.
pub fn note(bundle: &Bundle, show: usize, t: &Theme) -> Option<El> {
    let (icon, strong, rest, mono): (&'static rune::Icon, &str, String, Vec<String>) = match bundle {
        Bundle::None | Bundle::Saving => return None,
        Bundle::Saved {
            folder,
            file,
            draft_opened,
            ..
        } => (
            &ic::CHECK,
            "Support bundle saved.",
            if *draft_opened {
                AFTER_SAVED_OPENED.into()
            } else {
                AFTER_SAVED_NOT_OPENED.into()
            },
            vec![folder.clone(), file.clone()],
        ),
        Bundle::Failed(reason) => (
            &ic::WARN_CIRCLE,
            "Couldn't save the support bundle.",
            reason.clone(),
            Vec::new(),
        ),
    };
    // One text, as the board's: the strong sentence, "Saved to", the folder and the file each
    // on a line of their own in mono, then what happens next.
    let mut words = strong.to_string();
    let mut spans = vec![Span::new(0, strong.len()).weight(600.0).color(t.text)];
    if !mono.is_empty() {
        words.push_str(" Saved to");
        for line in &mono {
            words.push('\n');
            let from = words.len();
            words.push_str(line);
            spans.push(Span::new(from, words.len()).mono());
        }
        words.push('\n');
    } else {
        words.push(' ');
    }
    words.push_str(&rest);
    kit::note_text("note-0-text", "note-0-text", &words, NOTE, t.text_secondary);
    let mut line = row()
        .key("note-0")
        .role("status")
        .label(words.replace('\n', " "))
        .w_full()
        .center_y()
        .gap(sp::S10)
        .py(sp::S9)
        .pl(12.0)
        .pr(10.0)
        .radius(rad::LG)
        .fill(t.text.alpha(0.06))
        .child(kit::glyph("note-0-icon", icon, 16.0, t.text_secondary))
        .child(
            rich(words, spans)
                .key("note-0-text")
                .font(NOTE)
                .color(t.text_secondary)
                .grow(1.0)
                .min_w(0.0),
        );
    if matches!(bundle, Bundle::Saved { .. }) {
        line = line.child(
            controls::button(show, concat!("Show in ", beebeeb_engine::file_manager!()), None, Emphasis::Plain, t)
                .on_press(|s: &mut State| s.settings.ask(Intent::Open("support-bundle"))),
        );
    }
    Some(line)
}

/// The banner over the page once an export ended: [`note`] in its margin. Keys: `note-0-margin`, and the note's.
fn banner(bundle: &Bundle, t: &Theme) -> Option<El> {
    note(bundle, 0, t).map(|line| el().key("note-0-margin").w_full().pt(10.0).px(sp::S14).child(line))
}

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let d = ui.drive.diagnostics();
    let mut children = vec![
        shell::crumb("General", t, |s: &mut State| super::go(s, "DW-0701")),
        shell::heading(
            "Diagnostics",
            Some(concat!("What Beebeeb is doing on ", beebeeb_engine::device_word!(), ", and a file you can read before you send it to support.")),
            t,
        ),
    ];
    let note = banner(&d.bundle, t);
    // Buttons are numbered in the order the page draws them: the banner's comes first.
    let export = usize::from(matches!(d.bundle, Bundle::Saved { .. }));
    children.extend(note);
    // An export that ended (saved or not) is followed by the way to support that needs no email app: the email app a
    // press opened may have asked for an account, or a person may use webmail.
    match &d.bundle {
        Bundle::Saved { file, .. } => children.push(support::block(
            8,
            2,
            Topic::Problem,
            Some(file),
            ui.more.help.copied,
            t,
        )),
        Bundle::Failed(_) => children.push(support::block(8, 2, Topic::Problem, None, ui.more.help.copied, t)),
        Bundle::None | Bundle::Saving => {}
    }

    if !d.activity.is_empty() {
        let rows = d
            .activity
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let mut it = Item::new(Some(a.measure.icon()), a.measure.title());
                if i > 0 {
                    it = it.ruled();
                }
                let figure = row()
                    .key(format!("spark-{i}-box"))
                    .center_y()
                    .gap(sp::S12)
                    .child(spark(&format!("spark-{i}"), &a.samples, t))
                    .child(kit::label(
                        format!("spark-{i}-value"),
                        a.now.clone(),
                        VALUE,
                        t.text_tertiary,
                    ));
                lists::item_with(0, i, &it, vec![figure], t).label(format!("{}, {}", a.measure.title(), a.now))
            })
            .collect();
        children.push(lists::list(
            0,
            Some("App activity"),
            rows,
            Some(concat!("Beebeeb's own use of ", beebeeb_engine::device_word!(), ", sampled every 2 seconds while this page is open. Upload and download are the latest bandwidth sample, not a live rate.")),
            t,
        ));
    }

    if d.activity.is_empty() {
        // The sampler fills this about 2 seconds after the page opens: said, with what will show.
        children.push(lists::list(
            0,
            Some("App activity"),
            vec![view_state(
                ViewState::Empty {
                    key: "activity-empty",
                    icon: &ic::GAUGE,
                    title: "No measurements yet",
                    body: "CPU, memory, upload and download appear here about 2 seconds after this page opens, and stop when you leave it.",
                    action: None,
                },
                t,
            )],
            None,
            t,
        ));
    }

    // The log file (LD-0087): where the rotating, redacted log lives, with Open folder.
    let log_row = match crate::log_file::dir() {
        Some(dir) => lists::item_with(
            3,
            0,
            &Item::new(Some(&ic::BOX), "Log file").sub(format!(
                "{} in {}. Kept to two files of 5 MB; sign-in tokens and file names are removed.",
                crate::log_file::FILE_NAME,
                dir.display()
            )),
            vec![
                controls::button(9, "Open folder", None, Emphasis::Plain, t)
                    .on_press(|s: &mut State| s.settings.ask(Intent::Open("log-folder"))),
            ],
            t,
        ),
        None => lists::item(
            3,
            0,
            &Item::new(Some(&ic::WARN_CIRCLE), concat!("No log file on ", beebeeb_engine::device_word!()))
                .sub("Beebeeb could not make its log folder when it started, so nothing is being written."),
            t,
        ),
    };
    children.push(lists::list(3, Some("Log file"), vec![log_row], None, t));

    children.push(lists::list(
        1,
        Some("Support bundle"),
        vec![lists::item_with(
            1,
            0,
            &Item::new(Some(&ic::BOX), "Export a support bundle").sub(concat!("A file on ", beebeeb_engine::device_word!(), ", then a draft to support")),
            vec![
                controls::button(export, "Export…", None, Emphasis::Plain, t).on_press(|s: &mut State| {
                    s.settings.ask(Intent::SaveBundleAndWriteEmail);
                    // The press exports, once; showing the page (`go`) never does.
                    s.settings.drive.export_bundle();
                    super::go(s, "DW-0790b");
                }),
            ],
            t,
        )],
        Some(&bundle_says()),
        t,
    ));

    let mut help = Vec::new();
    if ui.drive.shows(Control::SpeedTest) {
        help.push(
            lists::item(
                2,
                0,
                &Item::new(Some(&ic::GAUGE), "Test connection speed")
                    .sub("In Bandwidth")
                    .opens(),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0785")),
        );
    }
    help.extend([
        lists::item(
            2,
            1,
            &Item::new(Some(&ic::CHAT), "Get help")
                .sub("Write to support, or copy its address")
                .opens(),
            t,
        )
        .on_press(|s: &mut State| super::go(s, "DW-0782c")),
        lists::item(2, 2, &Item::new(Some(&ic::INFO), "Report a problem").opens(), t)
            .on_press(|s: &mut State| super::go(s, "DW-0782")),
    ]);
    children.push(lists::roving_list(2, Some("Help"), help, None, t));
    let overlay = match ui.dialog {
        Some(Dialog::GetHelp) => Some(get_help(ui, t)),
        _ => ui.toast.map(|words| notices::toast(0, words, t)),
    };
    (shell::pane(children, t), overlay)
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
pub const NOT_OPENED: &str = "Your email app didn't open. Copy the address and the message below and write from any email app or webmail.";

/// Get help's list and its first button: numbers the Diagnostics page under it does not use.
pub const GET_HELP_LIST: usize = 10;
pub const GET_HELP_BUTTONS: usize = 5;

/// Get help (fa2-support): the way to write to support. Write email opens a draft in the person's email app; the
/// address and the message can be copied for an email app that is not set up, or for webmail.
fn get_help(ui: &SettingsUi, t: &Theme) -> El {
    const WORDS: &str = "Write to support@beebeeb.io and say what you need. Beebeeb opens a draft in your email app, with the version of Beebeeb and of the system in it. Support sees the address you send it from, as with any email.";
    let at = WORDS.find(support::ADDRESS).unwrap_or(0);
    let address = at..at + support::ADDRESS.len();
    let mut body = vec![dialogs::para_rich(0, WORDS, std::slice::from_ref(&address), t).selectable(true)];
    if ui.more.help.not_opened {
        body.push(dialogs::caption(1, NOT_OPENED, t));
    }
    body.push(
        // Over the page: its own buttons are 0, 1 and 9, and its address block (after an export) is list 8 with the
        // buttons 2 and 3.
        support::block(GET_HELP_LIST, GET_HELP_BUTTONS + 2, Topic::Help, None, ui.more.help.copied, t),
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
pub struct Local;
