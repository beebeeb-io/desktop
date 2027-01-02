//! General (A-general): Appearance and startup, Updates and about, Help, on the grid kit. The update card sits above
//! them while a newer version is on offer (A-general-update); the Theme and Release channel menus, the release notes
//! and the report dialog open over the page.
//!
//! Every control keeps what it did on the old page (GEN-01..04, GEN-08..11, ABT-02..05, SYN-06); only its place, its
//! row end and its words changed. Privacy, Export my data and Storage location left General (Account and Storage
//! have them). The one-press update rule stays: ONE "Restart to update" (FRAMES.md).

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::kit;
use crate::ui::menu::{self, Entry};
use crate::ui::settings_controls::{self as controls, Emphasis};
use crate::ui::settings_grid::{self as grid_kit, grid, End, Header, Row};
use crate::ui::settings_list::{self as lists, Item};
use crate::ui::settings_notice as notices;
use crate::ui::skin::{self, Skin};
use crate::State;
use rune::{col, el, row as hrow, Align, El, Side, Tx};

use super::diagnostics::{self, Bundle};
use super::source::{Os, Press, Update, UpdateCheck, UPDATE_CAPTION};
use super::{Dialog, Intent, Menu, MenuKind, SettingsUi, support};
use crate::engine_host::drive_settings::tools::Topic;
use crate::ui::settings_dialog::{self as dialogs, Weight};

const UPDATES_LINE: &str = "Beebeeb checks for updates at launch and every 4 hours.";
const NO_UPDATER_SUB: &str = "Unavailable in this test build";

/// The points the open menus hang from: the pop-up end of their rows.
pub const THEME_ANCHOR: &str = "row-general-theme-menu-at";
pub const CHANNEL_ANCHOR: &str = "row-general-channel-menu-at";
/// The menus are as wide as the board draws them (268 at 2x).
const MENU_W: f32 = 134.0;

/// The OS this page speaks of: the skin's (a `--skin win` render says Windows on a Mac too).
fn os() -> Os {
    match skin::current() {
        Skin::Mac => Os::Mac,
        Skin::Windows => Os::Windows,
    }
}

/// "Follows macOS" (the row's line has no full stop on the frames).
fn theme_says(ui: &SettingsUi) -> String {
    ui.source.general().theme.says_on(os()).trim_end_matches('.').to_string()
}

fn starts_with() -> &'static str {
    match os() {
        Os::Windows => "Beebeeb starts with Windows",
        Os::Mac => "Beebeeb starts with macOS",
        Os::Other => "Beebeeb starts with the system",
    }
}

/// The login row's second line: what is so while the switch is on, and while it is off.
fn login_says(on: bool) -> &'static str {
    if on {
        starts_with()
    } else {
        "After a restart nothing syncs until you open it"
    }
}

/// Check for updates' second line: where the check stands, without a closing full stop.
fn check_says(ui: &SettingsUi, version: &str) -> String {
    let a = ui.source.about();
    match &a.check {
        UpdateCheck::Checking => "Checking…".into(),
        UpdateCheck::Failed => "Couldn't check for updates. Try again in a moment".into(),
        UpdateCheck::Working(words) => words.clone(),
        check => match ui.source.general().update {
            Update::Available { .. } => format!("Version {version} · update available"),
            // The notice above the page says the rest ([`refused_notice`]).
            Update::Current if matches!(check, UpdateCheck::Said(_)) => format!("Version {version}"),
            Update::Current => format!("Version {version} · up to date"),
        },
    }
}

/// The pane, and the menu or dialog over it when one is open.
pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let g = ui.source.general();
    let a = ui.source.about();
    let live = ui.source.updates_available();

    // Appearance and startup.
    let login = ui.drive.sync().open_at_login;
    let appearance = grid_kit::group(
        "group-general-appearance",
        Some("Appearance and startup"),
        vec![
            super::menu_keys(
                grid_kit::row(
                    "row-general-theme",
                    Row::new(
                        &ic::THEME,
                        "Theme",
                        End::Menu {
                            choice: g.theme.label().into(),
                            menu_at: THEME_ANCHOR.into(),
                        },
                    )
                    .description(theme_says(ui)),
                    t,
                )
                .on_press(|s: &mut State| s.settings.toggle_menu(MenuKind::Theme)),
                MenuKind::Theme,
            ),
            grid_kit::row(
                "row-general-login",
                Row::new(&ic::POWER, "Open Beebeeb when you log in", End::Switch { on: login, enabled: true })
                    .description(login_says(login)),
                t,
            )
            .on_press(move |s: &mut State| s.settings.drive.set_open_at_login(!login)),
        ],
        None,
        t,
    );

    // Updates and about. A build with no updater shows the rows, disabled, and says why.
    let checking = matches!(a.check, UpdateCheck::Checking | UpdateCheck::Working(_));
    let mut check = grid_kit::row(
        "row-general-check",
        Row::new(
            &ic::DOWNLOAD_TRAY,
            "Check for updates",
            End::Button {
                label: "Check now".into(),
                asks: false,
            },
        )
        .description(if live { check_says(ui, &g.version) } else { NO_UPDATER_SUB.into() }),
        t,
    );
    check = if !live || checking {
        check.disabled(true).focusable(false)
    } else {
        check.on_press(|s: &mut State| s.settings.check_for_updates())
    };
    let mut channel = grid_kit::row(
        "row-general-channel",
        Row::new(
            &ic::SYNC,
            "Release channel",
            End::Menu {
                choice: a.channel.label().into(),
                menu_at: CHANNEL_ANCHOR.into(),
            },
        )
        .description(if live { a.channel.says().trim_end_matches('.').to_string() } else { NO_UPDATER_SUB.into() }),
        t,
    );
    channel = if live {
        channel.on_press(|s: &mut State| s.settings.toggle_menu(MenuKind::Channel))
    } else {
        channel.disabled(true).focusable(false)
    };
    let mut rows = vec![check];
    // The release notes open only where the source has notes (a newer version on offer): no dead row otherwise.
    let notes_open = ui.source.opens("DW-0789b") && matches!(g.update, Update::Available { .. });
    if notes_open {
        rows.push(
            grid_kit::row(
                "row-general-notes",
                Row::new(
                    &ic::DOCUMENT,
                    "Release notes",
                    End::Button {
                        label: "Show".into(),
                        asks: false,
                    },
                )
                .description(format!("What changed in {}", a.notes.version)),
                t,
            )
            .on_press(|s: &mut State| s.settings.dialog = Some(Dialog::ReleaseNotes)),
        );
    }
    rows.push(super::menu_keys(channel, MenuKind::Channel));
    // The chosen channel is behind this Mac's version: said, nothing is installed and nothing is offered.
    if let Some(older) = &a.older {
        rows.push(grid_kit::row(
            "row-general-older",
            Row::new(
                &ic::INFO,
                format!("Newest on {}", older.channel.label()),
                End::Value(older.version.clone()),
            )
            .description(format!(
                concat!("Older than the one on ", beebeeb_engine::device_word!(), ", from {}. Nothing is installed"),
                older.from.label()
            )),
            t,
        ));
    }
    rows.push(
        grid_kit::row(
            "row-general-about",
            Row::new(&ic::INFO, "About Beebeeb", End::Arrow(None)).description("Version details, source code and licences"),
            t,
        )
        .on_press(|s: &mut State| super::go(s, "DW-0751")),
    );
    rows.push(
        grid_kit::row(
            "row-general-terms",
            Row::new(&ic::DOCUMENT, "Terms and privacy policy", End::External).description("Opens on beebeeb.io"),
            t,
        )
        .on_press(|s: &mut State| s.settings.ask(Intent::Web("terms-and-privacy-policy"))),
    );
    let updates = grid_kit::group(
        "group-general-updates",
        Some("Updates and about"),
        rows,
        Some(if live { UPDATES_LINE } else { super::about::NO_UPDATER_LINE }),
        t,
    );

    let help = grid_kit::group(
        "group-general-help",
        Some("Help"),
        vec![
            grid_kit::row(
                "row-general-report",
                Row::new(
                    &ic::CHAT,
                    "Help and report a problem",
                    End::Button {
                        label: "Report".into(),
                        asks: true,
                    },
                )
                .description("Tell us what went wrong"),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0782")),
            grid_kit::row(
                "row-general-diagnostics",
                Row::new(&ic::ACTIVITY, "Diagnostics", End::Arrow(None)).description("App activity and a support bundle"),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0790")),
            grid_kit::row(
                "row-general-guide",
                Row::new(
                    &ic::LAPTOP,
                    "Show the guide again",
                    End::Button {
                        label: "Show".into(),
                        asks: false,
                    },
                )
                .description("The short tour from when you started"),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0380")),
        ],
        None,
        t,
    );

    let mut body = Vec::new();
    if let Update::Available { version, press, says } = &g.update {
        body.push(update_card(version, *press, says.as_deref(), t));
    } else if let UpdateCheck::Said(words) = &a.check {
        body.push(refused_notice(words, t));
    }
    body.extend([appearance, updates, help]);

    let overlay = match ui.dialog {
        Some(Dialog::ReportProblem) => Some(report_problem(ui, t)),
        Some(Dialog::ReleaseNotes) => Some(super::about::release_notes(ui, t)),
        // A menu in front of the pane wins; else what went wrong (or "Copied") is said over the pane (GEN-11).
        _ => menu_over(ui, t).or_else(|| ui.toast.map(|words| notices::toast(0, words, t))),
    };
    let header = Header::new("General").description("How Beebeeb looks, starts and updates, and where to get help.");
    (grid_kit::page(header, body, t), overlay)
}

/// Why an update was not installed while no newer version is known (offline, or the launch check has not answered): the
/// update card says it otherwise. A row's line is cut at one line, so it is not said there.
fn refused_notice(words: &str, t: &Theme) -> El {
    let notice = grid_kit::Notice {
        tone: grid_kit::NoticeTone::Error,
        text: words.into(),
        action: None,
    };
    grid_kit::notice("general-update-refused", notice, t)
}

/// The update card: the one primary action of this view, Amber. One press, Restart to update: download, check,
/// install (owner ruling 2026-11-15); while it is worked on the button waits and the line says the step it is at.
/// After a step failed the symbol is red and the button says Try again, or Open download page where that cannot help.
fn update_card(version: &str, press: Press, says: Option<&str>, t: &Theme) -> El {
    let failed = matches!(press, Press::Retry | Press::DownloadPage);
    let mut action = controls::button(0, press.label(), None, Emphasis::Primary, t);
    action = if press == Press::Wait {
        action.disabled(true).focusable(false)
    } else {
        action.on_press(move |s: &mut State| super::press_update_asking(s, press))
    };
    let symbol = if failed {
        el().key("summary-update-symbol")
            .w(grid::SYMBOL)
            .h(grid::SYMBOL)
            .radius(10.0)
            .fill(t.red.alpha(0.08))
            .box_shadow(kit::ring(1.0, t.red.alpha(0.30)))
            .center()
            .child(kit::glyph(
                "summary-update-symbol-icon",
                &ic::WARN_CIRCLE,
                20.0,
                crate::theme::tokens::red_text(t.dark),
            ))
    } else {
        el().key("summary-update-symbol")
            .w(grid::SYMBOL)
            .h(grid::SYMBOL)
            .radius(10.0)
            .fill(t.paper3)
            .center()
            .child(kit::glyph("summary-update-symbol-icon", &ic::DOWNLOAD_TRAY, 20.0, t.text))
    };
    hrow()
        .key("summary-update")
        .w_full()
        .px(grid::SUMMARY_PAD)
        .py(grid::SUMMARY_PAD)
        .gap(14.0)
        .center_y()
        .radius(grid::CARD_RADIUS)
        .fill(t.card)
        .box_shadow(kit::ring(kit::HAIR, t.separator))
        .child(symbol)
        .child(
            col()
                .key("summary-update-text")
                .grow(1.0)
                .min_w(0.0)
                .child(kit::label(
                    "summary-update-title",
                    format!("Version {version} is available"),
                    grid::SUMMARY_TITLE,
                    t.text,
                ))
                .child(
                    kit::label(
                        "summary-update-line",
                        says.unwrap_or(UPDATE_CAPTION),
                        grid::PAGE_DESC,
                        t.text_secondary,
                    )
                    .wrap(),
                ),
        )
        .child(el().key("summary-update-button").child(action))
}

/// The open Theme or Release channel menu, hung from its row's pop-up button (right edges level, 5 below).
fn menu_over(ui: &SettingsUi, t: &Theme) -> Option<El> {
    let open = ui.menu.filter(|m| matches!(m.kind, MenuKind::Theme | MenuKind::Channel))?;
    let now = ui.chosen(open.kind);
    let entries: Vec<Entry> = open
        .kind
        .labels()
        .into_iter()
        .enumerate()
        .map(|(i, label)| Entry::check(label, label, i == now))
        .collect();
    let anchor = if open.kind == MenuKind::Theme { THEME_ANCHOR } else { CHANNEL_ANCHOR };
    Some(
        menu::menu_compact(
            "menu-0",
            open.kind.name(),
            MENU_W,
            &entries,
            Some(open.hot),
            t,
            |s: &mut State, i: usize, _: &mut Tx| {
                if let Some(m) = s.settings.menu {
                    s.settings.choose(m.kind, i);
                }
            },
            |s: &mut State, i: usize| {
                if let Some(m) = s.settings.menu {
                    s.settings.menu = Some(Menu { kind: m.kind, hot: i });
                }
            },
            |s: &mut State, _: &mut Tx| s.settings.menu = None,
        )
        .anchored(anchor, Side::Bottom, Align::End, 5.0),
    )
}

/// Report a problem (DW-0782): what the support bundle holds and leaves out, before it is saved; the person sends the
/// email themselves. The crash record "Send a report" attached after a crash (`shell::crash_notice`) is shown here word
/// for word before it goes into the bundle.
///
/// The dialog does not end with the press of "Save and write email": the email app it opens may ask for an account
/// (a Mac with none) and the person comes back. So it goes on to say where the file is (with Show in Finder) and keeps
/// the address of support and the buttons that copy it and the message (`support::block`), which it shows from the
/// start, too.
fn report_problem(ui: &SettingsUi, t: &Theme) -> El {
    const WORDS: &str = concat!("Beebeeb saves a support bundle on ", beebeeb_engine::device_word!(), " and opens an email to support@beebeeb.io in your email app. Read the file, then attach it and send the email yourself. Support sees the address you send it from, as with any email.");
    let bundle = ui.drive.diagnostics().bundle;
    let file = match &bundle {
        Bundle::Saved { file, .. } => Some(file.as_str()),
        _ => None,
    };
    let mut body = Vec::new();
    match &bundle {
        // Saved: where it is, what the email app may do, and the way that needs none.
        Bundle::Saved { .. } => body.extend(diagnostics::note(&bundle, SHOW_BUTTON, t)),
        // Not saved: why, and the way to support that needs no file.
        Bundle::Failed(_) => body.extend(diagnostics::note(&bundle, SHOW_BUTTON, t)),
        Bundle::None | Bundle::Saving => body.extend(what_is_in_the_bundle(WORDS, ui, t)),
    }
    body.push(support::block(8, 2, Topic::Problem, file, ui.more.help.copied, t));
    let saved = matches!(bundle, Bundle::Saved { .. });
    let failed = matches!(bundle, Bundle::Failed(_));
    let foot = if saved {
        vec![dialogs::button(0, "Done", Weight::Primary, t)
            .default_button()
            .autofocus()
            .on_press(diagnostics::close)]
    } else {
        let saving = matches!(bundle, Bundle::Saving);
        let mut save = dialogs::button(
            0,
            if saving {
                "Saving…"
            } else if failed {
                "Try again"
            } else {
                "Save and write email"
            },
            Weight::Primary,
            t,
        );
        save = if saving {
            save.opacity(0.45).disabled(true)
        } else {
            save.default_button().autofocus().on_press(|s: &mut State| {
                s.settings.ask(Intent::SaveBundleAndWriteEmail);
                // The press exports, once; showing the page (`go`) never does. An attached crash record goes in the
                // bundle, and its file is deleted once the bundle is saved. The dialog stays: it says where the file
                // went, and keeps the way to support that needs no email app.
                // The record stays until the bundle is saved and the dialog closed (`diagnostics::close`): a Try again
                // after a failed save sends the same bundle, crash record included.
                match s.settings.crash_record.clone() {
                    Some(record) => s.settings.drive.export_bundle_with_crash(record),
                    None => s.settings.drive.export_bundle(),
                }
            })
        };
        let leave = dialogs::button(1, if failed { "Close" } else { "Cancel" }, Weight::Quiet, t);
        vec![save, leave.on_press(diagnostics::close)]
    };
    dialogs::pane::dialog_scrolling("Report a problem", 480.0, "Report a problem", None, body, foot, t)
        .modal(false, diagnostics::close)
}

/// The button of the "Saved" note in the dialog: after the dialog's own foot (0, 1) and the copy buttons (2, 3).
const SHOW_BUTTON: usize = 4;

/// What the report says before anything is saved: what the bundle holds and what is taken out of it first (the
/// engine's words for both, `support_bundle_api::{HOLDS, REMOVED, KEPT}`), the crash record when one is attached.
fn what_is_in_the_bundle(words: &str, ui: &SettingsUi, t: &Theme) -> Vec<El> {
    use beebeeb_engine::app::support_bundle_api::{HOLDS, KEPT, REMOVED};
    let plain = |l: usize, i: usize, icon: &'static rune::Icon, title: &str, ruled: bool| {
        let mut it = Item::new(Some(icon), title);
        if ruled {
            it = it.ruled();
        }
        lists::item(l, i, &it, t)
    };
    let at = words.find(support::ADDRESS).unwrap_or(0);
    let address = at..at + support::ADDRESS.len();
    let mut body = vec![dialogs::para_rich(0, words, std::slice::from_ref(&address), t).selectable(true)];
    if let Some(record) = ui.crash_record.as_ref() {
        let text = crate::shell::crash_notice::attached_text(record);
        body.push(lists::list(
            7,
            Some("Attached: why Beebeeb closed last time"),
            text.lines().enumerate().map(|(i, line)| lists::item(7, i, &Item::new(None, line), t)).collect(),
            Some(
                "The app version, which part stopped and where in Beebeeb's own code. No file names, paths, email address, keys or tokens.",
            ),
            t,
        ));
    }
    body.push(lists::list(
        4,
        Some("In the bundle"),
        HOLDS
            .iter()
            .enumerate()
            .map(|(i, (_, says))| plain(4, i, &ic::CHECK, says, i > 0))
            .collect(),
        None,
        t,
    ));
    body.push(lists::list(
        5,
        Some("Removed first"),
        REMOVED
            .iter()
            .enumerate()
            .map(|(i, says)| plain(5, i, &ic::CLOSE_X, says, i > 0))
            .collect(),
        Some(KEPT),
        t,
    ));
    body
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;

#[cfg(test)]
mod tests {
    use super::super::source::{Os, ThemeChoice};

    #[test]
    fn theme_row_names_the_os_it_follows() {
        assert_eq!(ThemeChoice::System.says_on(Os::Windows), "Follows Windows.");
        assert_eq!(ThemeChoice::System.says_on(Os::Mac), "Follows macOS.");
        assert_eq!(ThemeChoice::System.says_on(Os::Other), "Follows the system.");
        assert_eq!(ThemeChoice::Light.says_on(Os::Mac), "Always light.");
        assert_eq!(ThemeChoice::Dark.says_on(Os::Mac), "Always dark.");
        #[cfg(target_os = "macos")]
        assert_eq!(ThemeChoice::System.says(), "Follows macOS.");
    }

    #[test]
    fn the_login_row_says_what_is_so() {
        assert_eq!(super::login_says(true), super::starts_with());
        assert_eq!(super::login_says(false), "After a restart nothing syncs until you open it");
    }

    /// Every settings frame, drawn with this Mac's words, holds no Windows-only word.
    #[cfg(target_os = "macos")]
    #[test]
    fn no_settings_frame_says_a_windows_word_on_a_mac() {
        let bad = [
            "Windows",
            "Explorer",
            "this PC",
            "This PC",
            " PC ",
            "Hello",
            "Start menu",
            "OneDrive",
        ];
        let mut found = Vec::new();
        for (id, _) in super::super::FRAMES {
            let mut state = crate::init();
            if !super::super::scene(id, &mut state) {
                continue;
            }
            let env = rune::Env {
                system_dark: false,
                scale: 2.0,
            };
            let mut rt = rune::Runtime::new(state, crate::view, (958.0, 718.0), env);
            rt.frame(0.0);
            rt.frame(0.016);
            for e in rt.elements() {
                for said in [e.text.as_deref(), e.label.as_deref()].into_iter().flatten() {
                    let padded = format!(" {said} ");
                    if let Some(w) = bad.iter().find(|w| padded.contains(**w)) {
                        found.push(format!("{id} {}: {w}: {said}", e.key.as_deref().unwrap_or("")));
                    }
                }
            }
        }
        found.sort();
        found.dedup();
        assert!(found.is_empty(), "Windows words on a Mac:\n{}", found.join("\n"));
    }
}
