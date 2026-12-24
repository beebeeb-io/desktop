//! Create an account, drawn, from the master key on: the phrase shown once (DW-A39; no word
//! is typed back, the two frames that did are retired), this device's name (DW-A42), the account being
//! made (DW-A43) and "Your account is ready" (DW-A44).
//!
//! The phrase. DW-A39 is the one screen that shows it. The view borrows the twelve words from
//! the source for this one draw and hands each to a secure text node (`au_entry::shown_secret`):
//! no element label, no accessibility text, no shared layout cache, no `String`. The phrase is
//! not held by the window: Continue asks the engine to record, in core, that it was saved.

use rune::{el, row, El};

use super::create::{Pictured, DEVICE_KEY};
use super::create_kit::{self as ck, cact, Field};
use super::create_source::CreateProblem;
use super::view::actions;
use super::view_create::{head, primary, state};
use super::view_steps::{escape_first, open};
use super::{icons, Intent, Ui};
use crate::theme::icons::{DOC_GENERIC, FILES};
use crate::theme::scale::space;
use crate::theme::tokens::{type_, Theme};
use crate::ui::au::{self, ButtonKind, ButtonSize, ButtonState, Keys, Tone};
use crate::ui::au_entry::{self, type_entry, WORD_WIDTH};
use crate::ui::kit;
use crate::State;

// ---------------------------------------------------------------------------
// DW-A39
// ---------------------------------------------------------------------------

/// One numbered box of the phrase, read-only (`.au-word`). Keys as `au_entry::word_box`.
fn shown_word(i: usize, word: &str, t: &Theme) -> El {
    let key = format!("word-{i}");
    el().key(key.clone())
        .role("listitem")
        .label(format!("Word {}", i + 1))
        .position_in_set(i + 1, 12)
        .w(WORD_WIDTH)
        .h(34.0)
        .radius(11.0)
        .fill(t.field)
        .box_shadow(kit::ring_inset(t.separator))
        .child(
            kit::label(
                format!("{key}-n"),
                (i + 1).to_string(),
                type_entry::WORD_N,
                t.text_tertiary,
            )
            .a11y_hidden()
            .absolute(10.0, 9.0)
            .w(16.0),
        )
        .child(au_entry::shown_secret(&format!("{key}-text"), word, type_entry::WORD, t.text).absolute(32.0, 8.0))
}

/// The twelve words, three to a row, six apart (`.au-pw`). Nothing when the source lends none.
fn phrase_grid(ui: &Ui, t: &Theme) -> El {
    let mut boxes: Vec<El> = Vec::new();
    ui.with_phrase(&mut |words: &[&str]| {
        boxes = words
            .iter()
            .enumerate()
            .map(|(i, word)| shown_word(i, word, t))
            .collect();
    });
    let mut grid = rune::col()
        .key("au-pw")
        .role("list")
        .label("Master key")
        .w_full()
        .gap(space::S6);
    let mut boxes = boxes.into_iter().peekable();
    while boxes.peek().is_some() {
        grid = grid.child(
            row()
                .gap(space::S6)
                .children(boxes.by_ref().take(3).collect::<Vec<_>>()),
        );
    }
    grid
}

pub fn phrase(ui: &Ui, k: &mut Keys, t: &Theme) -> El {
    let out = |b: El, to: fn(&mut Ui)| b.on_press_tx(cact(to));
    // Copy needs the clipboard, which only a handler's `Tx` has.
    let copy = ck::small_button(k, "Copy", &ck::COPY, t).on_press_tx(|s: &mut State, tx: &mut rune::Tx| {
        if let Some(ui) = s.signin.as_mut() {
            ui.copy_phrase(tx);
        }
    });
    let save = out(ck::small_button(k, "Save as file", &ck::DOWNLOAD, t), |ui| {
        ui.phrase_out(Intent::SavePhraseAsFile)
    });
    // Only where the app can print: a button that does nothing is not drawn.
    let print = ui.can_print().then(|| {
        out(ck::small_button(k, "Print", &DOC_GENERIC, t), |ui| {
            ui.phrase_out(Intent::PrintPhrase)
        })
    });
    head("Back", 4, "Master key", t)
        .child(au::heading(
            "Your master key",
            Some("Your master key: 12 words. Your password only unlocks it on this device. Anyone with these words can open your vault; without them, a forgotten password means the data is gone. Beebeeb can't recover it."),
            false,
            t,
        ))
        .child(phrase_grid(ui, t))
        .child(au::banner(
            k,
            Tone::Red,
            &icons::INFO,
            Some("We can't show it again or reset it"),
            Some("Anyone with these 12 words can open your account. Write them on paper. Don't screenshot them or send them."),
            false,
            t,
        ))
        .child(row().w_full().gap(space::S10).center_y().child(copy).child(save).children(print))
        .children(ui.phrase_copied().then(|| {
            kit::label(
                "phrase-copied",
                "Copied. It leaves the clipboard after 60 seconds, or when your account is made.",
                type_::CAPTION,
                t.text_secondary,
            )
            .role("status")
            .wrap()
            .w_full()
        }))
        .children(ui.print_failed().then(|| {
            au::banner(
                k,
                Tone::Red,
                &icons::INFO,
                None,
                Some("We could not open the print panel. Save your master key as a file, or write the 12 words down."),
                true,
                t,
            )
        }))
        .child(
            ck::checkbox(k, ui.phrase_saved(), "I have saved my master key somewhere safe, outside Beebeeb.", true, t)
                .on_press_tx(cact(Ui::toggle_saved)),
        )
        .children(ui.not_recorded().then(|| {
            au::banner(
                k,
                Tone::Red,
                &icons::INFO,
                None,
                Some("We could not record that you saved your master key. Check that the 12 words are showing, then try again."),
                true,
                t,
            )
        }))
        .child(actions(6.0).child(primary(
            k,
            "Continue",
            state(ui.recording_phrase(), ui.phrase_saved()),
            Ui::phrase_continue,
            t,
        )))
}

// ---------------------------------------------------------------------------
// DW-A42
// ---------------------------------------------------------------------------

pub fn device(ui: &Ui, k: &mut Keys, t: &Theme) -> El {
    let c = ui.create_state();
    head("", 6, "This device", t)
        .child(au::heading(
            concat!("Name ", beebeeb_engine::device_word!()),
            Some("You'll see this name in Devices and sessions, and when you sign in a new device."),
            false,
            t,
        ))
        .child(ck::field(
            k,
            Field {
                label: "Device name",
                name: None,
                icon: Some(&icons::LAPTOP),
                message: Some("The system name is suggested. You can change it later in Devices and sessions."),
                error: false,
                mono: false,
                pictured: c.pictured == Some(Pictured::Device),
            },
            &c.device,
            DEVICE_KEY,
            |s: &mut State| &mut open(s).create.device,
            ck::changed(Ui::device_name_changed),
            escape_first,
            None,
            None,
            t,
        ))
        .child(actions(6.0).child(primary(
            k,
            "Create my account",
            ButtonState::Enabled,
            Ui::create_account,
            t,
        )))
}

// ---------------------------------------------------------------------------
// DW-A43
// ---------------------------------------------------------------------------

pub fn creating(ui: &Ui, k: &mut Keys, t: &Theme) -> El {
    let button = |k: &mut Keys, label: &str, to: fn(&mut Ui)| {
        au::button(
            k,
            label,
            None,
            ButtonKind::Primary,
            ButtonSize::Lg,
            ButtonState::Enabled,
            t,
        )
        .on_press_tx(cact(to))
        .default_button()
    };
    match ui.create_problem() {
        // No Back and no Cancel while it runs.
        None | Some(CreateProblem::CodeExpired) => au::column().child(ck::hero_ring(0.55, t)).child(au::heading(
            "Creating your account",
            Some(concat!(
                "Setting up account encryption on ",
                beebeeb_engine::device_word!(),
                ". This takes a few seconds."
            )),
            true,
            t,
        )),
        Some(CreateProblem::NothingStored) => au::column()
            .child(au::heading("We could not create your account", None, false, t))
            .child(au::banner(
                k,
                Tone::Red,
                &icons::INFO,
                None,
                Some("We could not create your account. Nothing was stored. You can try again."),
                true,
                t,
            ))
            .child(actions(6.0).child(button(k, "Try again", Ui::create_account))),
        Some(CreateProblem::NotFinishedHere) => au::column()
            .child(au::heading("Your account was created", None, false, t))
            .child(au::banner(
                k,
                Tone::Neutral,
                &icons::INFO,
                None,
                Some("Your account was created. We could not finish setting it up on this device. Nothing is lost."),
                true,
                t,
            ))
            .child(actions(6.0).child(button(k, "Sign in", Ui::sign_in_after_create))),
    }
}

// ---------------------------------------------------------------------------
// DW-A44
// ---------------------------------------------------------------------------

/// "The other apps can continue as Anna": the part of the address before the at sign, with a
/// capital, until the account has a name of its own.
fn first_name(email: &str) -> String {
    let name: String = email.chars().take_while(|c| c.is_alphanumeric()).collect();
    let mut letters = name.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

pub fn ready(ui: &Ui, k: &mut Keys, t: &Theme) -> El {
    let email = ui.email.text.trim();
    let line = format!(
        concat!(
            "{email} works in Drive and Pass. Sign in once on ",
            beebeeb_engine::device_word!(),
            "; the other apps can continue as {}."
        ),
        first_name(email),
        email = email
    );
    au::column()
        .child(au::hero_tile(&icons::CHECK, Tone::Green, 0.0, t))
        .child(au::heading("Your account is ready", Some(&line), true, t))
        .child(ck::next_card(&FILES, concat!("Set up Drive on ", beebeeb_engine::device_word!()), t))
        .child(au::banner(
            k,
            Tone::Amber,
            &icons::LOCK,
            Some(concat!("Encrypted on ", beebeeb_engine::device_word!())),
            Some("Your master key was shown once and can't be shown again. It is the way back in if you lose your password and have no other signed-in device."),
            false,
            t,
        ))
        .child(
            actions(6.0).child(
                au::button(
                    k,
                    "Continue",
                    None,
                    ButtonKind::Primary,
                    ButtonSize::Lg,
                    ButtonState::Enabled,
                    t,
                )
                .on_press_tx(cact(Ui::finish_create))
                .default_button(),
            ),
        )
}
