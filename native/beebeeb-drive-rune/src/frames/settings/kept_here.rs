//! Sync and File Explorer (Sync and Finder on a Mac), above the sync card, on both systems: the changes 0.8 found while
//! sync was paused, which wait for the person's answer (Windows only: `frames/this_pc/found_while_paused.rs`), and the
//! folders outside Beebeeb that hold files of the
//! person's which are not in Beebeeb: one line each, as the frame has it (`A-finder-kept`), with Show in File Explorer
//! (Finder) and Dismiss. Dismiss forgets the line, never the folder.
//!
//! Must not: log a path, or show what was read for another session ([`Here::pump`] drops it).

use rune::{El, Tx, row};

use super::Pane;
use super::sync::btn;
use crate::State;
use crate::frames::this_pc::found_while_paused::{self, Action, Card};
use crate::shell::app::{Screen, SettingsPane};
use crate::theme::tokens::Theme;
use crate::ui::settings_grid::{self as g, Notice, NoticeTone};

/// Which folder a line names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// "Changes not sent": kept by a switch of account, a lost Beebeeb folder or "Keep the other".
    Unsent,
    /// The same, kept by an older version, on a PC more than one account used: nobody can say whose they are.
    UnsentOfSomebody,
    /// "Beebeeb - not uploaded": kept by "Keep on this PC only".
    #[cfg_attr(target_os = "macos", allow(dead_code))] // Windows only
    NotUploaded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptFolder {
    pub which: Which,
    pub folder: String,
}

impl KeptFolder {
    fn says(&self) -> String {
        let why = match self.which {
            Which::Unsent => concat!(
                "Files kept on ",
                beebeeb_engine::device_word!(),
                ". They hadn\u{2019}t reached Beebeeb yet, and are in this folder:"
            ),
            Which::UnsentOfSomebody => concat!(
                "Files kept on ",
                beebeeb_engine::device_word!(),
                ". They hadn\u{2019}t reached Beebeeb yet, and may be of another account used here. They are in this folder:"
            ),
            Which::NotUploaded => concat!(
                "Files kept on ",
                beebeeb_engine::device_word!(),
                ". You chose not to upload them. They are in this folder:"
            ),
        };
        format!("{why} {}", self.folder)
    }
}

/// What a poll found.
#[derive(Debug, Default)]
pub struct Pumped {
    pub changed: bool,
    /// An answer is still out.
    pub waits: bool,
    /// The session changed: what was read is gone.
    pub moved: bool,
    pub toast: Option<&'static str>,
}

/// Who answers for this part of the page (`engine_host::found_while_paused`, on a Mac `engine_host::kept_folders`). Nothing here waits.
pub trait Here {
    fn card(&self) -> &Card;
    fn folders(&self) -> &[KeptFolder];
    /// The page opened: read again.
    fn opened(&mut self);
    fn press(&mut self, action: Action);
    fn show(&mut self, folder: &KeptFolder);
    fn dismiss(&mut self, folder: &KeptFolder);
    fn pump(&mut self) -> Pumped;
}

/// The page's slot for it.
#[derive(Default)]
pub struct Slot {
    pub source: Option<Box<dyn Here>>,
    was_open: bool,
}

fn with(s: &mut State, act: impl FnOnce(&mut dyn Here)) {
    if let Some(source) = s.settings.pages.sync.here.source.as_mut() {
        act(source.as_mut());
    }
}

/// The parts above the sync card, in order; nothing when there is nothing to say.
pub fn above_the_card(slot: &Slot, t: &Theme) -> Vec<El> {
    let Some(source) = slot.source.as_ref() else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    let card = source.card();
    // An answer that could not be read says nothing of its own: the page has the reason sync does not run.
    if card.held.is_some() || card.kept.is_some() {
        parts.extend(found_while_paused::view(card, |s, action| with(s, |here| here.press(action)), t));
    }
    for (i, folder) in source.folders().iter().enumerate() {
        // The card says it itself right after a keep.
        if folder.which == Which::NotUploaded && card.kept.is_some() {
            continue;
        }
        let key = format!("notice-sync-kept-{i}");
        let (dismissed, shown) = (folder.clone(), folder.clone());
        let buttons = row()
            .gap(crate::theme::scale::space::S8)
            .child(
                btn(&format!("{key}-dismiss"), "Dismiss", false, t)
                    .on_press(move |s: &mut State| with(s, |here| here.dismiss(&dismissed))),
            )
            .child(
                btn(
                    &format!("{key}-show"),
                    concat!("Show in ", beebeeb_engine::file_manager!()),
                    false,
                    t,
                )
                .on_press(move |s: &mut State| with(s, |here| here.show(&shown))),
            );
        parts.push(g::notice(
            &key,
            Notice {
                tone: NoticeTone::Grey,
                text: folder.says(),
                action: Some(buttons),
            },
            t,
        ));
    }
    parts
}

/// The shell's poll: reads when the page opens, takes the answers. `true`: draw again.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let open = s.shell.app.screen() == Screen::Settings(SettingsPane::SyncAndFileExplorer)
        && s.settings.pane.section() == Pane::Sync;
    let slot = &mut s.settings.pages.sync.here;
    let Some(source) = slot.source.as_mut() else {
        return false;
    };
    let pumped = source.pump();
    if open && (!slot.was_open || pumped.moved) {
        source.opened();
        tx.wake_after(super::POLL_EVERY);
    }
    slot.was_open = open;
    if pumped.waits {
        tx.wake_after(super::POLL_EVERY);
    }
    if pumped.toast.is_some() {
        s.settings.toast = pumped.toast;
        s.settings.said = None;
    }
    pumped.changed || pumped.toast.is_some()
}
