//! Account, Master key (`design/desktop-settings-2026-12/A-key-*`): "Confirm it's you", the 12 words, and taking them
//! once when they are not stored. The row itself is in `overview.rs`.
//!
//! The words are asked for only after a proof (the account password, Touch ID or Windows Hello) and are held in the
//! form, so they go with the page, at a lock or a sign-out, and when the window is hidden.
//!
//! Must not: log, format or keep a word or the password outside the wiping buffers.

use std::sync::Arc;
use std::time::Duration;

use rune::{el, row as hrow, col, text_input, El, SecretCopy, TextEdit, Tx};
use zeroize::Zeroizing;

use crate::shell::platform::{KeySheet, PrintJob};
use crate::theme::icons_settings as ic;
use crate::theme::tokens::{red_text, Theme};
use crate::ui::account_form::{self as fm, Field};
use crate::ui::account_set::Look;
use crate::ui::au_entry::{self, type_entry, Caret, CaretAt, WordStep, WORDS, WORDS_PER_ROW};
use crate::ui::kit;
use crate::ui::settings_grid::{self as grid, Back, Header};
use crate::State;

use super::form::{self, Form};
use super::forms::button;
use super::source::{AccountSource, KeyAnswer, KeyAsk, KeyProblem, Words};
use super::{AccountUi, Dialog, Pane};

const COPY_CLEARS: Duration = Duration::from_secs(60);
const WORD_KEYS: [&str; WORDS] = [
    "acct-word-1",
    "acct-word-2",
    "acct-word-3",
    "acct-word-4",
    "acct-word-5",
    "acct-word-6",
    "acct-word-7",
    "acct-word-8",
    "acct-word-9",
    "acct-word-10",
    "acct-word-11",
    "acct-word-12",
];

/// The print panel while it is up: dropped with the page, which wipes the job's words.
struct Printing(Arc<PrintJob>);

impl Drop for Printing {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// What the Master key pages hold. Part of the form: dropped whenever the form is.
pub(super) struct Held {
    words: Option<Words>,
    typed: [TextEdit; WORDS],
    /// An ask is out: the confirm's button and Add wait for it.
    waiting: bool,
    problem: Option<KeyProblem>,
    copied: Option<SecretCopy>,
    print: Option<Printing>,
}

fn boxes() -> [TextEdit; WORDS] {
    std::array::from_fn(|_| TextEdit::new("").secure().revealed(true))
}

impl Default for Held {
    fn default() -> Self {
        Self {
            words: None,
            typed: boxes(),
            waiting: false,
            problem: None,
            copied: None,
            print: None,
        }
    }
}

impl Held {
    /// A page or a confirm was opened or closed: what belongs to another page goes.
    pub(super) fn arrive(&mut self, pane: Pane) {
        if pane != Pane::MasterKey {
            self.words = None;
            self.print = None;
        }
        self.typed = boxes();
        self.typed[0].focused = pane == Pane::AddKey;
        self.waiting = false;
        self.problem = None;
    }
}

/// The window is hidden or closing.
pub(super) fn hide(ui: &mut AccountUi) {
    if matches!(ui.pane, Pane::MasterKey | Pane::AddKey) || ui.dialog == Some(Dialog::ConfirmKey) {
        ui.form = Form::default();
        ui.show(Pane::Account);
        if let Some(source) = ui.source.as_deref_mut() {
            source.key_drop();
        }
    }
}

/// The window's poll: takes the answer of an ask whose step is still there, and drops one whose step is gone. `true`:
/// what is drawn changed; the frame to show next, if the answer leads to one.
pub(super) fn follow(ui: &mut AccountUi) -> (bool, Option<&'static str>) {
    let revealing = ui.dialog == Some(Dialog::ConfirmKey);
    let adding = ui.pane == Pane::AddKey;
    // The words' page with no words is not a page.
    if ui.pane == Pane::MasterKey && ui.form.key.words.is_none() {
        return (true, Some("DW-A51"));
    }
    let Some(source) = ui.source.as_deref_mut() else {
        return (false, None);
    };
    if !(revealing || adding) || !ui.form.key.waiting {
        // A step that was closed while its ask was out: the answer is not wanted, and a prompt goes.
        source.key_drop();
        return (false, None);
    }
    let Some(answer) = source.key_answer() else {
        return (false, None);
    };
    ui.form.key.waiting = false;
    match answer {
        KeyAnswer::Words(words) if revealing => {
            ui.form.current = form::secure();
            ui.form.key.words = Some(words);
            ui.pane = Pane::MasterKey;
            (true, Some("DW-K02"))
        }
        KeyAnswer::Added if adding => (true, Some("DW-A51")),
        // Nothing is stored after all: the row says so.
        KeyAnswer::Refused(KeyProblem::NotStored) => (true, Some("DW-A51")),
        KeyAnswer::Refused(why) => {
            ui.form.key.problem = Some(why);
            if revealing {
                ui.form.current = form::secure();
                form::focus(&mut ui.form, Some(form::CURRENT_KEY));
            }
            (true, None)
        }
        _ => (true, None),
    }
}

fn start(ui: &mut AccountUi, ask: KeyAsk) {
    let Some(source) = ui.source.as_deref_mut() else {
        return;
    };
    let started = source.key_ask(ask);
    ui.form.key.waiting = started;
    ui.form.key.problem = (!started).then_some(KeyProblem::Failed);
}

/// The typed password leaves the field (moved, never copied) for the ask.
fn with_password(s: &mut State) {
    let ui = &mut s.account;
    if ui.form.key.waiting || ui.form.current.text.is_empty() {
        return;
    }
    let typed = Zeroizing::new(std::mem::take(&mut ui.form.current.text));
    ui.form.current = form::secure();
    start(ui, KeyAsk::Password(typed));
}

fn said(why: KeyProblem) -> &'static str {
    match why {
        KeyProblem::WrongPassword => "That password is incorrect. Try again.",
        KeyProblem::Wait => "Too many tries. Wait a moment, then try again.",
        KeyProblem::Unconfirmed => concat!(beebeeb_engine::unlock_name!(), " did not confirm it's you."),
        KeyProblem::Offline => "Can't reach Beebeeb. Connect, then try again.",
        KeyProblem::NeedsAPlan => "Adding your 12 words needs a plan. Nothing was stored.",
        KeyProblem::WordsDoNotMatch => {
            "These words don't match your master key. Check them against what you saved. Nothing was stored."
        }
        KeyProblem::NotStored | KeyProblem::Failed => "That didn't work. Try again.",
    }
}

fn said_line(why: KeyProblem, t: &Theme) -> El {
    kit::label("key-said", said(why), grid::grid::ROW_DESC, red_text(t.dark))
        .role("alert")
        .wrap()
        .w_full()
        .px(grid::grid::GROUP_INSET)
}

/// "Confirm it's you", over Account.
pub(super) fn confirm(source: &dyn AccountSource, f: &Form, dialog: Option<&Dialog>, t: &Theme) -> Option<El> {
    if dialog != Some(&Dialog::ConfirmKey) {
        return None;
    }
    let waiting = f.key.waiting;
    let mut field = fm::bare_field(
        0,
        &Field {
            label: "Account password",
            icon: None,
            message: None,
            error: f.key.problem == Some(KeyProblem::WrongPassword),
            input_key: form::CURRENT_KEY,
        },
        &f.current,
        move |s: &mut State| {
            if waiting {
                &mut s.account.form.sink
            } else {
                &mut s.account.form.current
            }
        },
        t,
    );
    if waiting {
        field = field.disabled(true).focusable(false);
    }
    let mut body = vec![grid::group(
        "group-dlg-master-key",
        None,
        vec![grid::row(
            "row-dlg-master-key",
            grid::Row::new(&ic::PADLOCK, "Account password", grid::End::FieldNarrow(field)),
            t,
        )],
        None,
        t,
    )];
    if let Some(why) = f.key.problem {
        body.push(said_line(why, t));
    }
    if source.key_device() && !waiting {
        let (other, _) = button(
            2,
            concat!("Confirm with ", beebeeb_engine::unlock_name!(), " instead"),
            Look::Quiet,
            false,
            t,
        );
        body.push(hrow().key("key-device").px(grid::grid::GROUP_INSET).child(other.on_press(|s: &mut State| {
            s.account.form.current = form::secure();
            start(&mut s.account, KeyAsk::Device);
        })));
    }
    let empty = f.current.text.is_empty();
    let (mut show, _) = button(
        0,
        if waiting { "Checking\u{2026}" } else { "Show master key" },
        Look::Primary,
        waiting || empty,
        t,
    );
    if !waiting && !empty {
        show = show.on_press(with_password);
    }
    let (cancel, _) = button(1, "Cancel", Look::Plain, false, t);
    let close = |s: &mut State| {
        s.account.dialog = None;
        form::arrive(&mut s.account);
    };
    Some(
        crate::ui::skin::current()
            .dialog(
                "Confirm it's you",
                440.0,
                "Confirm it's you",
                Some("Enter your account password to show your master key."),
                body,
                cancel.on_press(close),
                show,
                t,
            )
            .modal(false, close),
    )
}

fn card(key: &str, t: &Theme) -> El {
    col()
        .key(key.to_string())
        .w_full()
        .py(16.0)
        .px(16.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.card)
        .box_shadow(kit::ring(kit::HAIR, t.separator))
}

fn number(i: usize, t: &Theme) -> El {
    kit::label(format!("key-word-{i}-n"), (i + 1).to_string(), type_entry::WORD_N, t.text_tertiary)
        .a11y_hidden()
        .w(20.0)
}

fn note(key: &str, words: &str, t: &Theme) -> El {
    kit::label(key.to_string(), words, grid::grid::ROW_DESC, t.text_tertiary)
        .wrap()
        .w_full()
        .px(grid::grid::GROUP_INSET)
}

fn to_account(s: &mut State) {
    super::go(s, "DW-A51");
}

fn back() -> Back {
    Back {
        label: "Account",
        go: to_account,
    }
}

/// "Your master key": the words, Copy, Save as file, Print where the platform prints, Done.
pub(super) fn shown(f: &Form, can_print: bool, t: &Theme) -> El {
    let words: Vec<&str> = f.key.words.iter().flat_map(|w| w.expose().split_whitespace()).collect();
    let mut list = card("secure-words", t).role("list").label("Master key");
    for (line, three) in words.chunks(WORDS_PER_ROW).enumerate() {
        let mut r = hrow().w_full().gap(12.0);
        for (j, word) in three.iter().enumerate() {
            let i = line * WORDS_PER_ROW + j;
            r = r.child(
                hrow()
                    .key(format!("key-word-{i}"))
                    .grow(1.0)
                    .gap(8.0)
                    .center_y()
                    .child(number(i, t))
                    .child(au_entry::shown_secret(
                        &format!("key-word-{i}-text"),
                        word,
                        type_entry::WORD,
                        t.text,
                    )),
            );
        }
        list = list.child(r);
    }
    let warning = hrow()
        .key("key-warning")
        .w_full()
        .py(14.0)
        .px(16.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.red.alpha(0.08))
        .box_shadow(kit::ring(kit::HAIR, t.red.alpha(0.30)))
        .child(kit::glyph("key-warning-icon", &ic::INFO, 20.0, red_text(t.dark)))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(kit::label(
                    "key-warning-title",
                    "Anyone with these words can open your account",
                    grid::grid::ROW_TITLE,
                    t.text,
                ))
                .child(
                    kit::label(
                        "key-warning-text",
                        "Write them on paper or keep them in a password manager. Don't send them to anyone.",
                        grid::grid::ROW_DESC,
                        t.text_secondary,
                    )
                    .wrap()
                    .w_full(),
                ),
        );
    let (copy, _) = button(0, "Copy", Look::Plain, false, t);
    let (save, _) = button(1, "Save as file\u{2026}", Look::Plain, false, t);
    let (done, _) = button(3, "Done", Look::Primary, false, t);
    let mut actions = hrow()
        .key("key-actions")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(copy.on_press_tx(|s: &mut State, tx: &mut Tx| {
            let key = &mut s.account.form.key;
            if let Some(words) = &key.words {
                key.copied = Some(tx.copy_secret(words.expose().to_string(), COPY_CLEARS));
            }
        }))
        .child(save.on_press(|s: &mut State| {
            let text = s
                .account
                .form
                .key
                .words
                .as_ref()
                .map(|w| Zeroizing::new(format!("{}\n", w.expose())));
            if let Some(text) = text {
                crate::shell::host::save_account_words(s, text);
            }
        }));
    if can_print {
        let (print, _) = button(2, "Print\u{2026}", Look::Plain, false, t);
        actions = actions.child(print.on_press(print_sheet));
    }
    actions = actions
        .child(el().grow(1.0))
        .child(done.default_button().on_press(to_account));
    grid::page(
        Header::new("Your master key")
            .description("These 12 words open your account if you forget your password. Beebeeb can't read or recover them.")
            .back(back()),
        vec![
            list,
            warning,
            note(
                "key-hidden-note",
                "Hidden again when you leave this page. Copied words are cleared after 60 seconds.",
                t,
            ),
            actions,
        ],
        t,
    )
}

fn print_sheet(s: &mut State) {
    let email = s.account.source.as_deref().map(|source| source.identity().email).unwrap_or_default();
    let key = &mut s.account.form.key;
    // One panel at a time: a job that has not answered is still up.
    if key.print.as_ref().is_some_and(|p| p.0.answer().is_none()) {
        return;
    }
    let Some(words) = &key.words else { return };
    let date = chrono::Local::now().format("%-d %B %Y").to_string();
    let sheet = KeySheet::new(Zeroizing::new(format!("{}\n", words.expose())), email, date);
    let job = PrintJob::new(sheet);
    key.print = Some(Printing(job.clone()));
    crate::shell::host::print_words(s, job);
}

/// Twelve words pasted into any box fill them all.
fn paste(typed: &mut [TextEdit; WORDS], content: &str) -> bool {
    if content.split_whitespace().nth(1).is_none() {
        return false;
    }
    *typed = boxes();
    for (edit, word) in typed.iter_mut().zip(content.split_whitespace()) {
        edit.replace_text(word);
    }
    true
}

fn submit(s: &mut State) {
    let ui = &mut s.account;
    if ui.form.key.waiting || ui.form.key.typed.iter().any(|w| w.text.trim().is_empty()) {
        return;
    }
    // Sized once, so no earlier copy of a word is left behind by a growing buffer.
    let size = ui.form.key.typed.iter().map(|w| w.text.len() + 1).sum();
    let mut words = Zeroizing::new(String::with_capacity(size));
    for (i, edit) in ui.form.key.typed.iter().enumerate() {
        if i > 0 {
            words.push(' ');
        }
        words.extend(edit.text.trim().chars().map(|c| c.to_ascii_lowercase()));
    }
    start(ui, KeyAsk::Add(words));
}

/// "Add your 12 words".
pub(super) fn add(f: &Form, t: &Theme) -> El {
    let mut list = card("secure-words", t).role("group").label("Master key");
    for line in 0..WORDS / WORDS_PER_ROW {
        let mut r = hrow().w_full().gap(12.0);
        for i in line * WORDS_PER_ROW..(line + 1) * WORDS_PER_ROW {
            let input = text_input(&f.key.typed[i], type_entry::WORD)
                .key(WORD_KEYS[i])
                .label(format!("Master key word {}", i + 1))
                .position_in_set(i + 1, WORDS)
                .single_line()
                .color(t.text)
                .caret(t.accent_deep, t.selection)
                .w_full()
                .on_edit(move |s: &mut State| &mut s.account.form.key.typed[i])
                .on_input_key(move |s: &mut State, ev: &rune::KeyEvent, tx: &mut Tx| {
                    let typed = &mut s.account.form.key.typed;
                    match au_entry::word_step(i, &ev.key, ev.mods, Caret::of(&typed[i])) {
                        WordStep::Pass if ev.key == rune::Key::Enter => {
                            submit(s);
                            true
                        }
                        WordStep::Pass => false,
                        WordStep::Swallow => true,
                        WordStep::Move { to, caret } => {
                            let next = &mut typed[to];
                            next.set_caret(match caret {
                                CaretAt::Start => 0,
                                CaretAt::End => next.text.len(),
                            });
                            tx.focus(WORD_KEYS[to], tx.focus_visible());
                            true
                        }
                    }
                })
                .on_input_paste(|s: &mut State, content: &rune::ClipboardContent, _: &mut Tx| {
                    paste(&mut s.account.form.key.typed, content.text())
                });
            r = r.child(
                hrow()
                    .key(format!("key-word-{i}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(8.0)
                    .center_y()
                    .child(number(i, t))
                    .child(
                        hrow()
                            .grow(1.0)
                            .min_w(0.0)
                            .h(28.0)
                            .px(10.0)
                            .center_y()
                            .radius(8.0)
                            .fill(t.field)
                            .box_shadow(kit::ring_inset(t.separator))
                            .focus_within_ring(2.0, 0.0, t.accent_deep)
                            .child(input),
                    ),
            );
        }
        list = list.child(r);
    }
    let waiting = f.key.waiting;
    let incomplete = f.key.typed.iter().any(|w| w.text.trim().is_empty());
    let (cancel, _) = button(1, "Cancel", Look::Plain, false, t);
    let (mut go_on, _) = button(
        0,
        if waiting { "Checking\u{2026}" } else { "Add master key" },
        Look::Primary,
        waiting || incomplete,
        t,
    );
    if !waiting && !incomplete {
        go_on = go_on.default_button().on_press(submit);
    }
    let mut body = vec![list];
    if let Some(why) = f.key.problem {
        body.push(said_line(why, t));
    }
    body.push(
        hrow()
            .key("key-add-actions")
            .w_full()
            .justify_end()
            .gap(8.0)
            .child(cancel.on_press(to_account))
            .child(go_on),
    );
    grid::page(
        Header::new("Add your 12 words")
            .description("Enter the master key you saved at sign-up. You only do this once.")
            .back(back()),
        body,
        t,
    )
}
