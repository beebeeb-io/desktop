//! What Backups draws, on the settings kit of variant A (`design/desktop-settings-2026-12/A-backups-*`): the page
//! (status card, "Couldn't back up N items", This Mac / This PC, Skipped folders, Other devices), one device's backup,
//! what could not back up, and the dialogs (stop backing up, move to Trash, delete a backup). Every row ends with
//! exactly one thing (an arrow, a switch, a button, a value) at -16; a row that does something is ONE control.
//!
//! Mail Backup's row is not drawn (BKP-11): its page and dialogs stay in `mail_view.rs` and open only where a source
//! answers for them.

use rune::{col, el, row, Cx, El};

use super::source::{
    Backed, BackupsSource, Device, DeviceKind, FileKind, Folder, MovedFolder, NotBackedUp, Part, Status,
};
use super::{mail_view, BackupsUi, Dialog, Page};
use crate::frames::settings;
use crate::shell::{placeholder, registry};
use crate::theme::icons as drive_icons;
use crate::theme::icons_settings as ic;
use crate::theme::tokens::{self, Theme};
use crate::ui::account_form::{self, Field};
use crate::ui::backups_kit as bk;
use crate::ui::button::{self, ButtonState, Variant};
use crate::ui::settings_grid::{
    self as grid, buttons_under, empty_card, group, notice, page, row as grid_row, skeleton, summary, Back, End,
    Header, Notice, NoticeTone, Row, SkelGroup, Summary,
};
use crate::ui::skin::{self, Skin};
use crate::ui::{caption, settings_shell as shell};
use crate::State;
use std::cell::Cell;

thread_local! {
    /// Renders only (`scenes.rs`, A-backups-offline): draw the page as for a source that cannot reach Beebeeb. Per
    /// thread, so a test that sets it cannot change another's page.
    static RENDER_OFFLINE: Cell<bool> = const { Cell::new(false) };
}

/// A scene's switch for [`RENDER_OFFLINE`].
pub(super) fn render_as_offline(on: bool) {
    RENDER_OFFLINE.with(|c| c.set(on));
}

fn offline() -> bool {
    RENDER_OFFLINE.with(Cell::get)
}

/// `1820` as "1,820".
pub(crate) fn thousands(n: impl Into<u64>) -> String {
    let digits = n.into().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The settings sidebar with Backups selected: the shared list; Backups itself goes back to the
/// section's own page, the rest through `settings::go`, which keeps the shell's route in step.
fn sidebar(s: &State, t: &Theme) -> El {
    fn go(s: &mut State, frame: &'static str) {
        if frame == "DW-0737" {
            s.backups.show(Page::Section);
        } else {
            settings::go(s, frame);
        }
    }
    shell::app_sidebar(
        crate::shell::app::SettingsPage::Backups,
        crate::frames::account::head(s),
        shell::SearchField::of(&s.settings.search),
        go,
        t,
    )
}

/// A button of the page (the summary card's, the one under a card): 28 high.
fn page_button(key: &str, label: &str, main: bool, t: &Theme) -> El {
    button::button(
        button::keys(key),
        label,
        None,
        if main { Variant::Primary } else { Variant::Secondary },
        button::Size::Md,
        ButtonState::Enabled,
        t,
    )
}

fn try_again_button(key: &str, t: &Theme) -> El {
    page_button(key, "Try again", false, t)
}

/// The status card: "Backed up" with Back up now, a backup running with its bar, or a state the engine says in words.
fn status_card(status: &Status, t: &Theme) -> El {
    match status {
        Status::AllBackedUp { last, from_this_pc } => {
            // A source that has no count of the files says nothing of them (never "from this PC" with nothing before it).
            let words = if from_this_pc.is_empty() {
                format!("Last backup {last}")
            } else {
                format!(
                    concat!("Last backup {} \u{00B7} {} from ", beebeeb_engine::device_word!()),
                    last, from_this_pc
                )
            };
            summary(
                "summary-backups",
                Summary {
                    symbol: &ic::CHECK,
                    title: "Backed up".into(),
                    line: words,
                    button: Some(
                        page_button("backups-back-up-now", "Back up now", false, t)
                            .on_press(|s: &mut State| s.backups.back_up_now()),
                    ),
                },
                t,
            )
        }
        Status::Plain { title, sub, can_run } => summary(
            "summary-backups",
            Summary {
                symbol: &ic::SYNC,
                title: title.clone(),
                line: sub.clone(),
                button: can_run.then(|| {
                    page_button("backups-back-up-now", "Back up now", false, t)
                        .on_press(|s: &mut State| s.backups.back_up_now())
                }),
            },
            t,
        ),
        Status::Running {
            folder,
            done,
            total,
            minutes_left,
            first,
        } => {
            let mut words = format!(
                "{} of {} files \u{00B7} about {minutes_left} min left",
                thousands(*done),
                thousands(*total)
            );
            if *first {
                words.push_str(" \u{00B7} the first backup takes longest");
            }
            // Whole per cents, as the board draws 612 of 1,820 at 34 %.
            let percent = if *total == 0 {
                0.0
            } else {
                (f64::from(*done) * 100.0 / f64::from(*total)).round()
            };
            bk::running_card(
                "summary-backups",
                &ic::SYNC,
                &format!("Backing up {folder}"),
                &words,
                percent as f32 / 100.0,
                &format!("Backing up {folder}, {percent:.0} per cent"),
                t,
            )
        }
    }
}

/// "skips 3 folders: build output, caches, .git": what a backup leaves out, named by kind (not "build folders": caches and
/// .git are not build output). Without the kinds, only the count.
pub(super) fn skips_words(n: u64, kinds: &[&str]) -> String {
    let mut words = format!("skips {} {}", thousands(n), if n == 1 { "folder" } else { "folders" });
    if !kinds.is_empty() {
        words.push_str(": ");
        words.push_str(&kinds.join(", "));
    }
    words
}

/// One folder a backup skipped, as Backups lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRow {
    pub path: String,
    /// The rule in words ("node_modules", "target beside Cargo.toml").
    pub rule: String,
}

/// A folder's second line: "12,400 files · 3.1 GB · skips 41 build folders · chosen by you · Today, 09:30". The
/// engine's last scan (LD-130) gives the first three; without one, only what is known, one separator between the
/// parts (0 is not a count).
pub(super) fn folder_sub(folder: &Folder, last: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(scan) = folder.scan {
        parts.push(format!(
            "{} {}",
            thousands(scan.files),
            if scan.files == 1 { "file" } else { "files" }
        ));
        parts.push(crate::frames::viewers::source::size_words(scan.bytes));
        if scan.skipped_folders > 0 {
            let n = scan.skipped_folders;
            parts.push(skips_words(n, &[]));
        }
    } else {
        if folder.items > 0 || !folder.size.is_empty() {
            let noun = if folder.items == 1 { "item" } else { "items" };
            parts.push(format!("{} {noun}", thousands(folder.items)));
        }
        if !folder.size.is_empty() {
            parts.push(folder.size.clone());
        }
    }
    if folder.chosen_by_you {
        parts.push("chosen by you".to_string());
    }
    parts.push(last.to_string());
    parts.join(" \u{00B7} ")
}

/// What a device row and page say for a device whose status file this PC cannot read.
pub(super) const CANT_READ: &str = "Can't read this device's backup.";
/// Why, and what to do, in plain words.
pub(super) const CANT_READ_WHY: &str = concat!(
    "Its backup details haven't reached ",
    beebeeb_engine::device_word!(),
    ". Open Beebeeb on that device so it backs up again, or delete this backup if you no longer use it."
);
/// The device row's short form of the same.
const CANT_READ_ROW: &str = "Can't read this device's backup. Open Beebeeb on it to fix.";
/// Why a device that may be this PC's own backup has no "Delete this backup" (the engine refuses it too).
pub(super) const MAY_BE_THIS_PC: &str = concat!(
    "This may be ",
    beebeeb_engine::device_word!(),
    "'s own backup, so it can't be deleted from ",
    beebeeb_engine::device_word!(),
    "."
);

fn device_icon(kind: DeviceKind) -> &'static rune::Icon {
    match kind {
        DeviceKind::Phone => &ic::PHONE,
        DeviceKind::Tablet => &ic::TABLET,
        DeviceKind::Computer | DeviceKind::Unknown => &ic::LAPTOP,
    }
}

/// "12,418 photos", "2 folders", or that it cannot be read.
fn backed_words(backed: Backed) -> String {
    match backed {
        Backed::Photos(n) => format!("{} photos", thousands(n)),
        Backed::Folders(1) => "1 folder".to_string(),
        Backed::Folders(n) => format!("{} folders", thousands(n)),
        Backed::Unreadable => CANT_READ.to_string(),
    }
}

/// What may put a deleted backup back: the device itself, while its backup is on.
fn backs_up_again(device: &Device) -> String {
    match device.kind {
        DeviceKind::Phone | DeviceKind::Tablet => format!(
            "Photos still on the {} may back up again unless backup is off there.",
            device.model
        ),
        DeviceKind::Computer => format!("{} may back it up again unless backup is off there.", device.name),
        DeviceKind::Unknown => "The device may back it up again unless backup is off there.".to_string(),
    }
}

/// A group title over a card of its own (the empty card has no rows to give `group`).
fn titled_card(key: &str, title: &str, card: El, t: &Theme) -> El {
    col()
        .key(key.to_string())
        .w_full()
        .child(
            el().key(format!("{key}-title"))
                .w_full()
                .px(grid::grid::GROUP_INSET)
                .pb(grid::grid::TITLE_TO_CARD)
                .child(crate::ui::kit::label(
                    format!("{key}-title-text"),
                    title,
                    grid::grid::GROUP_TITLE,
                    t.text,
                )),
        )
        .child(card)
}

/// One folder: a chosen one ends with Remove… (it asks first), a known folder with its switch.
fn folder_row(folder: &Folder, t: &Theme) -> El {
    let last = folder
        .last_backup
        .clone()
        .unwrap_or_else(|| if folder.on { "waiting to back up" } else { "off" }.into());
    let r = Row::new(
        &ic::FOLDER,
        folder.name.clone(),
        if folder.chosen_by_you {
            End::Button {
                label: "Remove".into(),
                asks: true,
            }
        } else {
            End::Switch {
                on: folder.on,
                enabled: true,
            }
        },
    )
    .description(folder_sub(folder, &last));
    let key = format!("row-backups-folder-{}", shell::slug(&folder.id));
    let id = folder.id.clone();
    if folder.chosen_by_you {
        grid_row(&key, r, t).on_press(move |s: &mut State| s.backups.ask_stop_folder(&id))
    } else {
        grid_row(&key, r, t).on_press(move |s: &mut State| s.backups.toggle_folder(&id))
    }
}

/// Where a folder is that was not moved, as a person would say it.
const OLD_PLACE: &str = "its old place";

/// Which of its two places a moved folder is backed up from: one row for each, and what is so until then. Only the
/// button is the answer, not the row. Asked again, the answer that stands can be kept.
fn moved_question(folder: &MovedFolder, t: &Theme) -> El {
    let slug = shell::slug(&folder.id);
    let choice = |now: bool, title: String, words: String| {
        let key = format!("row-backups-moved-{slug}-{}", if now { "now" } else { "default" });
        let button = format!("{key}-choose");
        let id = folder.id.clone();
        let end = if folder.asked {
            End::Value("Saving\u{2026}".into())
        } else if folder.answer == Some(now) {
            End::OwnButton(
                page_button(&button, "Keep this one", false, t)
                    .on_press(|s: &mut State| s.backups.ask_moved_again(None)),
            )
        } else {
            End::OwnButton(
                page_button(&button, "Back up this one", false, t)
                    .on_press(move |s: &mut State| s.backups.choose_moved(&id, now)),
            )
        };
        grid_row(&key, Row::new(&ic::FOLDER, title, end).description(words), t)
    };
    let until = if folder.answer.is_none() {
        "It isn't backed up until you choose. "
    } else {
        ""
    };
    let (moved, note) = if folder.by_onedrive {
        (
            format!("{} in OneDrive", folder.name),
            format!(
                "OneDrive has moved your {} folder. {until}Beebeeb only reads it: files that are only online in OneDrive stay there and aren't backed up.",
                folder.name
            ),
        )
    } else {
        (
            format!("{} where it is now", folder.name),
            format!(
                "Your {} folder has moved. {until}Beebeeb only reads it.",
                folder.name
            ),
        )
    };
    group(
        &format!("group-backups-moved-{slug}"),
        Some(&format!("Which {} folder do you want to back up?", folder.name)),
        vec![
            choice(true, moved, format!("Where your files are \u{00B7} {}", folder.now)),
            choice(false, format!("{} in {OLD_PLACE}", folder.name), folder.default.clone()),
        ],
        Some(&note),
        t,
    )
}

/// A moved folder whose answer is given: which one is backed up, and a way to change that.
fn moved_row(folder: &MovedFolder, now: bool, t: &Theme) -> El {
    let (from, path) = match (now, folder.by_onedrive) {
        (true, true) => ("OneDrive", &folder.now),
        (true, false) => ("where it is now", &folder.now),
        (false, _) => (OLD_PLACE, &folder.default),
    };
    let end = if folder.asked {
        End::Value("Saving\u{2026}".into())
    } else {
        End::Button {
            label: "Change".into(),
            asks: true,
        }
    };
    let row = grid_row(
        &format!("row-backups-moved-{}", shell::slug(&folder.id)),
        Row::new(&ic::FOLDER, folder.name.clone(), end)
            .description(format!("Backed up from {from} \u{00B7} {path}")),
        t,
    );
    if folder.asked {
        return row;
    }
    let id = folder.id.clone();
    row.on_press(move |s: &mut State| s.backups.ask_moved_again(Some(&id)))
}

/// What the source refused to do a moment ago.
fn said_notice((words, sub): (&str, &str), t: &Theme) -> El {
    notice(
        "notice-backups-said",
        Notice {
            tone: NoticeTone::Error,
            text: format!("{words} {sub}"),
            action: None,
        },
        t,
    )
}

fn device_row(device: &Device, t: &Theme) -> El {
    let when = match (&device.last_backup, device.signed_in) {
        (_, Some(false)) => "Not signed in".to_string(),
        (Some(last), _) => last.clone(),
        (None, _) => String::new(),
    };
    let mut sub = if device.backed == Backed::Unreadable {
        CANT_READ_ROW.to_string()
    } else {
        backed_words(device.backed)
    };
    if !when.is_empty() && device.backed != Backed::Unreadable {
        sub = format!("{sub} \u{00B7} {when}");
    }
    let id = device.id.clone();
    grid_row(
        &format!("row-backups-device-{}", shell::slug(&device.id)),
        Row::new(device_icon(device.kind), device.name.clone(), End::Arrow(None)).description(sub),
        t,
    )
    .on_press(move |s: &mut State| s.backups.show(Page::Device(id.clone())))
}

/// The page's loading shape: the status card, then two groups.
const SHAPE: [SkelGroup; 3] = [
    SkelGroup { title: false, rows: 1 },
    SkelGroup { title: false, rows: 2 },
    SkelGroup { title: false, rows: 3 },
];

const DESCRIPTION: &str = concat!(
    "Copies of folders on ",
    beebeeb_engine::device_word!(),
    ", and what your other devices back up."
);

/// The page's header and body. `said`: what the source refused to do a moment ago (a folder that did not switch, a
/// delete that was not done), above the first card.
fn section(
    ui: &BackupsUi,
    source: &dyn BackupsSource,
    said: Option<(&str, &str)>,
    t: &Theme,
) -> (Header<'static>, Vec<El>) {
    let header = Header::new("Backups").description(DESCRIPTION);
    // Nothing is drawn as read before the engine answered: the loading state, then the answer or why there is none.
    if source.loading() {
        return (header, vec![skeleton(&SHAPE, t)]);
    }
    let refusal = source.refusal();
    let folders = source.folders();
    let mut body: Vec<El> = Vec::new();
    body.extend(said.map(|said| said_notice(said, t)));
    let failed_read = refusal.is_some() && folders.is_empty();
    if failed_read {
        let retry = try_again_button("backups-failed-retry", t).on_press(|s: &mut State| s.backups.read_again());
        body.push(summary(
            "summary-backups-failed",
            Summary {
                symbol: &ic::WARN_CIRCLE,
                title: concat!("Couldn't read ", beebeeb_engine::device_word!(), "'s backup").into(),
                line: refusal.unwrap_or_default().into(),
                button: Some(retry),
            },
            t,
        ));
    } else if offline() || source.offline() {
        let retry = try_again_button("backups-offline-retry", t).on_press(|s: &mut State| s.backups.read_again());
        body.push(summary(
            "summary-backups-offline",
            Summary {
                symbol: &ic::CLOUD,
                title: "Can't reach Beebeeb".into(),
                line: "Backups start again by themselves when the connection is back.".into(),
                button: Some(retry),
            },
            t,
        ));
    } else {
        // The frame has no status card when no folder is backed up (its words, "Nothing is backing up", are the engine's).
        if source.wired(Part::Status) && !folders.is_empty() {
            body.push(status_card(&source.status(), t));
        }
        if let Some(words) = refusal {
            body.push(notice(
                "notice-backups-refused",
                Notice {
                    tone: NoticeTone::Error,
                    text: format!("{words} What is shown below was read before."),
                    action: None,
                },
                t,
            ));
        }
    }

    let failures = if source.wired(Part::NotBackedUp) && !failed_read {
        source.not_backed_up_count()
    } else {
        0
    };
    if failures > 0 {
        let title = if failures == 1 {
            "Couldn't back up 1 item".to_string()
        } else {
            format!("Couldn't back up {} items", thousands(failures))
        };
        body.push(group(
            "group-backups-failed",
            None,
            vec![grid_row(
                "row-backups-failed",
                Row::new(&ic::WARN_CIRCLE, title, End::Arrow(None)).description(if source.all_else_backed_up() {
                    "Everything else is backed up"
                } else {
                    "See which, and why"
                }),
                t,
            )
            .on_press(|s: &mut State| s.backups.show(Page::Failures))],
            None,
            t,
        ));
    }

    // The frames have no such question (0.8 asked it): the page's own rows, above the folders.
    let moved = if failed_read { Vec::new() } else { source.moved_folders() };
    body.extend(moved.iter().filter(|folder| folder.answer.is_none()).map(|folder| moved_question(folder, t)));

    if !failed_read {
        let this = beebeeb_engine::device_word_cap!();
        if folders.is_empty() {
            body.push(titled_card(
                "group-backups-this-device",
                this,
                empty_card(
                    "backups-empty",
                    &drive_icons::BACKUPS,
                    "No folders are backed up",
                    if source.wired(Part::AddFolder) {
                        "Choose a folder with Add a folder\u{2026} and Beebeeb copies it here."
                    } else {
                        concat!(
                            beebeeb_engine::device_word_cap!(),
                            " has none of the folders Beebeeb backs up."
                        )
                    },
                    t,
                ),
                t,
            ));
        } else {
            let rows: Vec<El> = folders.iter().map(|f| folder_row(f, t)).collect();
            let root = source.root();
            body.push(group(
                "group-backups-this-device",
                Some(this),
                rows,
                Some(&format!(
                    concat!(
                        "They stay where they are; Beebeeb copies them into Backups \u{203A} {}. Deleting a file from ",
                        beebeeb_engine::device_word!(),
                        " keeps its backup."
                    ),
                    root.device_folder
                )),
                t,
            ));
        }
        // The moved folders the person answered for: which one is backed up stays in sight and can be changed.
        let answered: Vec<El> = moved
            .iter()
            .filter(|folder| !ui.asks_again(&folder.id))
            .filter_map(|folder| Some(moved_row(folder, folder.answer?, t)))
            .collect();
        if !answered.is_empty() {
            body.push(group("group-backups-moved", Some("Moved folders"), answered, None, t));
        }
        let again = moved.iter().filter(|folder| folder.answer.is_some() && ui.asks_again(&folder.id));
        body.extend(again.map(|folder| moved_question(folder, t)));
        // "Add a folder" is drawn only where a source adds one (the engine's settings hold the six known folders only).
        if source.wired(Part::AddFolder) {
            // Only where OneDrive's folder backup is on: it moves these folders into the OneDrive folder.
            if source.onedrive_folder_backup_on() {
                body.push(notice(
                    "notice-backups-onedrive",
                    Notice {
                        tone: NoticeTone::Grey,
                        text: "OneDrive may back up Desktop, Documents and Pictures too. With OneDrive's folder backup on, these folders live in the OneDrive folder: add it with Add a folder\u{2026} to back it up.".into(),
                        action: None,
                    },
                    t,
                ));
            }
            body.push(buttons_under(
                "backups-add-folder-row",
                page_button("backups-add-folder", "Add a folder\u{2026}", folders.is_empty(), t)
                    .on_press(|s: &mut State| s.backups.add_folder()),
                Vec::new(),
                t,
            ));
        }
        let skipped = source.skipped();
        if !skipped.is_empty() {
            let rows: Vec<El> = skipped
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let path = r.path.clone();
                    grid_row(
                        &format!("row-backups-skipped-{i}"),
                        Row::new(
                            &ic::FOLDER,
                            r.path.clone(),
                            End::Button {
                                label: "Back this up anyway".into(),
                                asks: false,
                            },
                        )
                        .description(r.rule.clone()),
                        t,
                    )
                    .on_press(move |s: &mut State| s.backups.allow_skipped(&path))
                })
                .collect();
            body.push(group("group-backups-skipped", Some("Skipped folders"), rows, None, t));
        }
    }

    let (devices, note, failed) = if source.wired(Part::Devices) {
        (source.devices(), source.devices_note(), source.devices_failed())
    } else {
        (Vec::new(), None, false)
    };
    if source.wired(Part::Devices) {
        if failed && devices.is_empty() {
            // Could not be read and nothing older is held: the failed state with Try again.
            body.push(group(
                "group-backups-devices",
                Some("Other devices"),
                vec![grid_row(
                    "row-backups-devices-failed",
                    Row::new(
                        &ic::WARN_CIRCLE,
                        "Couldn't read your other devices",
                        End::Button {
                            label: "Try again".into(),
                            asks: false,
                        },
                    )
                    .description("The list could not be read just now"),
                    t,
                )
                .on_press(|s: &mut State| s.backups.read_again())],
                None,
                t,
            ));
        } else if devices.is_empty() {
            match note {
                // Still reading, or why there is no list: said in the list's place.
                Some(note) => body.push(group(
                    "group-backups-devices",
                    Some("Other devices"),
                    vec![grid_row(
                        "row-backups-devices-note",
                        Row::new(&ic::PHONE, note, End::None),
                        t,
                    )],
                    None,
                    t,
                )),
                None => body.push(titled_card(
                    "group-backups-devices",
                    "Other devices",
                    empty_card(
                        "backups-devices-empty",
                        &ic::PHONE,
                        "No other devices",
                        "When Beebeeb on your phone backs up photos, it shows up here.",
                        t,
                    ),
                    t,
                )),
            }
        } else {
            let rows: Vec<El> = devices.iter().map(|d| device_row(d, t)).collect();
            body.push(group("group-backups-devices", Some("Other devices"), rows, note, t));
            if failed {
                // The older list stays; Try again reads it again.
                body.push(buttons_under(
                    "backups-devices-retry-row",
                    try_again_button("backups-devices-retry", t).on_press(|s: &mut State| s.backups.read_again()),
                    Vec::new(),
                    t,
                ));
            }
        }
    }
    (header, body)
}

const UP: Back = Back {
    label: "Backups",
    go: |s| s.backups.show(Page::Section),
};

/// DW-0739: another device's backup. `links`: the source answers for "Open in Photos" and "Open in Files".
fn device_page<'a>(device: &'a Device, links: bool, t: &Theme) -> (Header<'a>, Vec<El>) {
    let header = Header::new(&device.name)
        .description("What this device backed up to Beebeeb.")
        .back(UP);
    let unreadable = device.backed == Backed::Unreadable;
    let mut body: Vec<El> = Vec::new();
    if unreadable {
        body.push(notice(
            "notice-backups-device-unreadable",
            Notice {
                tone: NoticeTone::Error,
                text: format!("{CANT_READ} {CANT_READ_WHY}"),
                action: None,
            },
            t,
        ));
    } else {
        let backed_up = match &device.size {
            Some(size) => format!("{} \u{00B7} {size}", backed_words(device.backed)),
            None => backed_words(device.backed),
        };
        let mut rows = vec![grid_row(
            "row-backups-backed-up",
            Row::new(&ic::IMAGE, "Backed up", End::Value(backed_up)),
            t,
        )];
        if let Some(last) = &device.last_backup {
            rows.push(grid_row(
                "row-backups-last-backup",
                Row::new(&ic::CLOCK, "Last backup", End::Value(last.clone())),
                t,
            ));
        }
        // Whether another device is signed in is not known on this PC (no server part says it): no Status then.
        if let Some(signed_in) = device.signed_in {
            rows.push(grid_row(
                "row-backups-status",
                Row::new(
                    device_icon(device.kind),
                    "Status",
                    End::Value(if signed_in { "Signed in" } else { "Not signed in" }.into()),
                ),
                t,
            ));
        }
        body.push(group("group-backups-facts", None, rows, None, t));
    }
    if let (true, Some(signed_in)) = (unreadable, device.signed_in) {
        body.push(group(
            "group-backups-facts",
            None,
            vec![grid_row(
                "row-backups-status",
                Row::new(
                    device_icon(device.kind),
                    "Status",
                    End::Value(if signed_in { "Signed in" } else { "Not signed in" }.into()),
                ),
                t,
            )],
            None,
            t,
        ));
    }
    let (photos, files, delete) = (device.id.clone(), device.id.clone(), device.id.clone());
    if links {
        body.push(group(
            "group-backups-see",
            Some("See it"),
            vec![
                grid_row(
                    "row-backups-open-photos",
                    Row::new(&ic::IMAGE, "Open in Photos", End::External),
                    t,
                )
                .on_press(move |s: &mut State| s.backups.open_in_photos(&photos)),
                grid_row(
                    "row-backups-open-files",
                    Row::new(&ic::FOLDER, "Open in Files", End::External),
                    t,
                )
                .on_press(move |s: &mut State| s.backups.open_in_files(&files)),
            ],
            None,
            t,
        ));
    }
    // A folder that may be this PC's own (no layout names this PC's yet): never offered for delete, and said why.
    if !device.deletable {
        body.push(group(
            "group-backups-delete",
            None,
            vec![grid_row(
                "row-backups-delete",
                Row::new(&ic::TRASH, "Can't delete this backup here", End::None),
                t,
            )],
            Some(MAY_BE_THIS_PC),
            t,
        ));
        return (header, body);
    }
    body.push(group(
        "group-backups-delete",
        None,
        vec![grid_row(
            "row-backups-delete",
            Row::new(
                &ic::TRASH,
                "Delete this backup",
                End::Button {
                    label: "Delete".into(),
                    asks: true,
                },
            )
            .description("Moves these copies to Trash for all your devices")
            .danger(),
            t,
        )
        .on_press(move |s: &mut State| s.backups.ask_delete_device(&delete))],
        Some(&backs_up_again(device)),
        t,
    ));
    (header, body)
}

/// DW-0741: what could not back up, and what never does.
fn failures_page(
    source: &dyn BackupsSource,
    said: Option<(&str, &str)>,
    t: &Theme,
) -> (Header<'static>, Vec<El>) {
    let all = source.not_backed_up();
    let failed: Vec<&NotBackedUp> = all.iter().filter(|f| !f.excluded).collect();
    let excluded: Vec<&NotBackedUp> = all.iter().filter(|f| f.excluded).collect();
    let mut header = Header::new("Couldn't back up").back(UP);
    if !all.is_empty() {
        header = header.description(source.not_backed_up_words());
    }
    let mut body: Vec<El> = Vec::new();
    body.extend(said.map(|said| said_notice(said, t)));
    if all.is_empty() {
        body.push(notice(
            "notice-backups-trying",
            Notice {
                tone: NoticeTone::Grey,
                text: "Nothing is listed now. What still can't be backed up comes back here.".into(),
                action: None,
            },
            t,
        ));
    }
    if !failed.is_empty() {
        let rows: Vec<El> = failed
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let id = f.id.clone();
                grid_row(
                    &format!("row-backups-failure-{i}"),
                    Row::new(
                        file_glyph(f.kind),
                        f.name.clone(),
                        End::Button {
                            label: "Try again".into(),
                            asks: false,
                        },
                    )
                    .description(format!("{} \u{00B7} {}", f.folder, f.why)),
                    t,
                )
                .on_press(move |s: &mut State| s.backups.retry(&id))
            })
            .collect();
        // The first ones by folder; the rest is counted, and Try all again is for all of them.
        let more = source.not_backed_up_count().saturating_sub(failed.len() as u64);
        let more = (more > 0).then(|| format!("And {} more.", thousands(more)));
        body.push(group("group-backups-failures", None, rows, more.as_deref(), t));
        body.push(buttons_under(
            "backups-try-all-row",
            page_button("backups-try-all", "Try all again", false, t).on_press(|s: &mut State| s.backups.retry_all()),
            Vec::new(),
            t,
        ));
    }
    if !excluded.is_empty() {
        let rows: Vec<El> = excluded
            .iter()
            .enumerate()
            .map(|(i, f)| {
                grid_row(
                    &format!("row-backups-excluded-{i}"),
                    Row::new(file_glyph(f.kind), f.name.clone(), End::Value("Over 4 GB".into()))
                        .description(f.folder.clone()),
                    t,
                )
            })
            .collect();
        body.push(group(
            "group-backups-excluded",
            Some("Not backed up, by design"),
            rows,
            Some(concat!(
                "Files larger than 4 GB are never backed up from ",
                beebeeb_engine::device_word!(),
                ". Everything else in the folders you back up is."
            )),
            t,
        ));
    }
    (header, body)
}

/// A file's picture in a row: a picture for images and video, a page for the rest.
fn file_glyph(kind: FileKind) -> &'static rune::Icon {
    match kind {
        FileKind::Image | FileKind::Video => &ic::IMAGE,
        FileKind::Folder => &ic::FOLDER,
        _ => &ic::DOCUMENT,
    }
}

/// The password field of a dialog: one bordered row, the padlock, "Account password" and the field at its end
/// (A-backups-trash-1440), and what the last answer was under it.
fn password_body(input_key: &'static str, refusal: Option<&'static str>, ui: &BackupsUi, t: &Theme) -> Vec<El> {
    let field = account_form::bare_field(
        0,
        &Field {
            label: "Account password",
            icon: None,
            message: refusal,
            error: refusal.is_some(),
            input_key,
        },
        &ui.code,
        |s: &mut State| &mut s.backups.code,
        t,
    );
    let mut body = vec![group(
        "group-dlg-backups-password",
        None,
        vec![grid_row(
            "row-dlg-backups-password",
            Row::new(&ic::PADLOCK, "Account password", End::FieldNarrow(field)).description("To confirm it's you"),
            t,
        )],
        None,
        t,
    )];
    if let Some(message) = refusal {
        body.push(
            crate::ui::kit::label("field-0-msg", message, grid::grid::ROW_DESC, tokens::red_text(t.dark))
                .role("alert")
                .wrap()
                .w_full()
                .px(grid::grid::GROUP_INSET),
        );
    }
    body
}

fn cancel_button(t: &Theme) -> El {
    page_button("backups-dialog-cancel", "Cancel", false, t).on_press(|s: &mut State| s.backups.close_dialog())
}

/// DW-1410: stop backing up a chosen folder, and what happens to its copy. Cancel, then Move to Trash… and Stop and
/// keep the backup (the main one) on macOS; the actions first on Windows.
fn stop_folder(folder: &Folder, t: &Theme) -> El {
    let keep = page_button("backups-stop-keep", "Stop and keep the backup", true, t)
        .default_button()
        .on_press(|s: &mut State| s.backups.stop_folder(false));
    let trash = page_button("backups-stop-trash", "Move to Trash\u{2026}", false, t)
        .on_press(|s: &mut State| s.backups.stop_folder(true));
    let both = match skin::current() {
        Skin::Mac => row().key("backups-stop-actions").gap(8.0).child(trash).child(keep),
        Skin::Windows => row().key("backups-stop-actions").gap(8.0).child(keep).child(trash),
    };
    let title = format!("Stop backing up {}?", folder.name);
    // The engine has no size of a backed-up folder: the sentence then says what without a number, never a blank.
    let kept = if folder.size.is_empty() {
        "What is already backed up".to_string()
    } else {
        format!("The {} already backed up", folder.size)
    };
    skin::current()
        .dialog(
            &title,
            480.0,
            &title,
            Some(&format!(
                "New changes in {} stop backing up. {kept} can stay in Backups or go to Trash.",
                folder.name
            )),
            Vec::new(),
            cancel_button(t),
            both,
            t,
        )
        .modal(false, |s: &mut State| s.backups.close_dialog())
}

/// The password field of DW-1410's second step (focus, tests).
pub(super) const STOP_PASSWORD_KEY: &str = "stop-password";

/// DW-1410's second step (lead ruling 2026-11-15): moving a chosen folder's backup to Trash proves the ACCOUNT
/// PASSWORD first, as "Delete this backup?" does. Only where the source proves it (`BackupsSource::trash_needs_password`).
fn stop_folder_password(ui: &BackupsUi, folder: &Folder, t: &Theme) -> El {
    let rest = concat!(
        " will be moved to Trash. It leaves every device and is deleted for good when Trash empties. Nothing on ",
        beebeeb_engine::device_word!(),
        " is touched."
    );
    let words = if folder.size.is_empty() {
        format!("What is backed up from {}{rest}", folder.name)
    } else {
        format!("The {} backed up from {}{rest}", folder.size, folder.name)
    };
    // While the move is on its way the button is off (one at a time) and says so.
    let moving = ui.stopping();
    let ready = ui.code_len() > 0 && !moving;
    let label = if moving { "Moving\u{2026}" } else { "Move to Trash" };
    let mut trash = bk::button_md(0, label, None, bk::Md::Danger(ready), t);
    if ready {
        trash = trash.on_press(|s: &mut State| {
            s.backups.stop_folder_to_trash();
        });
    }
    let title = format!("Move the backup of {} to Trash?", folder.name);
    skin::current()
        .dialog(
            &title,
            440.0,
            &title,
            Some(&words),
            password_body(STOP_PASSWORD_KEY, ui.stop_refusal(), ui, t),
            cancel_button(t),
            trash,
            t,
        )
        .modal(false, |s: &mut State| s.backups.close_dialog())
}

/// The password field of "Delete this backup?" (focus, tests).
pub(super) const PASSWORD_KEY: &str = "delete-password";

/// DW-0742: deleting a device's backup is a risky action, the account password first (owner ruling Q4).
fn delete_device(ui: &BackupsUi, device: &Device, t: &Theme) -> El {
    let (what, rest) = match device.backed {
        Backed::Unreadable => (
            "This device's backup".to_string(),
            " will be moved to Trash. It leaves every device and is deleted for good when Trash empties. ",
        ),
        backed => (
            backed_words(backed),
            " will be moved to Trash. They leave every device and are deleted for good when Trash empties. ",
        ),
    };
    let rest = format!("{rest}{}", backs_up_again(device));
    let words = match &device.size {
        Some(size) => format!("{what} and {size}{rest}"),
        None => format!("{what}{rest}"),
    };
    // While a delete is on its way the button is off (one at a time) and, in its own device's dialog, says so.
    let deleting = ui.deleting_for(&device.id);
    let ready = ui.code_len() > 0 && !ui.deleting();
    let label = if deleting { "Deleting\u{2026}" } else { "Delete backup" };
    let mut delete = bk::button_md(0, label, None, bk::Md::Danger(ready), t);
    if ready {
        delete = delete.on_press(|s: &mut State| {
            s.backups.delete_device();
        });
    }
    skin::current()
        .dialog(
            "Delete this backup?",
            440.0,
            "Delete this backup?",
            Some(&words),
            password_body(PASSWORD_KEY, ui.delete_refusal(), ui, t),
            cancel_button(t),
            delete,
            t,
        )
        .modal(false, |s: &mut State| s.backups.close_dialog())
}

/// The window while settings shows Backups.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let ui = &s.backups;
    let Some(source) = ui.source() else {
        // Nothing answers for Backups yet: the shell's "not built yet" frame, never sample values.
        return placeholder::window(s, cx, registry::group_for(&s.shell.app));
    };
    // Keyboard as Windows has it: Tab visits every control, Space and Enter press the focused one.
    cx.web_focus();
    let t = tokens::theme(crate::theme::dark(cx));
    let devices = source.devices();
    let device = |id: &str| devices.iter().find(|d| d.id == id);
    // Mail Backup's page, while a source answers for it; the section otherwise.
    let mail = if ui.page == Page::Mail { source.mail() } else { None };
    let said = if matches!(ui.page, Page::Section | Page::Failures) { ui.notice() } else { None };
    let mut mail_lists = 0;
    let mut buttons = 0;
    let pane_el = match (&ui.page, &mail) {
        (Page::Mail, Some(mail)) => {
            let (children, lists, n) = mail_view::page(mail, ui.dialog.is_some(), &t);
            mail_lists = lists;
            buttons = n;
            shell::pane(children, &t)
        }
        _ => {
            let (header, body) = match &ui.page {
                Page::Device(id) => match device(id) {
                    Some(d) => device_page(d, source.wired(Part::OpenDevice), &t),
                    None => section(ui, source, said, &t),
                },
                Page::Failures => failures_page(source, said, &t),
                _ => section(ui, source, said, &t),
            };
            page(header, body, &t)
        }
    };
    let overlay = match &ui.dialog {
        Some(
            Dialog::MailTurnOn
            | Dialog::MailAccount
            | Dialog::MailFolders
            | Dialog::MailTurnOff
            | Dialog::MailKeepFiles,
        ) => mail
            .as_ref()
            .and_then(|mail| mail_view::overlay(ui, source, mail, mail_lists, buttons, &t)),
        Some(Dialog::StopFolder(id)) => source
            .folders()
            .iter()
            .find(|f| &f.id == id && f.chosen_by_you)
            .map(|f| {
                if ui.stop_asks_password() {
                    stop_folder_password(ui, f, &t)
                } else {
                    stop_folder(f, &t)
                }
            }),
        Some(Dialog::DeleteDevice(id)) => device(id).map(|d| delete_device(ui, d, &t)),
        None => None,
    };
    let mut body = row()
        .key("body")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .child(crate::ui::focus::pane(
            row().h_full().child(sidebar(s, &t)),
            "backups-sidebar",
        ))
        // One scroller per page (Rune keeps a scroller's offset by its path): a page opened from a page that was
        // scrolled down starts at its own top.
        .child(
            row()
                .key(format!("pane-{:?}", ui.page))
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .h_full()
                .child(crate::ui::focus::pane(
                    row().grow(1.0).min_w(0.0).h_full().child(pane_el),
                    "backups-main",
                )),
        );
    if let Some(overlay) = overlay {
        body = body.child(overlay);
    }
    col()
        .key("window")
        .role("window")
        .label(format!("{}, Settings, Backups", s.identity.main_window_title()))
        .on_key(super::on_key)
        .w_full()
        .h_full()
        .fill(t.surface)
        .child(caption::caption_bar(s.identity.main_window_title(), &t, cx))
        .child(body)
}

/// This page's own state (set-01's slot: the page task keeps what it holds open here).
// until the S2 page tasks use it (set-01 kit)
#[allow(dead_code)]
#[derive(Default)]
pub struct Local;
