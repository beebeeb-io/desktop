//! General (DW-0701), with a new version available (DW-0781), and the Theme menu open (DW-0787).

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::settings_controls::{self as controls, Emphasis};
use crate::ui::settings_list::{self as lists, Item, Role, Trailing};
use crate::ui::settings_notice as notices;
use crate::ui::settings_shell as shell;
use crate::State;
use rune::El;

use super::diagnostics::{self, Bundle};
use super::source::{Press, Update, UPDATE_CAPTION};
use super::{Dialog, Intent, MenuKind, SettingsUi, support};
use crate::engine_host::drive_settings::tools::Topic;
use crate::ui::settings_dialog::{self as dialogs, Weight};

/// Where the Theme menu drops, from its row's top-left corner: over its pop-up button, the
/// board's place (DW-0787: the menu at 700, 118 over the row at 254, 115).
const THEME_MENU_AT: (f32, f32) = (446.0, 3.0);

/// The pane, and the menu over it when one is open.
pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let g = ui.source.general();
    let menu_open = ui.menu.is_some_and(|m| m.kind == MenuKind::Theme);

    let appearance = lists::roving_list(
        0,
        Some("Appearance"),
        vec![super::menu_keys(
            lists::item(
                0,
                0,
                &Item::new(Some(&ic::THEME), "Theme")
                    .sub(g.theme.says())
                    .trailing(Trailing::Pop {
                        choice: g.theme.label().into(),
                        open: menu_open,
                        menu_at: THEME_MENU_AT,
                    })
                    .role(Role::PopUp),
                t,
            )
            .on_press(|s: &mut State| s.settings.toggle_menu(MenuKind::Theme)),
            MenuKind::Theme,
        )],
        None,
        t,
    );

    let help = lists::roving_list(
        1,
        Some("Help"),
        vec![
            lists::item(1, 0, &Item::new(Some(&ic::INFO), "Show the guide again").opens(), t)
                .on_press(|s: &mut State| super::go(s, "DW-0380")),
            lists::item(
                1,
                1,
                &Item::new(Some(&ic::CHAT), "Help and report a problem").opens(),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0782")),
            lists::item(
                1,
                2,
                &Item::new(Some(&ic::ACTIVITY), "Diagnostics")
                    .sub("App activity and a support bundle")
                    .opens(),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0790")),
        ],
        None,
        t,
    );

    let privacy = lists::roving_list(
        2,
        Some("Privacy and data"),
        vec![
            lists::item(
                2,
                0,
                &Item::new(Some(&ic::SHIELD), "Privacy")
                    .trailing(Trailing::External)
                    .role(Role::Link),
                t,
            )
            .on_press(|s: &mut State| s.settings.ask(Intent::Open("privacy"))),
            lists::item(
                2,
                1,
                &Item::new(Some(&ic::DOWNLOAD_TRAY), "Export my data")
                    .trailing(Trailing::External)
                    .role(Role::Link)
                    .ruled(),
                t,
            )
            .on_press(|s: &mut State| s.settings.ask(Intent::Open("export-my-data"))),
            lists::item(
                2,
                2,
                &Item::new(Some(&ic::GLOBE), "Storage location")
                    .trailing(Trailing::Value(g.storage_location.clone()))
                    .opens(),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0788")),
        ],
        None,
        t,
    );

    let version = match &g.update {
        Update::Current => format!("Version {}", g.version),
        Update::Available { .. } => format!("{} · update available", g.version),
    };
    let about = lists::roving_list(
        3,
        Some("About"),
        vec![
            lists::item(
                3,
                0,
                &Item::new(Some(&ic::DOCUMENT), "Terms and privacy policy")
                    .trailing(Trailing::External)
                    .role(Role::Link),
                t,
            )
            .on_press(|s: &mut State| s.settings.ask(Intent::Web("terms-and-privacy-policy"))),
            lists::item(
                3,
                1,
                &Item::new(Some(&ic::LAPTOP), "About Beebeeb")
                    .trailing(Trailing::Value(version))
                    .opens(),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0751")),
        ],
        None,
        t,
    );

    let mut children = vec![shell::heading("General", None, t), appearance];
    if let Update::Available { version, press, says } = &g.update {
        // The one primary action of this view: Amber. One press, Restart to update: download, check, install (owner
        // ruling 2026-11-15); while it is worked on the button waits and the banner says the step it is at.
        let press = *press;
        let mut action = controls::button(0, press.label(), None, Emphasis::Primary, t);
        action = if press == Press::Wait {
            action.disabled(true).focusable(false)
        } else {
            action.on_press(move |s: &mut State| s.settings.press_update(press))
        };
        children.push(controls::banner(
            0,
            &ic::DOWNLOAD_TRAY,
            &format!("Version {version} is available"),
            says.as_deref().unwrap_or(UPDATE_CAPTION),
            Some(action),
            t,
        ));
    }
    children.extend([help, privacy, about]);

    let menu = super::menu_overlay(ui, MenuKind::Theme, t);
    let overlay = match ui.dialog {
        Some(Dialog::ReportProblem) => Some(report_problem(ui, t)),
        // A menu in front of the pane wins; else what went wrong (or "Copied") is said over the pane (GEN-11).
        _ => menu.or_else(|| ui.toast.map(|words| notices::toast(0, words, t))),
    };
    (shell::pane(children, t), overlay)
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
    dialogs::dialog_scrolling("Report a problem", 460.0, "Report a problem", None, body, foot, t)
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

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
