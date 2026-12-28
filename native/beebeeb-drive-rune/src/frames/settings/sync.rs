//! Sync and Finder (Sync and File Explorer on Windows): one page for what syncs, how Beebeeb shows in Finder, and what
//! stays on this `Mac`. The Beebeeb in Finder page is part of it now: its states are notices and rows here (adding,
//! blocked, disk image, failed, kept, off, turn-off failed). Built from the settings grid (index.md "The grid"): the
//! sync card, Finder (or File Explorer), Files on this Mac, Connection, and Turn off… last.
//!
//! Every control does what it did before; only its place, its row end and its words moved. Repair… is the Finder
//! pane's repair (`finder::Press::Repair`; on Windows the File Explorer repair), Restart syncing… is the old Sync
//! repair (`Drive::repair`), told apart by `Local::restart` because both use `Dialog::Repair`.

use crate::State;
use crate::theme::icons_settings as ic;
use crate::theme::tokens::{Theme, red_text};
use crate::ui::button::{self, ButtonState, Variant};
use crate::ui::settings_dialog::{self as dialogs, Weight};
use crate::ui::settings_grid::{self as g, End, Header, Notice, NoticeTone, Row, Summary};
use crate::ui::skin::{self, Skin};
use crate::ui::{dialog, kit};
use beebeeb_engine::surfaces::phase::{FinderFailureReason, FinderSetup};
use rune::{El, Icon, el, row as hrow};

use super::drive::{Control, Kept, Repair, SyncProgress, SyncStatus};
use super::finder::{self, Press, Work};
use super::{Dialog, Intent, SettingsUi};

/// A Mac (Finder) rather than Windows (File Explorer): the words are compiled for one of them.
const MAC: bool = cfg!(target_os = "macos");

const TITLE: &str = concat!("Sync and ", beebeeb_engine::file_manager!());
const SUB: &str = concat!(
    "What stays on ",
    beebeeb_engine::device_word!(),
    ", and how Beebeeb shows in ",
    beebeeb_engine::file_manager!(),
    "."
);
const REPAIR_ROW: &str = concat!("Repair Beebeeb in ", beebeeb_engine::file_manager!());
const REPAIR_SUB: &str = concat!(
    "If ",
    beebeeb_engine::file_manager!(),
    " stops showing Beebeeb's files or their state"
);
const REPAIR_ASK: &str = concat!("Repair Beebeeb in ", beebeeb_engine::file_manager!(), "?");
const REPAIR_BODY: &str = concat!(
    "Beebeeb stops syncing, connects to ",
    beebeeb_engine::file_manager!(),
    " again and starts syncing. Files waiting to upload are kept."
);
const REPAIR_FAILED: &str = concat!("Couldn't repair Beebeeb in ", beebeeb_engine::file_manager!());
const RESTART_ROW: &str = "Restart syncing";
const RESTART_SUB: &str = "If syncing seems stuck: Beebeeb stops and starts it again";
const RESTART_ASK: &str = "Restart syncing?";
const RESTART_BODY: &str = concat!(
    "Beebeeb stops syncing and starts again. Files waiting to upload are kept. Beebeeb's place in ",
    beebeeb_engine::file_manager!(),
    " is not changed."
);
const NOT_SYNCING: &str = "Not syncing";
const NOT_SYNCING_WHY: &str = "Nothing syncs until Beebeeb is on in Finder.";
const WAITING: &str = "Waiting for another network";
const METERED_FOOT: &str = "Sync resumes by itself on a connection that isn't metered.";

/// This page's own state (set-01's slot): which question `Dialog::Repair` asks. Restart syncing… sets it, Repair… clears
/// it, so one dialog slot answers for both rows.
#[derive(Default)]
pub struct Local {
    pub restart: bool,
    /// What waits for the person's answer here, and where kept files are (`kept_here.rs`).
    #[cfg(any(target_os = "windows", test))]
    pub here: super::kept_here::Slot,
}

/// What the card's button does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Pause,
    Resume,
    SyncAnyway,
    Review,
    TryAgain,
    /// win-35: sync is off after a refused start: the refusal's way out (its dialog) opens again.
    Fix,
    None,
}

impl Act {
    fn label(self) -> &'static str {
        match self {
            Act::Pause => "Pause syncing",
            Act::Resume => "Resume syncing",
            Act::SyncAnyway => "Sync anyway",
            Act::Review => "Review…",
            Act::TryAgain => "Try again",
            Act::Fix => "What can I do?",
            Act::None => "",
        }
    }

    fn press(self, s: &mut State) {
        match self {
            Act::Pause => {
                s.settings.drive.set_paused(true);
                s.settings.ask(Intent::Show("DW-1204"));
            }
            // Offline: sync starts again by itself; the press asks it to look now.
            Act::Resume | Act::TryAgain => s.settings.drive.set_paused(false),
            Act::SyncAnyway => {
                s.settings.drive.sync_anyway();
                s.settings.ask(Intent::Show("DW-1203"));
            }
            Act::Review => {
                s.settings.reset();
                crate::frames::this_pc::open_history(s, true);
            }
            Act::Fix => crate::shell::host::reopen_sync_refusal(s),
            Act::None => {}
        }
    }
}

/// The sync card: its symbol, its title and line, and its one button.
struct Card {
    icon: &'static Icon,
    red: bool,
    title: String,
    line: String,
    act: Act,
}

fn capital(words: &str) -> String {
    let mut c = words.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Where sync stands, as the card says it. The words come from the engine ("Up to date · last change 2 min ago"):
/// the part before " · " is the title, the rest the line. Never "Up to date" the engine did not say.
fn card(status: &SyncStatus, finder_off: bool, progress: Option<SyncProgress>) -> Card {
    use crate::frames::global::samples::OFFLINE;
    use crate::ui::status_bar::{SOME_NOT_SYNCED, SYNC_STOPPED, SYNCING};
    if finder_off {
        return Card {
            icon: &ic::WARN_CIRCLE,
            red: true,
            title: NOT_SYNCING.into(),
            line: NOT_SYNCING_WHY.into(),
            act: Act::None,
        };
    }
    match status {
        SyncStatus::Paused => Card {
            icon: &ic::CLOCK,
            red: false,
            title: "Paused".into(),
            line: "Nothing syncs until you resume.".into(),
            act: Act::Resume,
        },
        SyncStatus::WaitingMetered(says) => {
            let line = says.split_once(" · ").map_or(says.as_str(), |(_, rest)| rest);
            Card {
                icon: &ic::WIFI,
                red: false,
                title: WAITING.into(),
                line: capital(line),
                act: Act::SyncAnyway,
            }
        }
        SyncStatus::Running(says) => {
            let (head, tail) = says.split_once(" · ").unwrap_or((says.as_str(), ""));
            let tail = capital(tail);
            if head == OFFLINE {
                Card {
                    icon: &ic::CLOUD,
                    red: false,
                    title: "Can't reach Beebeeb".into(),
                    line: "Syncing starts again by itself when the connection is back.".into(),
                    act: Act::TryAgain,
                }
            } else if head == SOME_NOT_SYNCED {
                Card {
                    icon: &ic::WARN_CIRCLE,
                    red: false,
                    title: head.into(),
                    line: "Nothing was lost. The rest keeps syncing.".into(),
                    act: Act::Review,
                }
            } else if head == SYNC_STOPPED {
                // The engine says a check failed, never which file: no file is blamed. Nor that nothing changed: a
                // check that failed halfway has applied what came before.
                let line = if tail.is_empty() {
                    "Beebeeb ran into a problem while syncing.".into()
                } else {
                    tail
                };
                Card {
                    icon: &ic::WARN_CIRCLE,
                    red: true,
                    title: head.into(),
                    line,
                    act: Act::Review,
                }
            } else if head == crate::ui::status_bar::SYNC_IS_OFF {
                Card {
                    icon: &ic::WARN_CIRCLE,
                    red: true,
                    title: head.into(),
                    line: "Nothing syncs. If the sync folder is gone, make a new one or choose another.".into(),
                    act: Act::Fix,
                }
            } else if head == SYNCING {
                // The engine's totals when it sent them ("12 files · 48 MB left"); never a number it did not send.
                let line = if let Some(p) = progress {
                    left_words(p)
                } else if tail.is_empty() {
                    "Changes are on their way".into()
                } else {
                    tail
                };
                Card {
                    icon: &ic::SYNC,
                    red: false,
                    title: head.into(),
                    line,
                    act: Act::Pause,
                }
            } else {
                Card {
                    icon: &ic::SYNC,
                    red: false,
                    title: head.into(),
                    line: tail,
                    act: Act::Pause,
                }
            }
        }
    }
}

/// "12 files · 48 MB left": the files and the size still to go.
fn left_words(p: SyncProgress) -> String {
    let files = if p.files == 1 {
        "1 file".to_string()
    } else {
        format!("{} files", p.files)
    };
    let size = crate::frames::global::source::size_words(p.bytes_left);
    format!("{files} \u{b7} {size} left")
}

/// The card's bar (the frame's `.bar`: 6 high, 14 under the line, ink on paper 3): how much of the batch is done.
fn progress_bar(p: SyncProgress, t: &Theme) -> El {
    let done = if p.bytes_total == 0 {
        0.0
    } else {
        (1.0 - p.bytes_left as f32 / p.bytes_total as f32).clamp(0.0, 1.0)
    };
    hrow()
        .key("summary-sync-bar")
        .role("progressbar")
        .label("Sync progress")
        .w_full()
        .h(6.0)
        .mt(14.0)
        .clip_rounded(3.0)
        .fill(t.paper3)
        .child(
            el().key("summary-sync-bar-fill")
                .w_frac(done)
                .h(6.0)
                .radius(3.0)
                .fill(t.text),
        )
}

/// A 28-high button (the notice's and the card's).
pub(super) fn btn(key: &str, label: &str, primary: bool, t: &Theme) -> El {
    button::button(
        button::keys(key),
        label,
        None,
        if primary { Variant::Primary } else { Variant::Secondary },
        button::Size::Md,
        ButtonState::Enabled,
        t,
    )
}

fn buttons(buttons: Vec<El>) -> El {
    let mut r = hrow().gap(8.0);
    for b in buttons {
        r = r.child(b);
    }
    r
}

/// The card's 40 symbol: a grey tile, red when something needs a look.
fn symbol(icon: &'static Icon, red: bool, t: &Theme) -> El {
    let (fill, ink) = if red {
        (t.red.alpha(0.10), red_text(t.dark))
    } else {
        (t.paper3, t.text)
    };
    el().key("summary-sync-symbol")
        .w(g::grid::SYMBOL)
        .h(g::grid::SYMBOL)
        .center()
        .radius(g::grid::CARD_RADIUS)
        .fill(fill)
        .child(kit::glyph("summary-sync-symbol-icon", icon, 20.0, ink))
}

fn press_row(key: &str, icon: &'static Icon, title: &str, desc: &str, label: &str, asks: bool, t: &Theme) -> El {
    g::row(
        key,
        Row::new(
            icon,
            title,
            End::Button {
                label: label.into(),
                asks,
            },
        )
        .description(desc),
        t,
    )
}

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let sy = ui.drive.sync();
    // A Mac shows Finder from the reconciler's view; Windows (and a Windows scene) shows File Explorer from the
    // engine's: `in_explorer` is Windows' fact and never true on a Mac.
    let finder_mode = MAC && !sy.in_explorer;
    let paused = matches!(sy.status, SyncStatus::Paused);
    let fp = finder_mode.then(|| ui.finder.read(paused));
    let work = ui.finder.work();
    let setup = fp.as_ref().map(|p| p.view.setup);
    let off = setup == Some(FinderSetup::UserDisabled);

    let mut body: Vec<El> = Vec::new();

    // Notices above the card: what failed, and what Beebeeb kept.
    if let Some(p) = &fp {
        if work == Work::RepairFailed {
            let again = btn("notice-sync-repair-failed-action", Press::Repair.label(), false, t)
                .on_press(|s: &mut State| repair_row_press(s));
            body.push(g::notice(
                "notice-sync-repair-failed",
                Notice {
                    tone: NoticeTone::Error,
                    text: format!("{} {}", finder::REPAIR_FAILED, finder::REPAIR_FAILED_WHY),
                    action: Some(again),
                },
                t,
            ));
        }
        if let Work::TurnOffFailed(error) = &work {
            let again = btn(
                "notice-sync-turn-off-failed-action",
                Press::RetryTurnOff.label(),
                false,
                t,
            )
            .on_press(|s: &mut State| finder::press(s, Press::RetryTurnOff));
            body.push(g::notice(
                "notice-sync-turn-off-failed",
                Notice {
                    tone: NoticeTone::Error,
                    text: format!("{}. {}", finder::TURN_OFF_FAILED, finder::turn_off_failed_why(error)),
                    action: Some(again),
                },
                t,
            ));
        }
        // A failure that has its own row (blocked, disk image) is said there; any other is said here, with its
        // action and Copy details.
        let own_row = matches!(
            p.view.reason,
            Some(FinderFailureReason::UserDisabled | FinderFailureReason::NotInApplications)
        );
        if p.view.setup == FinderSetup::Failed && !own_row {
            let mut acts = vec![];
            let first = p.buttons().first().copied();
            if first != Some(Press::CopyDetails) {
                acts.push(
                    btn("notice-sync-failed-copy", Press::CopyDetails.label(), false, t)
                        .on_press(|s: &mut State| finder::press(s, Press::CopyDetails)),
                );
            }
            if let Some(pr) = first {
                acts.push(
                    btn("notice-sync-failed-action", pr.label(), false, t)
                        .on_press(move |s: &mut State| finder::press(s, pr)),
                );
            }
            body.push(g::notice(
                "notice-sync-failed",
                Notice {
                    tone: NoticeTone::Error,
                    text: format!("Beebeeb couldn't be added to Finder. {}", p.says()),
                    action: Some(buttons(acts)),
                },
                t,
            ));
        }
        if let Some(folder) = &p.kept {
            let acts = vec![
                btn("notice-sync-kept-dismiss", Press::KeptDismiss.label(), false, t)
                    .on_press(|s: &mut State| finder::press(s, Press::KeptDismiss)),
                btn("notice-sync-kept-show", Press::KeptShow.label(), false, t)
                    .on_press(|s: &mut State| finder::press(s, Press::KeptShow)),
            ];
            body.push(g::notice(
                "notice-sync-kept",
                Notice {
                    tone: NoticeTone::Grey,
                    text: format!("{}. {} {}", finder::KEPT_TITLE, finder::KEPT_WHY, folder),
                    action: Some(buttons(acts)),
                },
                t,
            ));
        }
        if let Some(folder) = &p.unsent {
            let acts = vec![
                btn("notice-sync-unsent-dismiss", Press::UnsentDismiss.label(), false, t)
                    .on_press(|s: &mut State| finder::press(s, Press::UnsentDismiss)),
                btn("notice-sync-unsent-show", Press::UnsentShow.label(), false, t)
                    .on_press(|s: &mut State| finder::press(s, Press::UnsentShow)),
            ];
            body.push(g::notice(
                "notice-sync-unsent",
                Notice {
                    tone: NoticeTone::Grey,
                    text: format!("{}. {} {}", finder::UNSENT_TITLE, finder::UNSENT_WHY, folder),
                    action: Some(buttons(acts)),
                },
                t,
            ));
        }
    } else if sy.repair == Repair::Failed {
        let again =
            btn("notice-sync-repair-failed-action", "Repair…", false, t).on_press(|s: &mut State| repair_row_press(s));
        body.push(g::notice(
            "notice-sync-repair-failed",
            Notice {
                tone: NoticeTone::Error,
                text: format!("{REPAIR_FAILED}. Nothing was changed that you need to undo. Try again."),
                action: Some(again),
            },
            t,
        ));
    }

    #[cfg(any(target_os = "windows", test))]
    body.extend(super::kept_here::above_the_card(&ui.pages.sync.here, t));

    // The sync card.
    let progress = sy
        .progress
        .filter(|_| matches!(&sy.status, SyncStatus::Running(s) if s.starts_with(crate::ui::status_bar::SYNCING)));
    let c = card(&sy.status, off, progress);
    let button = (c.act != Act::None).then(|| {
        let act = c.act;
        btn("summary-sync-action", act.label(), matches!(act, Act::Resume), t)
            .on_press(move |s: &mut State| act.press(s))
    });
    let mut summary = g::summary_with_symbol(
        "summary-sync",
        Summary {
            symbol: c.icon,
            title: c.title,
            line: c.line,
            button,
        },
        symbol(c.icon, c.red, t),
        t,
    );
    if !off && let Some(p) = progress {
        summary = summary.child(progress_bar(p, t));
    }
    body.push(summary);

    // Finder / File Explorer.
    let mut place = Vec::new();
    match &fp {
        Some(p) => {
            let (desc, end): (&str, End) = match (p.view.setup, p.view.reason) {
                (FinderSetup::Adding, _) => (finder::ADDING, End::Value("Adding".into())),
                (FinderSetup::Ready, _) => (
                    "Under Locations in the Finder sidebar",
                    End::Button {
                        label: "Show in Finder".into(),
                        asks: false,
                    },
                ),
                (FinderSetup::UserDisabled, _) | (FinderSetup::Failed, Some(FinderFailureReason::UserDisabled)) => (
                    "Turned off in System Settings",
                    End::Button {
                        label: Press::OpenSystemSettings.label().into(),
                        asks: false,
                    },
                ),
                (_, Some(FinderFailureReason::NotInApplications)) => (
                    "Move Beebeeb to Applications, then open it again",
                    End::Button {
                        label: "Show in Finder".into(),
                        asks: false,
                    },
                ),
                (FinderSetup::Failed, _) => ("Beebeeb isn't in Finder", End::Value("Not added".into())),
                (FinderSetup::Missing, _) => (
                    "Beebeeb isn't in Finder",
                    End::Button {
                        label: Press::TurnOn.label().into(),
                        asks: false,
                    },
                ),
            };
            let press = p
                .buttons()
                .first()
                .copied()
                .filter(|_| matches!(end, End::Button { .. }));
            let mut r = g::row(
                "row-sync-finder",
                Row::new(
                    &ic::FOLDER_TAB,
                    concat!("Beebeeb in ", beebeeb_engine::file_manager!()),
                    end,
                )
                .description(desc),
                t,
            );
            if let Some(pr) = press {
                // Ready's first button is "Open in Finder"; the row says Show in Finder and does the same.
                r = r.on_press(move |s: &mut State| finder::press(s, pr));
            }
            place.push(r);
            if p.view.setup == FinderSetup::Ready {
                place.push(repair_row(work == Work::Repairing, t));
            }
        }
        None => {
            let (desc, end) = if sy.in_explorer {
                (
                    concat!("In ", beebeeb_engine::file_manager!(), "'s navigation pane"),
                    End::Button {
                        label: concat!("Show in ", beebeeb_engine::file_manager!()).into(),
                        asks: false,
                    },
                )
            } else {
                (
                    concat!("Beebeeb isn't in ", beebeeb_engine::file_manager!()),
                    End::Value("Turned off".into()),
                )
            };
            let shows = matches!(end, End::Button { .. });
            let mut r = g::row(
                "row-sync-finder",
                Row::new(
                    &ic::FOLDER_TAB,
                    concat!("Beebeeb in ", beebeeb_engine::file_manager!()),
                    end,
                )
                .description(desc),
                t,
            );
            if shows {
                r = r.on_press(|s: &mut State| s.settings.ask(Intent::Open("file-explorer")));
            }
            place.push(r);
            place.push(repair_row(sy.repair == Repair::Running, t));
        }
    }
    place.push(
        press_row(
            "row-sync-restart",
            &ic::SYNC,
            RESTART_ROW,
            RESTART_SUB,
            "Restart",
            true,
            t,
        )
        .on_press(|s: &mut State| {
            s.settings.pages.sync.restart = true;
            s.settings.dialog = Some(Dialog::Repair);
        }),
    );
    body.push(g::group(
        "group-sync-finder",
        Some(beebeeb_engine::file_manager!()),
        place,
        None,
        t,
    ));

    // Files on this Mac.
    let mut files = vec![
        press_row(
            "row-sync-downloaded",
            &ic::DOWNLOAD_TRAY,
            "Downloaded files",
            &if let n @ 1.. = beebeeb_engine::engine_bridge::syncflow::checking_before_freeing() {
                // Win-20c: files of unknown content are downloaded and compared before Free up space frees them.
                format!("Checking {n} {} before freeing", if n == 1 { "file" } else { "files" })
            } else if sy.downloaded.is_empty() {
                "Working out how much space they use…".to_string()
            } else {
                format!("{}. Free up space removes copies, files stay in Beebeeb", sy.downloaded)
            },
            "Free up space",
            true,
            t,
        )
        .on_press(|s: &mut State| s.settings.dialog = Some(Dialog::FreeUp)),
    ];
    // Hidden where nothing evicts to it (a Mac's downloaded copies are the system's): SYN-07.
    if ui.drive.shows(Control::DownloadLimit) {
        files.push(
            press_row(
                "row-sync-limit",
                &ic::SLIDERS,
                "Limit for downloaded files",
                &limit_says(sy.limit_gb),
                "Change",
                true,
                t,
            )
            .on_press(|s: &mut State| s.settings.open_limit(Kept::Downloaded)),
        );
    }
    files.push(
        press_row(
            "row-sync-keep",
            &ic::FOLDER,
            concat!("Keep on ", beebeeb_engine::device_word!()),
            concat!("Choose folders that stay on ", beebeeb_engine::device_word!()),
            "Choose folders",
            true,
            t,
        )
        .on_press(|s: &mut State| super::go(s, "DW-0784")),
    );
    files.push(
        g::row(
            "row-sync-offline",
            Row::new(
                &ic::OFFLINE_PIN,
                "Available offline",
                End::Arrow(Some(if sy.offline.is_empty() {
                    "Loading".to_string()
                } else {
                    sy.offline.clone()
                })),
            )
            .description("Opens without a connection"),
            t,
        )
        .on_press(|s: &mut State| super::go(s, "DW-0715")),
    );
    body.push(g::group(
        "group-sync-files",
        Some(concat!("Files on ", beebeeb_engine::device_word!())),
        files,
        None,
        t,
    ));

    // Connection.
    let bw = ui.drive.bandwidth();
    let metered_off = ui.drive.metered_control() && !bw.sync_on_metered;
    let limits = if bw.upload_limit.is_none() && bw.download_limit.is_none() {
        "No limits"
    } else {
        "Limited"
    };
    let waiting = matches!(sy.status, SyncStatus::WaitingMetered(_));
    body.push(g::group(
        "group-sync-connection",
        Some("Connection"),
        vec![
            g::row(
                "row-sync-bandwidth",
                Row::new(&ic::GAUGE, "Bandwidth", End::Arrow(Some(limits.into()))).description(if metered_off {
                    "Sync on metered connections is off"
                } else {
                    "Speed now, and limits"
                }),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0785")),
        ],
        (waiting || metered_off).then_some(METERED_FOOT),
        t,
    ));

    // Turn off… last.
    let can_turn_off = if finder_mode {
        setup == Some(FinderSetup::Ready)
    } else {
        sy.in_explorer
    };
    if can_turn_off {
        let turning = work == Work::TurningOff;
        let end = if turning {
            End::Value(finder::TURNING_OFF.into())
        } else {
            End::Button {
                label: "Turn off".into(),
                asks: true,
            }
        };
        let mut r = g::row(
            TURN_OFF_ROW,
            Row::new(
                &ic::FOLDER_TAB,
                concat!("Turn off Beebeeb in ", beebeeb_engine::file_manager!()),
                end,
            )
            .description("Beebeeb tells you first if files haven't uploaded yet")
            .danger(),
            t,
        );
        if !turning {
            r = r.on_press(|s: &mut State| s.settings.dialog = Some(Dialog::TurnOffExplorer));
        }
        body.push(g::group("group-sync-off", None, vec![r], None, t));
    }

    let overlay = match ui.dialog {
        Some(Dialog::TurnOffExplorer) => Some(turn_off(sy.not_uploaded.as_ref(), finder_mode, t)),
        Some(Dialog::Repair) if ui.pages.sync.restart => Some(restart_question(t)),
        Some(Dialog::Repair) if finder_mode => Some(finder::repair_question(t)),
        Some(Dialog::Repair) => Some(repair_question(t)),
        Some(Dialog::FreeUp) => Some(super::storage::free_up(ui, 0, t)),
        Some(Dialog::Limit(which)) => Some(super::storage::limit(ui, which, 0, t)),
        Some(Dialog::Keep) => Some(super::keep::dialog(ui, 0, t)),
        Some(Dialog::KeepConfirm) => Some(super::keep::question(ui, 0, t)),
        _ => super::storage::pane_notice(ui, t),
    };
    (g::page(Header::new(TITLE).description(SUB), body, t), overlay)
}

/// The limit row's words: the limit and what it does, or "No limit" when none is set (0).
fn limit_says(gb: u32) -> String {
    if gb == 0 {
        return "No limit".into();
    }
    format!("{gb} GB. Past this, the oldest are removed, never offline files")
}

/// The Repair… row's press: the Finder repair on a Mac, the File Explorer repair on Windows; both ask first.
fn repair_row_press(s: &mut State) {
    s.settings.pages.sync.restart = false;
    s.settings.dialog = Some(Dialog::Repair);
}

fn repair_row(running: bool, t: &Theme) -> El {
    if running {
        return g::row(
            "row-sync-repair",
            Row::new(&ic::REBUILD, REPAIR_ROW, End::Value("Repairing…".into())).description(REPAIR_SUB),
            t,
        );
    }
    press_row(
        "row-sync-repair",
        &ic::REBUILD,
        REPAIR_ROW,
        REPAIR_SUB,
        "Repair",
        true,
        t,
    )
    .on_press(|s: &mut State| repair_row_press(s))
}

/// The words before the link in the metered foot, and the link's own word.
const BEFORE: &str = "Sync on metered connections is off in";
const LINK: &str = "Bandwidth";

/// The metered sentence and the bytes of it that are the link (the link is the Bandwidth row now).
#[allow(dead_code)]
pub(super) fn metered_words() -> (String, std::ops::Range<usize>) {
    let words = format!("{BEFORE} {LINK}. Sync resumes by itself on a connection that isn't metered.");
    let at = BEFORE.len() + 1;
    (words, at..at + LINK.len())
}

/// Turn off Beebeeb in Finder / File Explorer (A-sync-turn-off, A-win-sync-turn-off-unsent): it counts what has not
/// uploaded. Enter presses nothing: the action is destructive.
fn turn_off(not_uploaded: Option<&(u32, String)>, finder_mode: bool, t: &Theme) -> El {
    let skin = skin::current();
    let says = turn_off_says(not_uploaded);
    let action = dialogs::button_danger(skin.action_index(), "Turn off", t).on_press(move |s: &mut State| {
        if finder_mode {
            finder::press(s, Press::TurnOff);
        } else {
            s.settings.drive.turn_off_explorer();
        }
        s.settings.dialog = None;
    });
    let sheet = skin.dialog_destructive(
        concat!("Turn off Beebeeb in ", beebeeb_engine::file_manager!()),
        QUESTION_W,
        concat!("Turn off Beebeeb in ", beebeeb_engine::file_manager!(), "?"),
        Some(&says),
        Vec::new(),
        cancel(skin, t),
        action,
        t,
    );
    // Turned off, the row that opened this is gone: focus goes to the group above it.
    dialog::focus_back(sheet, TURN_OFF_ROW, SPACE_LIST, |s: &mut State| {
        s.settings.dialog = None
    })
}

/// The width of the page's questions (A-sync-restart, A-sync-repair, A-sync-turn-off).
pub(super) const QUESTION_W: f32 = 440.0;

/// A question's Cancel, numbered after its action in this skin's order (the frames' bordered one).
pub(super) fn cancel(skin: Skin, t: &Theme) -> El {
    dialogs::button(1 - skin.action_index(), "Cancel", Weight::Secondary, t)
        .on_press(|s: &mut State| s.settings.dialog = None)
}

/// One of the page's questions: Cancel and an amber action in this skin's order, Enter presses the action.
pub(super) fn question(name: &str, title: &str, says: &str, label: &str, go: fn(&mut State), t: &Theme) -> El {
    let skin = skin::current();
    let action = dialogs::button(skin.action_index(), label, Weight::Primary, t)
        .default_button()
        .on_press(go);
    skin.question(
        name,
        QUESTION_W,
        title,
        Some(says),
        Vec::new(),
        cancel(skin, t),
        action,
        t,
    )
    .modal(false, |s: &mut State| s.settings.dialog = None)
}

/// Where files not uploaded yet go on a turn-off. macOS: the removal passes `PreserveDirtyUserData`, so they are kept in
/// a folder of their own that Sync and Finder names once Beebeeb is off (`kept_unsynced_folder`).
#[cfg(target_os = "macos")]
const KEPT_ON_TURN_OFF: &str =
    "Turning off keeps them on this Mac, in a folder of their own: Settings shows you where once Beebeeb is off.";
/// Elsewhere the engine refuses a turn-off while changes wait (`ExplorerChangeRefused::ChangesWait`): nothing is removed.
#[cfg(not(target_os = "macos"))]
const KEPT_ON_TURN_OFF: &str = concat!(
    "Beebeeb keeps them on ",
    beebeeb_engine::device_word!(),
    ": turn off once they have uploaded."
);

/// The turn-off alert's sentence: files not uploaded yet are kept, and where.
pub(super) fn turn_off_says(not_uploaded: Option<&(u32, String)>) -> String {
    match not_uploaded {
        Some((count, size)) => format!(
            concat!(
                "{count} files made in ",
                beebeeb_engine::file_manager!(),
                " haven't uploaded yet ({size}). {kept} Everything else stays in Beebeeb."
            ),
            count = count,
            size = size,
            kept = KEPT_ON_TURN_OFF,
        ),
        None => concat!(
            "Beebeeb leaves ",
            beebeeb_engine::file_manager!(),
            ". Everything stays in Beebeeb."
        )
        .to_string(),
    }
}

/// The row that opens the turn-off question, gone once Beebeeb leaves Finder / File Explorer.
pub const TURN_OFF_ROW: &str = "row-sync-turn-off";
/// Where focus goes when that row is gone: the group above it.
pub const SPACE_LIST: &str = "group-sync-connection";

/// Repair Beebeeb in File Explorer (A-win-sync-repair): what the repair does, before it does it (Windows; a Mac's is
/// the Finder one).
fn repair_question(t: &Theme) -> El {
    question(REPAIR_ROW, REPAIR_ASK, REPAIR_BODY, "Repair", restart_now, t)
}

/// Restart syncing (A-sync-restart): Beebeeb stops syncing and starts again (today's Sync repair, `Drive::repair`).
fn restart_question(t: &Theme) -> El {
    question(RESTART_ROW, RESTART_ASK, RESTART_BODY, "Restart", restart_now, t)
}

/// Both questions' answer: the engine restarts sync (and on Windows puts its File Explorer entry back).
fn restart_now(s: &mut State) {
    s.settings.drive.repair();
    s.settings.dialog = None;
    s.settings.ask(Intent::Show("DW-1212"));
}

#[cfg(test)]
mod turn_off_tests {
    use super::turn_off_says;

    /// The removal keeps what has not uploaded (`PreserveDirtyUserData`): the alert must not say it is removed.
    #[test]
    fn the_settings_turn_off_alert_says_unsynced_files_are_kept_and_where() {
        let says = turn_off_says(Some(&(3, "12 MB".to_string())));
        assert!(says.contains("keeps them on"), "{says}");
        #[cfg(target_os = "macos")]
        assert!(
            says.contains("this Mac, in a folder of their own: Settings shows you where"),
            "{says}"
        );
        assert!(!says.contains("removes them"), "{says}");
        assert!(says.contains("3 files") && says.contains("12 MB"), "{says}");
    }
}

/// win-29: the page's questions are the frames' plain dialogs (A-sync-restart, A-sync-repair, A-win-sync-repair,
/// A-sync-turn-off, A-sync-turn-off-unsent, A-sync-free-up): 440 wide, the words from the left 20 pt in, the buttons at the right in
/// this skin's order. Not the alert with a tile and two even buttons.
#[cfg(test)]
mod question_layout_tests {
    use crate::theme::tokens::{Theme, theme};
    use crate::ui::skin::{self, Skin};
    use crate::{State, init, view};
    use rune::{Cx, El, ElementInfo, Env, Runtime, col};

    const ENV: Env = Env {
        system_dark: false,
        scale: 2.0,
    };

    fn settle<S: 'static>(rt: &mut Runtime<S>) {
        rt.frame(0.0);
        rt.frame(0.016);
        rt.settle_all();
        rt.frame(0.016);
    }

    fn scene(name: &str) -> Runtime<State> {
        let mut state = init();
        assert!(super::super::scene(name, &mut state), "{name} is built");
        let mut rt = Runtime::new(state, view, (1440.0, 900.0), ENV);
        settle(&mut rt);
        rt
    }

    fn info<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .unwrap_or_else(|| panic!("no element keyed {key}"))
    }

    /// The dialog is 440 wide, its title and words start 20 pt in, and its two buttons sit at the right: the action
    /// last on a Mac, first on Windows.
    fn plain<S: 'static>(rt: &Runtime<S>, action: &str, name: &str) {
        let dlg = info(rt, "dlg").rect;
        assert_eq!(dlg[2], 440.0, "{name}: 440 wide");
        for key in ["dlg-title", "dlg-sub"] {
            let r = info(rt, key).rect;
            assert!(
                (r[0] - dlg[0] - 20.0).abs() < 0.01,
                "{name}: {key} starts 20 pt in, at {}",
                r[0] - dlg[0]
            );
        }
        let mut buttons: Vec<(f32, f32, String)> = (0..2)
            .map(|n| {
                let r = info(rt, &format!("btn-{n}")).rect;
                (
                    r[0],
                    r[0] + r[2],
                    info(rt, &format!("btn-{n}-label")).text.unwrap_or_default(),
                )
            })
            .collect();
        buttons.sort_by(|a, b| a.0.total_cmp(&b.0));
        let right = dlg[0] + dlg[2] - 20.0;
        assert!(
            (buttons[1].1 - right).abs() < 0.01,
            "{name}: the buttons end 20 pt from the right"
        );
        assert!(
            buttons[0].0 > dlg[0] + dlg[2] / 2.0,
            "{name}: both buttons sit in the right half, not shared out"
        );
        let order: Vec<&str> = buttons.iter().map(|b| b.2.as_str()).collect();
        let want = match skin::current() {
            Skin::Mac => ["Cancel", action],
            Skin::Windows => [action, "Cancel"],
        };
        assert_eq!(order, want, "{name}: this skin's order");
    }

    #[test]
    fn restart_syncing_is_the_frames_plain_dialog() {
        plain(&scene("A-sync-restart"), "Restart", "A-sync-restart");
    }

    #[test]
    fn repair_is_the_frames_plain_dialog() {
        plain(&scene("A-sync-repair"), "Repair", "A-sync-repair");
    }

    #[test]
    fn free_up_space_is_the_frames_plain_dialog() {
        plain(&scene("A-sync-free-up"), "Free up space", "A-sync-free-up");
    }

    #[test]
    fn turn_off_is_the_frames_plain_dialog() {
        plain(&scene("A-sync-turn-off"), "Turn off", "A-sync-turn-off");
        plain(&scene("A-sync-turn-off-unsent"), "Turn off", "A-sync-turn-off-unsent");
    }

    /// The Finder repair (a Mac's): built straight, since only macOS routes to it.
    #[test]
    fn the_finder_repair_is_the_frames_plain_dialog() {
        struct Only;
        fn only(_: &Only, _: &mut Cx<Only>) -> El {
            let t: Theme = theme(false);
            col()
                .key("root")
                .w_full()
                .h_full()
                .child(super::finder::repair_question(&t))
        }
        let mut rt = Runtime::new(Only, only, (1440.0, 900.0), ENV);
        settle(&mut rt);
        plain(&rt, "Repair", "A-sync-repair (Finder)");
    }
}
