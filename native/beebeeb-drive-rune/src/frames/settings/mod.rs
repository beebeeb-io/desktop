//! Settings, inside the main window (the board's three settings groups: `FRAMES.md` here is
//! the checklist).
//!
//! Settings is a state of the main window, never a window of its own (DW-0701): the caption
//! stays, the settings sidebar and one pane take the place of the Drive sidebar and the list.
//! `State::settings` holds that state; `view` draws it; `on_key` is its keyboard.
//!
//! **Whether settings shows, and which section, is the shell's route** (`Screen::Settings`):
//! this lane keeps no flag of its own for it. `SettingsUi` holds only what is open INSIDE a
//! section (a sub-pane, a menu, a dialog, a toast), and it is forgotten whenever the window
//! leaves settings, whoever asked (`SettingsUi::reset`).
//!
//! For the shell lane: `FRAMES` is the table of what is built (frame id, and the scene that
//! shows it on a fresh `State`); `SettingsUi::take_intents` is what settings asks the shell to
//! do (show a frame another lane owns, open a web page, start a download).

pub mod about;
pub mod bandwidth;
pub mod bandwidth_data;
pub mod diagnostics;
pub mod drive;
pub mod finder;
pub mod general;
pub mod insights;
pub mod keep;
#[cfg(any(target_os = "windows", target_os = "macos", test))]
pub mod kept_here;
pub mod more;
pub mod notifications;
pub mod previews;
pub mod recent;
pub mod source;
pub mod storage;
pub mod storage_location;
pub mod support;
pub mod scenes;
pub mod sync;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_bandwidth;
#[cfg(test)]
mod tests_drive;
#[cfg(test)]
mod tests_keys;
#[cfg(test)]
mod tests_more;
#[cfg(test)]
mod tests_previews;
#[cfg(test)]
mod tests_support;
#[cfg(test)]
mod tests_truth;
#[cfg(test)]
mod tests_update;

use crate::State;
use crate::shell::app::{Event, Screen, SettingsPage, SettingsPane};
use crate::shell::{host, instance, placeholder, registry};
use crate::theme::tokens::{self, Theme};
use crate::ui::{caption, focus, settings_shell as shell};

/// The F6 stops of the settings window: its sidebar and its page.
pub const SIDEBAR_PANE: &str = "settings-sidebar";
pub const PAGE_PANE: &str = "settings-page";
use rune::{Cx, El, Key, KeyEvent, Tx, col, row};

use beebeeb_engine::surfaces::phase::{FinderFailureReason, FinderSetup};
use drive::{DriveSettings, Kept};
use source::{AlertTarget, BoardSettings, Channel, SettingsSource, ThemeChoice};

/// A pane of settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    General,
    /// General › About Beebeeb (DW-0751).
    About,
    /// General › Storage location (DW-0788).
    StorageLocation,
    /// Notifications (DW-0750).
    Notifications,
    /// Notifications › Recent notifications (DW-0791).
    Recent,
    /// Storage (DW-0712).
    Storage,
    /// Storage › Storage insights (DW-0783).
    Insights,
    /// Sync and File Explorer (DW-0746).
    Sync,
    /// Bandwidth (DW-0785), with the speed test (DW-0786).
    Bandwidth,
    /// General › Diagnostics (DW-0790).
    Diagnostics,
    /// Thumbnails and previews (DW-0744).
    Previews,
    /// Sync › Beebeeb in Finder (macOS, dm-18).
    Finder,
}

/// Which menu a pop-up button drops.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuKind {
    /// General › Appearance › Theme (DW-0787).
    Theme,
    /// About › Updates › Release channel (DW-0789).
    Channel,
    /// Bandwidth › Limits › Upload, Download (DW-0785d).
    SpeedLimit(bandwidth_data::Direction),
    /// Storage › Storage location › Store new files in (DW-0788): the places menu. The page draws it from its own
    /// state (`pages.storage_location`, the places come from the source), so it has no labels here;
    /// `toggle_menu`, `choose` and the keys in `on_key` work on that state.
    Location,
    /// Limit for downloaded files › No limit or A limit (the dialog's own menu, as Bandwidth's limits have; the
    /// slider follows "A limit").
    DownloadLimit,
}

/// The download limit's two choices, in its menu's order.
pub const DOWNLOAD_LIMIT_LABELS: [&str; 2] = ["No limit", "A limit"];

/// Where "A limit" puts the slider when none was stored (A-win-sync-limit draws 50 GB), within the range.
const DOWNLOAD_LIMIT_FIRST_GB: u32 = 50;

impl MenuKind {
    pub fn labels(self) -> Vec<&'static str> {
        match self {
            Self::Theme => ThemeChoice::ALL.iter().map(|c| c.label()).collect(),
            Self::Channel => Channel::ALL.iter().map(|c| c.label()).collect(),
            Self::SpeedLimit(_) => bandwidth_data::PRESET_LABELS.to_vec(),
            Self::Location => Vec::new(),
            Self::DownloadLimit => DOWNLOAD_LIMIT_LABELS.to_vec(),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Channel => "Release channel",
            Self::SpeedLimit(bandwidth_data::Direction::Upload) => "Upload limit",
            Self::SpeedLimit(bandwidth_data::Direction::Download) => "Download limit",
            Self::Location => "Store new files in",
            Self::DownloadLimit => "Limit for downloaded files",
        }
    }
    /// The key of the point in the menu's own row where its top-left corner goes
    /// (`settings_list::Trailing::Pop::menu_at`): the menu follows its row when the pane scrolls
    /// or the window is another size.
    pub fn anchor(self) -> &'static str {
        match self {
            Self::Theme => "item-0-0-menu-at",
            Self::Channel => "item-1-1-menu-at",
            Self::SpeedLimit(bandwidth_data::Direction::Upload) => bandwidth::UPLOAD_MENU_AT,
            Self::SpeedLimit(bandwidth_data::Direction::Download) => bandwidth::DOWNLOAD_MENU_AT,
            Self::Location => "row-location-where-menu-at",
            Self::DownloadLimit => storage::LIMIT_MENU_AT,
        }
    }
}

/// An open menu; `hot` is the item under the pointer or the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Menu {
    pub kind: MenuKind,
    pub hot: usize,
}

/// A dialog over a pane.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dialog {
    /// General › Help and report a problem (DW-0782).
    ReportProblem,
    /// Diagnostics › Get help: write to support, or copy its address and a message (fa2-support).
    GetHelp,
    /// About › Release notes (DW-0789b).
    ReleaseNotes,
    /// Storage › Change limit (DW-0713, DW-0714).
    Limit(Kept),
    /// Clear… downloaded files (DW-0780).
    FreeUp,
    /// Turn off Beebeeb in File Explorer… (DW-0746b).
    TurnOffExplorer,
    /// Repair… (DW-0746c).
    Repair,
    /// Sync and File Explorer › Choose folders… (DW-0784, DW-0784c, DW-0784d).
    Keep,
    /// Before downloaded copies leave this PC (DW-0784b), over Keep's choices.
    KeepConfirm,
    /// A new preview size or format, confirmed with its cost (DW-0744b).
    ApplyPreviews,
    /// The compare view over Thumbnails and previews (DW-0745).
    Compare,
}

/// What settings asks of the app around it. The shell lane drains `SettingsUi::intents`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Intent {
    /// Show a board frame that another lane owns (its id, e.g. `DW-A51`).
    Show(&'static str),
    /// Something the board draws a row for and no frame: named for the shell to route.
    Open(&'static str),
    /// Open a web page in the browser: the page's NAME (the shell holds the addresses).
    Web(&'static str),
    /// "Restart to update" or "Try again" (DW-0781, DW-0789b), ONE press: the settings source's updater downloads
    /// the newer version, checks its signature, stops sync and starts the verified installer
    /// (`SettingsSource::restart_to_update`); the quit that follows comes through [`poll`]. Recorded for the shell.
    RestartToUpdate,
    /// Save the support bundle and open an email to support in the person's email app (DW-0782).
    SaveBundleAndWriteEmail,
    /// Open an email to support (Get help) in the person's email app: a draft with the app's and the system's version.
    WriteToSupport,
    /// Put this text on the clipboard (About › Copy: the version lines).
    Copy(String),
    /// Ask the updater whether a newer version exists, now (About › Check now).
    CheckForUpdates,
    /// Open Windows Settings › Notifications › Beebeeb (DW-0750b).
    OpenWindowsNotificationSettings,
    /// Show this file in Files, selected: its whole path (DW-0783, a largest file).
    ShowInFiles(String),
}

/// The most requests kept for the shell while nothing takes them: the oldest fall off.
pub const INTENT_LIMIT: usize = 32;

/// What is open inside settings. (Whether the window shows settings is the shell's route.)
pub struct SettingsUi {
    pub pane: Pane,
    pub menu: Option<Menu>,
    pub dialog: Option<Dialog>,
    /// What a toast over the pane says, until the next thing happens or its time is over
    /// (`shell/message_clock.rs`).
    pub toast: Option<&'static str>,
    /// A toast built from figures (what Free up space freed), drawn while `toast` says nothing; until the pane
    /// changes, the next thing is said or its time is over.
    pub said: Option<String>,
    pub source: Box<dyn SettingsSource>,
    pub intents: Vec<Intent>,
    /// What Drive's own panes show (Storage, Sync and File Explorer, Bandwidth, ...).
    pub drive: Box<dyn DriveSettings>,
    /// The limit a limit dialog's slider stands on, until Save (DW-0713, DW-0714).
    pub draft_gb: u32,
    /// What the Bandwidth pane holds between draws: the chart's hovered bucket (DW-0785).
    pub bandwidth: bandwidth::Held,
    /// What Diagnostics and Keep on this PC hold open (lane settings-rest).
    pub more: more::MoreUi,
    /// What Thumbnails and previews holds open: a drafted choice, the compare view.
    pub previews: previews::PreviewsUi,
    /// What Beebeeb in Finder holds (macOS, dm-18).
    pub finder: finder::FinderUi,
    /// The crash record "Send a report" attached to Report a problem (`shell::crash_notice`), until a bundle holds it.
    pub crash_record: Option<crate::log_file::crash::CrashRecord>,
    /// The sidebar's search field (`⌘F` focuses it; shared by every settings lane).
    pub search: rune::TextEdit,
    /// One slot per page file: its own state, so no two page tasks touch this struct.
    pub pages: Pages,
}

/// One `Local` per page file of this lane (set-01's slots).
#[derive(Default)]
pub struct Pages {
    pub about: about::Local,
    pub bandwidth: bandwidth::Local,
    pub diagnostics: diagnostics::Local,
    pub finder: finder::Local,
    pub general: general::Local,
    pub insights: insights::Local,
    pub notifications: notifications::Local,
    pub previews: previews::Local,
    pub recent: recent::Local,
    pub storage: storage::Local,
    pub storage_location: storage_location::Local,
    pub sync: sync::Local,
}

impl Default for SettingsUi {
    fn default() -> Self {
        Self {
            pane: Pane::General,
            menu: None,
            dialog: None,
            toast: None,
            said: None,
            // Sample content only where tooling runs; a build that ships starts unwired.
            source: source::first(instance::DEV_BUILD),
            intents: Vec::new(),
            drive: drive::first(instance::DEV_BUILD),
            draft_gb: 0,
            bandwidth: bandwidth::Held::default(),
            more: more::MoreUi::default(),
            previews: previews::PreviewsUi::default(),
            finder: finder::FinderUi::default(),
            crash_record: None,
            search: rune::TextEdit::new(""),
            pages: Pages::default(),
        }
    }
}

impl SettingsUi {
    /// The window left settings (Back to Drive, Esc, another section's lane, a link): nothing
    /// stays open for the next visit, which starts on the section's own pane.
    pub fn reset(&mut self) {
        self.show(Pane::General);
    }

    /// Show `pane` with nothing over it. Leaving Recent notifications marks its alerts seen
    /// (DW-0791: "New ones are marked until this page has been opened").
    pub fn show(&mut self, pane: Pane) {
        if self.pane == Pane::Recent && pane != Pane::Recent {
            self.source.mark_recent_seen();
        }
        self.pane = pane;
        self.bandwidth.tip = None;
        self.menu = None;
        self.pages.storage_location.open = false;
        self.dialog = None;
        self.toast = None;
        self.said = None;
        self.more.help = support::HelpUi::default();
    }

    /// Open a limit dialog on the stored limit (DW-0713, DW-0714).
    pub fn open_limit(&mut self, which: Kept) {
        let st = self.drive.storage();
        self.draft_gb = match which {
            Kept::Downloaded => st.downloaded.limit.gb,
            Kept::Previews => st.previews.limit.gb,
        };
        self.dialog = Some(Dialog::Limit(which));
    }

    /// What settings asked of the shell since the last call, oldest first.
    pub fn take_intents(&mut self) -> Vec<Intent> {
        std::mem::take(&mut self.intents)
    }

    pub fn ask(&mut self, intent: Intent) {
        self.menu = None;
        // Nothing takes these yet (the shell lane's); never more than the newest few are kept.
        if self.intents.len() >= INTENT_LIMIT {
            self.intents.remove(0);
        }
        self.intents.push(intent);
    }

    /// About › Check now: the row says Checking… until the updater answers.
    pub fn check_for_updates(&mut self) {
        self.source.check_for_updates();
        self.ask(Intent::CheckForUpdates);
    }

    /// The update's button (General's banner, the release notes): what it does now ([`source::Press`]). One press:
    /// "Restart to update", and "Try again" after a step of it failed, run the same thing.
    pub fn press_update(&mut self, press: source::Press) {
        match press {
            source::Press::Restart | source::Press::Retry => {
                self.source.restart_to_update();
                self.ask(Intent::RestartToUpdate);
            }
            source::Press::DownloadPage => self.ask(Intent::Web("download")),
            source::Press::Wait => {}
        }
    }

    /// The theme the source holds: the person's choice, or the system's. Views ask `theme::dark`.
    #[cfg(test)]
    pub fn dark(&self, system_dark: bool) -> bool {
        match self.source.theme() {
            ThemeChoice::System => system_dark,
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
        }
    }

    /// Whether `pane` draws from a source that answers for it (Drive's own panes ask `drive`).
    pub fn wired(&self, pane: Pane) -> bool {
        match pane {
            // Read from the reconciler, which answers on its own.
            Pane::Finder => cfg!(target_os = "macos"),
            Pane::Storage | Pane::Insights | Pane::Sync | Pane::Bandwidth | Pane::Diagnostics | Pane::Previews => {
                self.drive.wired(pane)
            }
            _ => self.source.wired(pane),
        }
    }

    /// Store new files in location `index`; says so in a toast when it took.
    pub fn choose_location(&mut self, index: usize) {
        if self.source.choose_location(index) {
            self.toast = Some("Storage location updated");
        }
    }

    /// The index of the current choice in a menu.
    pub fn chosen(&self, kind: MenuKind) -> usize {
        match kind {
            MenuKind::Theme => {
                let now = self.source.theme();
                ThemeChoice::ALL.iter().position(|c| *c == now).unwrap_or(0)
            }
            MenuKind::Channel => {
                let now = self.source.about().channel;
                Channel::ALL.iter().position(|c| *c == now).unwrap_or(0)
            }
            // A saved limit that is no preset is the menu's ninth item: Enter on it changes nothing.
            MenuKind::SpeedLimit(direction) => {
                bandwidth::chosen(self, direction).unwrap_or(bandwidth_data::PRESETS.len())
            }
            MenuKind::Location => self.source.locations().map_or(0, |l| l.chosen),
            MenuKind::DownloadLimit => usize::from(self.draft_gb != 0),
        }
    }

    /// Open the menu on its current choice, or close it.
    pub fn toggle_menu(&mut self, kind: MenuKind) {
        // The places menu is the page's own state.
        if kind == MenuKind::Location {
            let hot = self.chosen(kind);
            let page = &mut self.pages.storage_location;
            (page.open, page.hot) = (!page.open, hot);
            return;
        }
        self.menu = match self.menu {
            Some(open) if open.kind == kind => None,
            _ => Some(Menu {
                kind,
                hot: self.chosen(kind),
            }),
        };
    }

    /// Take item `index` of a menu, and close it. An index the menu does not have chooses nothing.
    pub fn choose(&mut self, kind: MenuKind, index: usize) {
        match kind {
            MenuKind::Theme => {
                if let Some(theme) = ThemeChoice::ALL.get(index) {
                    self.source.set_theme(*theme);
                    // Also for a source that keeps its choice to itself (the board's).
                    crate::theme::set_choice(self.source.theme());
                }
            }
            MenuKind::Channel => {
                if let Some(channel) = Channel::ALL.get(index) {
                    self.source.set_channel(*channel);
                }
            }
            MenuKind::SpeedLimit(direction) => {
                if let Some(limit) = bandwidth_data::PRESETS.get(index) {
                    self.drive.set_speed_limit(direction, *limit);
                }
            }
            // A place that cannot take files is no choice: the source refuses it.
            MenuKind::Location => self.choose_location(index),
            // Only the draft: Save stores it.
            MenuKind::DownloadLimit => match index {
                0 => self.draft_gb = 0,
                1 if self.draft_gb == 0 => {
                    let l = self.drive.storage().downloaded.limit;
                    let first = if l.gb > 0 { l.gb } else { DOWNLOAD_LIMIT_FIRST_GB };
                    self.draft_gb = first.clamp(l.min_gb, l.max_gb.max(l.min_gb));
                }
                _ => {}
            },
        }
        self.pages.storage_location.open = false;
        self.menu = None;
    }
}

/// The Menu key and Shift+F10: the keys that open the menu of the control in hand.
fn asks_menu(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    match ev.key {
        Key::ContextMenu => true,
        Key::Function(10) => m.shift && !m.ctrl && !m.alt && !m.cmd,
        _ => false,
    }
}

/// The places menu's keys while it is open: arrows, Home, End, Enter (a live place), Esc and Tab close it.
fn location_key(ui: &mut SettingsUi, ev: &KeyEvent) -> bool {
    let last = ui.source.locations().map_or(0, |l| l.choices.len().saturating_sub(1));
    let hot = ui.pages.storage_location.hot;
    let hot = match ev.key {
        Key::Down => (hot + 1).min(last),
        Key::Up => hot.saturating_sub(1),
        Key::Home => 0,
        Key::End => last,
        Key::Enter => {
            ui.choose(MenuKind::Location, hot);
            return true;
        }
        Key::Escape => {
            ui.pages.storage_location.open = false;
            return true;
        }
        Key::Tab => {
            ui.pages.storage_location.open = false;
            return false;
        }
        _ => return false,
    };
    ui.pages.storage_location.hot = hot;
    true
}

/// A pop-up row's keys beyond its press: the Menu key and Shift+F10 open its menu (the row's
/// choices), as on Windows.
pub fn menu_keys(row: El, kind: MenuKind) -> El {
    row.on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| {
        let asks = asks_menu(ev);
        if asks && s.settings.menu.is_none_or(|open| open.kind != kind) {
            s.settings.toggle_menu(kind);
        }
        asks
    })
}

/// The frames of this group that are built: the id, and what shows it on a fresh `State`.
/// (`main.rs` adds this table to its scenes; the shell lane registers it.)
#[allow(clippy::type_complexity)]
const BOARD_FRAMES: &[(&str, fn(&mut State))] = &[
    ("DW-0701", |s| open_on(s, "DW-0701")),
    ("DM-18-adding", |s| finder::show(s, FinderSetup::Adding, None, false)),
    ("DM-18-ready", |s| finder::show(s, FinderSetup::Ready, None, false)),
    ("DM-18-off", |s| finder::show(s, FinderSetup::UserDisabled, Some(FinderFailureReason::UserDisabled), false)),
    ("DM-18-failed", |s| finder::show(s, FinderSetup::Failed, Some(FinderFailureReason::Timeout), false)),
    ("DM-18-missing", |s| finder::show(s, FinderSetup::Missing, None, false)),
    ("DM-18-repair", |s| finder::show(s, FinderSetup::Ready, None, true)),
    ("DW-0781", |s| {
        s.settings.source = Box::new(BoardSettings::new().with_update_available());
        open_on(s, "DW-0701");
    }),
    ("DW-0782", |s| open_on(s, "DW-0782")),
    // Two states of this app's own (no board frame): the bundle was saved, and Get help.
    ("DW-0782b", |s| {
        open_on(s, "DW-0782");
        s.settings.drive = Box::new(drive::BoardDrive::new().with_bundle_saved());
    }),
    ("DW-0782c", |s| open_on(s, "DW-0782c")),
    ("DW-0787", |s| open_on(s, "DW-0787")),
    ("DW-0751", |s| open_on(s, "DW-0751")),
    ("DW-0789", |s| {
        open_on(s, "DW-0789");
        // The board draws the pointer over Beta.
        s.settings.menu = Some(Menu {
            kind: MenuKind::Channel,
            hot: 1,
        });
    }),
    ("DW-0789b", |s| open_on(s, "DW-0789b")),
    ("DW-0750", |s| open_on(s, "DW-0750")),
    ("DW-0750b", |s| {
        s.settings.source = Box::new(BoardSettings::new().with_notifications_off_in_windows());
        open_on(s, "DW-0750");
    }),
    // Two states of this app's own (no board frame): what the pane says over itself.
    ("DW-0750n", |s| {
        s.settings.source = Box::new(BoardSettings::new().with_account_alerts_not_read());
        open_on(s, "DW-0750");
    }),
    ("DW-0750u", |s| {
        s.settings.source = Box::new(BoardSettings::new().with_notifications_unconfirmed());
        open_on(s, "DW-0750");
        // A change Beebeeb refused while that stands: its toast, above the notice.
        s.settings.toast = Some(notifications::NOT_SAVED);
    }),
    ("DW-0791", |s| open_on(s, "DW-0791")),
    ("DW-0791b", |s| {
        s.settings.source = Box::new(BoardSettings::new().with_no_recent_alerts());
        open_on(s, "DW-0791");
    }),
    ("DW-0788", |s| open_on(s, "DW-0788")),
    ("DW-0788b", |s| {
        open_on(s, "DW-0788");
        s.settings.choose_location(1);
    }),
    ("DW-0788c", |s| {
        s.settings.source = Box::new(BoardSettings::new().with_location(2, true));
        open_on(s, "DW-0788");
    }),
    ("DW-0788d", |s| {
        s.settings.source = Box::new(BoardSettings::new().with_locations_failed());
        open_on(s, "DW-0788");
    }),
    ("DW-0746", |s| open_on(s, "DW-0746")),
    ("DW-0746b", |s| open_on(s, "DW-0746b")),
    ("DW-0746c", |s| open_on(s, "DW-0746c")),
    ("DW-0746d", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_repair_failed());
        open_on(s, "DW-0746");
    }),
    ("DW-0746e", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_metered_wait());
        open_on(s, "DW-0746");
    }),
    ("DW-0780", |s| open_on(s, "DW-0780")),
    ("DW-0712", |s| open_on(s, "DW-0712")),
    ("DW-0713", |s| open_on(s, "DW-0713")),
    ("DW-0714", |s| open_on(s, "DW-0714")),
    ("DW-0783", |s| open_on(s, "DW-0783")),
    ("DW-0783b", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_insights(drive::Insights::Loading));
        open_on(s, "DW-0783");
    }),
    ("DW-0783c", |s| {
        s.settings.drive = Box::new(
            drive::BoardDrive::new().with_insights(drive::Insights::Failed("Can't reach Beebeeb right now.".into())),
        );
        open_on(s, "DW-0783");
    }),
    ("DW-0783d", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_insights(drive::Insights::Empty));
        open_on(s, "DW-0783");
    }),
    ("DW-0785", |s| bandwidth::scene(s, "DW-0785")),
    ("DW-0785b", |s| bandwidth::scene(s, "DW-0785b")),
    ("DW-0785c", |s| bandwidth::scene(s, "DW-0785c")),
    ("DW-0785d", |s| bandwidth::scene(s, "DW-0785d")),
    ("DW-0785e", |s| bandwidth::scene(s, "DW-0785e")),
    ("DW-0785f", |s| bandwidth::scene(s, "DW-0785f")),
    ("DW-0786", |s| bandwidth::scene(s, "DW-0786")),
    ("DW-0786b", |s| bandwidth::scene(s, "DW-0786b")),
    ("DW-0786c", |s| bandwidth::scene(s, "DW-0786c")),
    ("DW-0786d", |s| bandwidth::scene(s, "DW-0786d")),
    ("DW-0790", |s| open_on(s, "DW-0790")),
    ("DW-0790b", |s| {
        // Showing the page exports nothing: the scene starts on a source that has just saved.
        s.settings.drive = Box::new(drive::BoardDrive::new().with_bundle_saved());
        open_on(s, "DW-0790b");
    }),
    ("DW-0784", |s| {
        open_on(s, "DW-0784");
        // The board draws the dialog two choices in: Lisbon trip open, Documents unchecked,
        // Day 1 checked.
        let draft = &mut s.settings.more.keep;
        draft.toggle_open("lisbon");
        draft.toggle("documents");
        draft.toggle("lisbon/day-1");
    }),
    ("DW-0784b", |s| {
        open_on(s, "DW-0784");
        let draft = &mut s.settings.more.keep;
        draft.toggle("documents");
        draft.toggle("lisbon/day-1");
        go(s, "DW-0784b");
    }),
    ("DW-0784c", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_keep(keep::Keep::Failed));
        open_on(s, "DW-0784");
    }),
    ("DW-0784d", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_keep(keep::Keep::Ready {
            folders: Vec::new(),
            total_mb: 0.0,
        }));
        open_on(s, "DW-0784");
    }),
    ("DW-0744", |s| open_on(s, "DW-0744")),
    ("DW-0744b", |s| {
        open_on(s, "DW-0744");
        // The board asks about 2K, the format as it is.
        s.settings.choose_previews(Some(previews::PreviewSize::K2), None);
        // The question with the cost, as the board draws it.
        s.settings.ask_apply();
    }),
    ("DW-0745", |s| {
        open_on(s, "DW-0744");
        s.settings.open_compare();
    }),
];

/// The board frames, then each page's own scenes (`scenes/<page>.rs`), as one list.
#[allow(clippy::type_complexity)]
pub const FRAMES: &[(&str, fn(&mut State))] = crate::join_scenes!(
    BOARD_FRAMES,
    scenes::about::SCENES,
    scenes::bandwidth::SCENES,
    scenes::diagnostics::SCENES,
    scenes::finder::SCENES,
    scenes::general::SCENES,
    scenes::insights::SCENES,
    scenes::keep::SCENES,
    scenes::notifications::SCENES,
    scenes::previews::SCENES,
    scenes::recent::SCENES,
    scenes::storage::SCENES,
    scenes::storage_location::SCENES,
    scenes::sync::SCENES,
);

pub(super) fn open_on(s: &mut State, frame: &'static str) {
    s.settings.reset();
    go(s, frame);
}

/// The section of this lane the shell's route shows, if it shows one.
fn routed(s: &State) -> Option<Pane> {
    match s.shell.app.screen() {
        Screen::Settings(SettingsPane::General) => Some(Pane::General),
        Screen::Settings(SettingsPane::Notifications) => Some(Pane::Notifications),
        Screen::Settings(SettingsPane::Storage) => Some(Pane::Storage),
        Screen::Settings(SettingsPane::SyncAndFileExplorer) => Some(Pane::Sync),
        Screen::Settings(SettingsPane::Bandwidth) => Some(Pane::Bandwidth),
        Screen::Settings(SettingsPane::ThumbnailsAndPreviews) => Some(Pane::Previews),
        _ => None,
    }
}

/// A board frame of this lane's as a state of settings: the pane, and what is open over it.
fn local(frame: &str) -> Option<(Pane, Option<Dialog>, Option<MenuKind>)> {
    Some(match frame {
        "DW-0701" | "DW-0781" => (Pane::General, None, None),
        "DW-0782" => (Pane::General, Some(Dialog::ReportProblem), None),
        "DW-0782c" => (Pane::Diagnostics, Some(Dialog::GetHelp), None),
        "DW-0787" => (Pane::General, None, Some(MenuKind::Theme)),
        "DW-0751" => (Pane::About, None, None),
        "DW-0789" => (Pane::About, None, Some(MenuKind::Channel)),
        "DW-0789b" => (Pane::About, Some(Dialog::ReleaseNotes), None),
        "DW-0750" | "DW-0750b" | "DW-0750n" | "DW-0750u" => (Pane::Notifications, None, None),
        "DW-0791" | "DW-0791b" => (Pane::Recent, None, None),
        "DW-0788" | "DW-0788b" | "DW-0788c" | "DW-0788d" => (Pane::StorageLocation, None, None),
        "DW-0746" | "DW-0746d" | "DW-0746e" => (Pane::Sync, None, None),
        "DW-0746b" => (Pane::Sync, Some(Dialog::TurnOffExplorer), None),
        "DW-0746c" => (Pane::Sync, Some(Dialog::Repair), None),
        "DW-0780" => (Pane::Sync, Some(Dialog::FreeUp), None),
        "DW-0712" => (Pane::Storage, None, None),
        "DW-0713" => (Pane::Storage, Some(Dialog::Limit(Kept::Previews)), None),
        "DW-0714" => (Pane::Storage, Some(Dialog::Limit(Kept::Downloaded)), None),
        "DW-0783" | "DW-0783b" | "DW-0783c" | "DW-0783d" => (Pane::Insights, None, None),
        "DW-0785" | "DW-0785b" | "DW-0785c" | "DW-0785e" | "DW-0785f" => (Pane::Bandwidth, None, None),
        "DW-0785d" => (
            Pane::Bandwidth,
            None,
            Some(MenuKind::SpeedLimit(bandwidth_data::Direction::Upload)),
        ),
        "DW-0786" | "DW-0786b" | "DW-0786c" | "DW-0786d" => (Pane::Bandwidth, None, None),
        "DW-0790" | "DW-0790b" => (Pane::Diagnostics, None, None),
        "DW-0784" | "DW-0784c" | "DW-0784d" => (Pane::Sync, Some(Dialog::Keep), None),
        "DW-0784b" => (Pane::Sync, Some(Dialog::KeepConfirm), None),
        "DW-0744" => (Pane::Previews, None, None),
        "DM-18" => (Pane::Finder, None, None),
        _ => return None,
    })
}

/// Brings what this lane holds in line with the shell's route. The shell calls it after every
/// change of route (`shell::host::dispatch`), because the route moves without a word to this
/// lane (Ctrl+, a link, the b's menu, Esc): what was open inside ANOTHER section, or before
/// the window left settings, is forgotten, so nothing is still open on the next visit.
pub fn sync(s: &mut State) {
    match routed(s) {
        Some(section) if s.settings.pane.section() == section => {
            let pane = s.settings.pane;
            s.settings.source.opened(pane);
            s.settings.drive.opened(pane);
        }
        Some(section) => {
            s.settings.show(section);
            s.settings.source.opened(section);
            s.settings.drive.opened(section);
        }
        None => {
            s.settings.reset();
            s.settings.drive.closed();
        }
    }
}

/// The update's button: with something unsaved in the window it asks first (the one unsaved-changes question), and
/// the answer presses on.
pub(crate) fn press_update_asking(s: &mut State, press: source::Press) {
    use crate::frames::viewers::unsaved_guard::{Then, ask, end_consent, holds};
    // A page in the browser ends nothing here.
    if press == source::Press::DownloadPage {
        return s.settings.press_update(press);
    }
    if press != source::Press::Wait {
        end_consent(s);
        s.global.update_pressed();
    }
    // Nothing typed is offered for dropping for an update that would be refused anyway.
    if press != source::Press::Wait && holds(s) && s.settings.source.update_refused_before_asking() {
        return;
    }
    if press != source::Press::Wait && ask(s, Then::Update) {
        return;
    }
    s.settings.press_update(press);
}

/// How soon the window looks again while a settings source's answer is still out.
pub const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

/// What the settings source's workers answered since the last frame (`SettingsSource::pump`),
/// for the shell's poll: `true` when the window must draw again. While an answer is still out
/// the loop is woken again in `POLL_EVERY`, never otherwise. Never calls the engine, never waits.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    crate::ui::settings_shell::report_depth(s);
    crate::frames::viewers::unsaved_guard::publish(s);
    // A closed gate takes the folders' names and the dialog that shows them with it.
    if s.shell.app.gate() != crate::shell::app::GateState::Ready {
        keep::forget(&mut s.settings);
    }
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    let here = kept_here::poll(s, tx);
    #[cfg(not(any(target_os = "windows", target_os = "macos", test)))]
    let here = false;
    let pumped = s.settings.source.pump();
    // A refusal of Drive's panes (Keep, Free up space, Pause) is the same toast.
    // A toast about the account's notifications belongs to their two panes: one that lands after the person
    // went elsewhere is not said over another pane.
    let showing = matches!(s.settings.pane, Pane::Notifications | Pane::Recent);
    let toast = pumped
        .toast
        .filter(|words| showing || notifications::toast_worked(words).is_none())
        .or_else(|| s.settings.drive.take_toast());
    if let Some(toast) = toast {
        s.settings.toast = Some(toast);
        s.settings.said = None;
    }
    // What Free up space freed: said in place of the toast before it ("Freeing up space…").
    let said = s.settings.drive.take_said();
    if let Some(words) = &said {
        s.settings.said = Some(words.clone());
        s.settings.toast = None;
    }
    // "Checking what the server has" is over when nothing is out any more. The check's answer took its place
    // above, or the check failed and the pane says so itself: either way it does not stay.
    let checked = toast.is_none() && !pumped.busy && s.settings.toast == Some(notifications::UNKNOWN);
    if checked {
        s.settings.toast = None;
    }
    if pumped.busy {
        tx.wake_after(POLL_EVERY);
    }
    // The update's hand-off (`engine_host::settings::updates`): the installer did not start after sync was stopped
    // for it, so sync starts again; or it started, so the app quits (the installer waits for that).
    if pumped.start_sync {
        s.shell.start_sync();
    }
    if pumped.restart {
        // A Mac's install service may no longer wait: a quit now could end with no app at all.
        let late = pumped.restart_by.is_some_and(|by| std::time::Instant::now() >= by);
        // Unsaved changes ask first. Sync starts again meanwhile: the installer may give up before the answer.
        if late || crate::frames::viewers::unsaved_guard::holds_restart(s, pumped.restart_by) {
            s.shell.start_sync();
            s.settings.source.update_held_back(!late);
        } else {
            tx.quit();
        }
    }
    if !s.settings.source.update_under_way() {
        crate::frames::viewers::unsaved_guard::end_consent(s);
    }
    here || pumped.changed || toast.is_some() || said.is_some() || checked || pumped.start_sync || pumped.restart
}

/// The frame a recent alert leads to.
pub fn frame_of(target: AlertTarget) -> &'static str {
    match target {
        AlertTarget::DevicesAndSessions => "DW-A55",
        AlertTarget::Shared => "DW-0501",
        AlertTarget::SharedRequests => "DW-0503",
        AlertTarget::SecurityLog => "DW-A77",
    }
}

/// The shell's name for a section of this lane's panes.
fn shell_pane(section: Pane) -> SettingsPane {
    match section {
        Pane::Notifications | Pane::Recent => SettingsPane::Notifications,
        Pane::Storage | Pane::Insights | Pane::StorageLocation => SettingsPane::Storage,
        Pane::Sync | Pane::Finder => SettingsPane::SyncAndFileExplorer,
        Pane::Bandwidth => SettingsPane::Bandwidth,
        Pane::Previews => SettingsPane::ThumbnailsAndPreviews,
        _ => SettingsPane::General,
    }
}

/// Go where a row, a button or a sidebar item points, and keep the shell's route in step:
/// the shell owns WHICH section of settings the window shows (and whether it shows settings
/// at all); this lane owns what is open inside a section.
pub fn go(s: &mut State, frame: &'static str) {
    // A sidebar section the shell routes and another lane draws.
    let foreign = match frame {
        "DW-A51" => Some(SettingsPane::Account),
        "DW-A52" => Some(SettingsPane::Security),
        "DW-A55" => Some(SettingsPane::DevicesAndSessions),
        "DW-0737" => Some(SettingsPane::Backups),
        _ => None,
    };
    if let Some(pane) = foreign {
        s.settings.reset();
        host::dispatch(s, Event::OpenSettings(pane));
        return;
    }
    // A recent alert's places: Shared holds the shares and the requests, Security the sign-in activity.
    match frame {
        "DW-0501" | "DW-0503" => {
            s.settings.reset();
            let shared = crate::shell::app::Route::section(crate::shell::app::Section::Shared);
            host::dispatch(s, Event::Navigate(shared));
            return;
        }
        // Storage's Trash row and the "Available offline" rows: settings closes, the section opens.
        "DW-0747" | "DW-0715" => {
            use crate::shell::app::{Route, Section};
            s.settings.reset();
            let section = if frame == "DW-0747" { Section::Trash } else { Section::AvailableOffline };
            host::dispatch(s, Event::Navigate(Route::section(section)));
            return;
        }
        "DW-A77" => {
            s.settings.reset();
            crate::frames::account::go(s, frame);
            return;
        }
        _ => {}
    }
    // "Show the guide again": settings closes and the guide runs on Files (DW-0701's action).
    if frame == "DW-0380" {
        s.settings.reset();
        if matches!(s.shell.app.screen(), Screen::Settings(_)) {
            // Leaving settings, whatever level the page is on (Esc keeps a sub-page for itself).
            s.shell.app.set_settings_depth(0);
            host::dispatch(s, Event::Escape);
        }
        crate::frames::signin::setup::guide::start(s);
        return;
    }
    if frame == "DW-0401" {
        s.settings.reset();
        // Only settings is this lane's to close: in Drive, Esc belongs to what is open there.
        if matches!(s.shell.app.screen(), Screen::Settings(_)) {
            // Leaving settings, whatever level the page is on (Esc keeps a sub-page for itself).
            s.shell.app.set_settings_depth(0);
            host::dispatch(s, Event::Escape);
        }
        return;
    }
    let local = local(frame).filter(|_| s.settings.source.opens(frame));
    let Some((pane, dialog, menu)) = local else {
        // Not a frame of this lane's: asked of the shell, and the window stays where it is.
        let ui = &mut s.settings;
        (ui.dialog, ui.toast) = (None, None);
        ui.ask(Intent::Show(frame));
        return;
    };
    // The shell's route first (it follows the pane's section), then what is open inside it.
    let want = shell_pane(pane.section());
    if s.shell.app.screen() != Screen::Settings(want) {
        host::dispatch(s, Event::OpenSettings(want));
    }
    let ui = &mut s.settings;
    ui.show(pane);
    ui.source.opened(pane);
    ui.drive.opened(pane);
    if pane == Pane::Finder {
        finder::open(ui);
    }
    match dialog {
        Some(Dialog::Limit(which)) => ui.open_limit(which),
        Some(Dialog::Keep) => keep::open(ui),
        Some(Dialog::KeepConfirm) => keep::open_question(ui),
        // A report starts on no export's answer: one from earlier is not this dialog's.
        Some(Dialog::ReportProblem) => {
            ui.drive.forget_bundle();
            ui.dialog = Some(Dialog::ReportProblem);
        }
        other => ui.dialog = other,
    }
    if let Some(kind) = menu {
        ui.toggle_menu(kind);
    }
}

/// Show the frame `id` on `s` (a scene). `false`: this group has not built it.
#[cfg(test)]
pub fn scene(id: &str, s: &mut State) -> bool {
    match FRAMES.iter().find(|(frame, _)| *frame == id) {
        Some((_, apply)) => {
            apply(s);
            true
        }
        None => false,
    }
}

impl Pane {
    /// The sidebar section a pane belongs to (a pane opened from General stays under General).
    pub fn section(self) -> Pane {
        match self {
            Pane::General | Pane::About | Pane::Diagnostics => Pane::General,
            Pane::Notifications | Pane::Recent => Pane::Notifications,
            Pane::Storage | Pane::Insights | Pane::StorageLocation => Pane::Storage,
            Pane::Sync | Pane::Finder => Pane::Sync,
            Pane::Bandwidth => Pane::Bandwidth,
            Pane::Previews => Pane::Previews,
        }
    }
}

/// The sidebar page a pane belongs to (a pane opened from General stays under General).
fn section_page(pane: Pane) -> SettingsPage {
    match pane.section() {
        Pane::General => SettingsPage::General,
        Pane::Notifications => SettingsPage::Notifications,
        Pane::Storage | Pane::Previews => SettingsPage::Storage,
        _ => SettingsPage::Sync,
    }
}

fn sidebar(s: &State, pane: Pane, t: &Theme) -> El {
    shell::app_sidebar(
        section_page(pane),
        crate::frames::account::head(s),
        shell::SearchField::of(&s.settings.search),
        go,
        t,
    )
}

/// Whether the page shown is a sub-page of this lane (About under General): Esc goes up first.
pub fn deeper(s: &State) -> bool {
    let ui = &s.settings;
    routed(s).is_some_and(|section| ui.pane.section() == section.section() && ui.pane != ui.pane.section())
}

/// Esc inside a page of this lane that has a level above it (About to General, Recent to Notifications). `true`: went up.
pub fn up_inside(s: &mut State) -> bool {
    let ui = &mut s.settings;
    let section = ui.pane.section();
    if ui.pane != section {
        ui.show(section);
        return true;
    }
    false
}

/// The window while settings is open.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let ui = &s.settings;
    // The shell says which section shows. What this lane has open inside a section counts
    // only while it belongs to that section (`sync` forgets the rest on the next input).
    let section = routed(s).unwrap_or(Pane::General);
    let inside = ui.pane.section() == section;
    let pane = if inside { ui.pane } else { section };
    // A pane nothing answers for yet (a build that ships before the engine lane wires it):
    // the shell's "not built yet" frame, never a pane of sample values.
    if !ui.wired(pane) {
        return placeholder::window(s, cx, registry::group_for(&s.shell.app));
    }
    // Keyboard as Windows has it: Tab visits every control, Space and Enter press the focused
    // one (Rune's default leaves Enter on a button to the default button, as macOS does).
    cx.web_focus();
    let t = tokens::theme(crate::theme::dark(cx));
    let (pane_el, overlay) = match pane {
        Pane::General => general::pane(ui, &t),
        Pane::About => about::pane(ui, &t),
        Pane::StorageLocation => storage_location::pane(ui, &t),
        Pane::Notifications => notifications::pane(ui, &t),
        Pane::Recent => recent::pane(ui, &t),
        Pane::Storage => storage::pane(ui, &t),
        Pane::Insights => insights::pane(ui, &t),
        Pane::Sync => sync::pane(ui, &t),
        Pane::Finder => finder::pane(ui, &t),
        Pane::Bandwidth => bandwidth::pane(ui, &t),
        Pane::Diagnostics => diagnostics::pane(ui, &t),
        // A source that does not answer for this pane: the same "not built yet" frame.
        Pane::Previews if ui.drive.photo_previews() == previews::PhotoPreviews::Unavailable => {
            return placeholder::window(s, cx, registry::group_for(&s.shell.app));
        }
        Pane::Previews => previews::pane(ui, &t),
    };
    let overlay = overlay.filter(|_| inside);
    let mut body = row()
        .key("body")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        // The sidebar and the page are F6 stops, as in account's sections (`ui::focus::pane`).
        .child(focus::pane(
            row().h_full().child(sidebar(s, pane, &t)),
            SIDEBAR_PANE,
        ))
        .child(focus::pane(
            row().grow(1.0).min_w(0.0).h_full().child(pane_el),
            PAGE_PANE,
        ));
    if let Some(overlay) = overlay {
        body = body.child(overlay);
    }
    col()
        .key("window")
        .role("window")
        .label(format!("{}, Settings", s.identity.main_window_title()))
        .on_key(on_key)
        .w_full()
        .h_full()
        .fill(t.surface)
        .child(caption::caption_bar(s.identity.main_window_title(), &t, cx))
        .child(body)
}

/// Settings' keyboard. Esc closes what is open, innermost first: a menu, then settings.
/// A menu takes the arrows, Home, End and Enter. Everything else is Rune's (Tab, Space,
/// Enter on the focused control).
pub fn on_key(s: &mut State, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    // Only a route that moved without this lane is caught up with: a key opens no pane, and an opened pane is read again.
    if routed(s) != Some(s.settings.pane.section()) {
        sync(s);
    }
    let ui = &mut s.settings;
    if ui.pane == Pane::StorageLocation {
        if ui.pages.storage_location.open {
            return location_key(ui, ev);
        }
        // The page's one pop-up: the Menu key opens it (when the places are known).
        if asks_menu(ev) && ui.source.locations().is_some() {
            ui.toggle_menu(MenuKind::Location);
            return true;
        }
    }
    if let Some(Menu { kind, hot }) = ui.menu {
        let last = kind.labels().len().saturating_sub(1);
        let hot = match ev.key {
            Key::Down => (hot + 1).min(last),
            Key::Up => hot.saturating_sub(1),
            Key::Home => 0,
            Key::End => last,
            Key::Enter => {
                ui.choose(kind, hot);
                return true;
            }
            Key::Escape => {
                ui.menu = None;
                return true;
            }
            Key::Tab => {
                ui.menu = None;
                return false;
            }
            _ => return false,
        };
        ui.menu = Some(Menu { kind, hot });
        return true;
    }
    match ev.key {
        // The report and Get help close as their Cancel does: a crash record already saved is not kept for the next.
        Key::Escape if matches!(ui.dialog, Some(Dialog::ReportProblem | Dialog::GetHelp)) => {
            diagnostics::close(s);
            true
        }
        Key::Escape if ui.dialog.is_some() => {
            ui.dialog = None;
            true
        }
        Key::Escape => shell::esc_up(s),
        _ => shell::search_key(s, ev),
    }
}

/// Every `Intent::Open` target the panes can raise, and the file that takes it (`shell::settings_open`).
#[allow(dead_code)] // the shell lane reads it
pub const OPEN_TARGETS: [&str; 12] = [
    "finder-show-app",
    "finder-open",
    "kept-folder-show",
    "kept-folder-dismiss",
    "login-items-and-extensions",
    "log-folder",
    "open-source-licences",
    "privacy",
    "export-my-data",
    "file-explorer",
    "support-bundle",
    "choose-photo",
];

/// Frames a pane may hand the shell with `Intent::Show` where the shell has nothing to open: the tray flyout's
/// states, which follow the sync state that changed in the same press.
pub const TRAY_FRAMES: [&str; 3] = ["DW-1203", "DW-1204", "DW-1212"];
