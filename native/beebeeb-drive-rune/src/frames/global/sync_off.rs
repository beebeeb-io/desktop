//! The refusal modal (the owner's ruling Q3 on the sync-start contract,
//! `docs/superpowers/specs/2026-11-12-native-sync-start-and-sign-out.md` §4.3): a sync start was refused, and the
//! modal says what happened, what the person can do, and offers a fix only where one exists in this build: "Try
//! again" where a retry can work after an outside fix or a passing fault, "Quit" where only a restart helps. A kind
//! with no fix says so plainly and has only "Close".
//!
//! dc-RC-b: files the previous account left in the sync folder are a kind of their own, with the person's two
//! answers: "Keep them aside" (the engine moves each into a dated folder beside the sync folder, then starts) and
//! 111's "Discard and switch". Nothing leaves the folder before one of them is pressed.
//!
//! S14: files a new install finds in its sync folder are asked about the same way: "Keep them aside", or another
//! folder. M11: once a lost sync folder is let go of, the same card says how many changes that were never sent were
//! kept, and where; and when they could not be kept, that nothing was changed.
//!
//! macOS: the previous account's synced files are the system's, so what can be left of it is changes that were never
//! sent. "Keep them aside" copies those into the app's kept folder, and the card above says what was kept. A file that
//! can't be read is named first, and the person goes on without it or closes the card: nothing is lost before. A card of the
//! same kind names the folder macOS kept files in when it took a Finder location out.
//!
//! The shell opens it once per refused attempt (`shell::host::poll`) and draws it over whatever the window shows
//! (`registry::DIALOGS`); this file is its words and its card, drawn with the one dialog card (`ui::dialog`). The
//! board has no frame for it: a UI test and a look at the headless render stand in for a frame gate.
//!
//! The folder appears by its name only, never its path, and so do files that can't be read; nothing else of the person's
//! is shown.

use rune::{Cx, El, Tx, row};

use beebeeb_engine::app::UnreadableFiles;

use crate::State;
use crate::shell::app::{Dialog, Event};
use crate::shell::registry::{DialogFrame, FeedbackPolicy, FrameGroup};
use crate::theme::tokens::{self, type_};
use crate::ui::gate::Scene;
use crate::ui::settings_dialog::{self, Weight};
use crate::ui::{banner, dialog, kit};

/// "this Mac" or "this PC".
const HERE: &str = beebeeb_engine::device_word!();

/// Why the start was refused, as the engine said it (`SyncStartRefused`, one for one), and the two words on a lost
/// sync folder's changes (`LostFolderWord`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    FolderOfAnotherProvider,
    FolderUnreadable,
    FolderMissing,
    RegistrationFailed {
        code: Option<i32>,
    },
    OtherAccountsData,
    /// w29: a file the previous account left may hold changes it never sent.
    UnsentFileOfAnotherAccount,
    /// dc-RC-b: the previous account left files of its own in the sync folder (no synced copies).
    LeftoverFilesOfAnotherAccount,
    /// macOS: the previous account's unsent changes could not be copied when the person asked for it.
    OtherAccountsChangesNotKept,
    /// macOS: files of the previous account that were never sent can't be read (`SyncOff::unreadable`): go on without
    /// them, or not.
    OtherAccountsFilesUnreadable,
    /// S14: a new install found files in the sync folder.
    FilesFoundInFolder,
    /// M11: the folder is gone and its unsent changes could not be copied, so it was not let go of.
    LostFolderNotKept,
    /// M11, no refusal: the lost folder was let go of. The files that were kept (`SyncOff::folder` names the folder
    /// they are in), the changes there was nothing to keep of, the documents that stay sealed, the files kept that may be
    /// damaged, the ones that can't be read and stay where they were (`SyncOff::in_place`), and whether they are not known
    /// to be the signed-in account's own.
    LostFolderKept {
        files: usize,
        others: usize,
        sealed: usize,
        damaged: usize,
        in_place: usize,
        of_another_account: bool,
    },
    /// No refusal (macOS): the Finder location went, and macOS kept files that hadn't been handed over yet
    /// (`SyncOff::folder` names the folder).
    KeptByFinder,
    IdentityUnknown,
    StopUnconfirmed,
    /// A stopped proof still holds its client: the refusal ends by itself, so it is a retry.
    StopFinishing,
    StateInUse,
    Other,
}

impl Refused {
    /// Every kind, for the tests (a code where one is carried).
    pub const ALL: [Refused; 18] = [
        Refused::FolderOfAnotherProvider,
        Refused::FolderUnreadable,
        Refused::FolderMissing,
        Refused::RegistrationFailed {
            code: Some(0x8007_017C_u32 as i32),
        },
        Refused::OtherAccountsData,
        Refused::UnsentFileOfAnotherAccount,
        Refused::LeftoverFilesOfAnotherAccount,
        Refused::OtherAccountsChangesNotKept,
        Refused::OtherAccountsFilesUnreadable,
        Refused::FilesFoundInFolder,
        Refused::LostFolderNotKept,
        Refused::LostFolderKept {
            files: 3,
            others: 2,
            sealed: 1,
            damaged: 1,
            in_place: 0,
            of_another_account: false,
        },
        Refused::KeptByFinder,
        Refused::IdentityUnknown,
        Refused::StopUnconfirmed,
        Refused::StopFinishing,
        Refused::StateInUse,
        Refused::Other,
    ];

    /// The card only tells what was kept: no start was refused, so it waits for the window and is shown once.
    pub fn is_a_word(self) -> bool {
        matches!(self, Refused::LostFolderKept { .. } | Refused::KeptByFinder)
    }
}

/// One refused start attempt: what the modal shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncOff {
    /// Which attempt it was (`SyncView::attempt`): the modal opens once for each.
    pub attempt: u64,
    pub kind: Refused,
    /// The name of the folder the start asked for (never its path); `None` when it is not known.
    pub folder: Option<String>,
    /// The name of the folder where files that can't be read stay ([`Refused::LostFolderKept`]).
    pub in_place: Option<String>,
    /// The files of [`Refused::OtherAccountsFilesUnreadable`]; none for every other kind.
    pub unreadable: UnreadableFiles,
}

/// What a button of the modal does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Close the modal and ask for one start.
    TryAgain,
    /// Quit the app (a restart is the fix).
    Quit,
    /// dc-111: the previous account's unsent files are kept as copies, then the switch goes on (after a confirmation).
    DiscardAndSwitch,
    /// win-35: the sync folder is gone: make a new, empty one at the old path; sync fills it from the account.
    MakeNewFolder,
    /// win-35: the sync folder is gone: let go of it and choose another folder in the folder step.
    ChooseAnotherFolder,
    /// dc-RC-b: the previous account's files move into a dated folder beside the sync folder, then one start.
    KeepAside,
    /// macOS: the same without the files that can't be read.
    KeepTheRest,
    /// M11: open the folder the lost folder's unsent files are in.
    ShowKept,
    Close,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::TryAgain => "Try again",
            Action::Quit => "Quit",
            Action::DiscardAndSwitch => "Discard and switch",
            Action::KeepAside => "Keep them aside",
            Action::KeepTheRest => "Go on anyway",
            Action::ShowKept if cfg!(target_os = "macos") => "Show in Finder",
            Action::ShowKept => "Show in File Explorer",
            Action::MakeNewFolder => "Make a new folder",
            Action::ChooseAnotherFolder => "Choose another",
            Action::Close => "Close",
        }
    }
}

/// The modal's words for one refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    pub title: String,
    /// What happened, and that nothing was changed.
    pub happened: String,
    /// What the person can do, or that there is no fix in this version.
    pub fix: String,
    /// The fix first, "Close" last.
    pub actions: &'static [Action],
}

const RETRY: &[Action] = &[Action::TryAgain, Action::Close];
const RESTART: &[Action] = &[Action::Quit, Action::Close];
const NO_FIX: &[Action] = &[Action::Close];
const UNSENT: &[Action] = &[Action::TryAgain, Action::DiscardAndSwitch, Action::Close];
const LEFTOVER: &[Action] = &[Action::KeepAside, Action::DiscardAndSwitch, Action::Close];
/// A Mac: the changes are copies outside any folder of a person's, so a discard would keep the same copies.
const LEFTOVER_ON_A_MAC: &[Action] = &[Action::KeepAside, Action::Close];
const UNREADABLE: &[Action] = &[Action::KeepTheRest, Action::Close];
const FOUND: &[Action] = &[Action::KeepAside, Action::ChooseAnotherFolder, Action::Close];
const KEPT: &[Action] = &[Action::ShowKept, Action::Close];
const LOST: &[Action] = &[
    Action::MakeNewFolder,
    Action::ChooseAnotherFolder,
    Action::TryAgain,
    Action::Close,
];
const SUPPORT: &str = "support@beebeeb.io";

/// The words for `off`, with the app's name (`AppIdentity::product_name`: "Beebeeb Test" in a test build).
pub fn words(off: &SyncOff, product: &str) -> Words {
    let folder = match off.folder.as_deref() {
        Some(name) => format!("\u{201c}{name}\u{201d}"),
        None => "the sync folder".to_string(),
    };
    let no_fix = format!("There\u{2019}s no fix for this in this version of {product}. Contact {SUPPORT}.");
    let (title, happened, fix, actions) = match off.kind {
        Refused::FolderOfAnotherProvider => (
            "Another app syncs this folder".to_string(),
            format!(
                "Windows has {folder} registered as another app\u{2019}s sync folder, so {product} didn\u{2019}t \
                 sync into it. Nothing was changed."
            ),
            format!("To sync it with {product}, stop the other app from syncing this folder, then try again."),
            RETRY,
        ),
        Refused::FolderUnreadable => (
            "Windows didn\u{2019}t say whose folder this is".to_string(),
            format!(
                "{product} couldn\u{2019}t read whether another app syncs {folder}, so it didn\u{2019}t sync into \
                 it. Nothing was changed."
            ),
            "This is usually a passing fault. Try again in a moment.".to_string(),
            RETRY,
        ),
        Refused::FolderMissing => (
            "The sync folder is gone".to_string(),
            format!(
                "The folder {folder} isn\u{2019}t where {product} synced it. Nothing was changed on {HERE} or in \
                 your account."
            ),
            "If you moved or renamed it, put it back, then try again. Or make a new folder in the same place, or \
             choose another: your files come back from your account. Nothing in your account is deleted."
                .to_string(),
            LOST,
        ),
        Refused::RegistrationFailed { code } => (
            "Windows didn\u{2019}t set up the sync folder".to_string(),
            format!(
                "Windows refused to set up {folder} for {product}{}, so nothing syncs. Nothing was changed.",
                code.map(|code| format!(" (error 0x{:08X})", code as u32))
                    .unwrap_or_default()
            ),
            format!("Try again. If Windows refuses again, restart the PC, then open {product}."),
            RETRY,
        ),
        Refused::OtherAccountsData => (
            format!("Sync can\u{2019}t start on {HERE}"),
            format!(
                "{product} couldn\u{2019}t confirm that the files on {HERE} belong to the account you\u{2019}re \
                 signed in to, so it didn\u{2019}t sync. Nothing was uploaded or deleted."
            ),
            if cfg!(target_os = "macos") {
                format!(
                    "Try again. If it keeps happening, quit {product} and open it again, or sign in to the account that \
                     was used here before."
                )
            } else {
                no_fix
            },
            if cfg!(target_os = "macos") { RETRY } else { NO_FIX },
        ),
        Refused::UnsentFileOfAnotherAccount => (
            "A file may hold changes that were never sent".to_string(),
            format!(
                "A file in the sync folder, left by the account that was signed in before, may hold changes that were \
                 never sent, so {product} didn\u{2019}t sync. Nothing was uploaded or deleted."
            ),
            "Sign in to that account again so it can send them, or move the files you want to keep out of the \
             sync folder, then try again. Or discard them: a copy of each is kept first."
                .to_string(),
            UNSENT,
        ),
        Refused::LeftoverFilesOfAnotherAccount if cfg!(target_os = "macos") => (
            "Another account has changes that were never sent".to_string(),
            format!(
                "The account that was signed in before on {HERE} has changes that were never sent, so {product} \
                 didn\u{2019}t sync. Nothing was uploaded or deleted."
            ),
            "Keep them aside: the files are copied to a new folder in \u{201c}Changes not sent\u{201d} on this Mac, \
             which you can open right after, and sync starts. Renames, moves and deletes can\u{2019}t be kept. Or sign \
             in to that account again so it can send them."
                .to_string(),
            LEFTOVER_ON_A_MAC,
        ),
        Refused::OtherAccountsChangesNotKept => (
            "Another account\u{2019}s changes couldn\u{2019}t be kept".to_string(),
            format!(
                "{product} couldn\u{2019}t copy the changes of the account that was signed in before on {HERE}, so it \
                 didn\u{2019}t sync. Nothing was uploaded or deleted."
            ),
            format!(
                "Make sure {HERE} has free disk space, then keep them aside again. Or sign in to that account again so it \
                 can send them."
            ),
            LEFTOVER_ON_A_MAC,
        ),
        Refused::OtherAccountsFilesUnreadable => unreadable_files(&off.unreadable, product),
        Refused::LeftoverFilesOfAnotherAccount => (
            "Files from another account are in the sync folder".to_string(),
            format!(
                "The account that was signed in before left files in {folder} that aren\u{2019}t part of its synced \
                 files, so {product} didn\u{2019}t sync. Nothing was uploaded or deleted."
            ),
            "Keep them aside: they move to a new folder next to the sync folder, named \u{201c}Beebeeb files \
             from\u{201d} and that account\u{2019}s address, and sync starts. Or discard them: a copy of each is \
             kept first."
                .to_string(),
            LEFTOVER,
        ),
        Refused::FilesFoundInFolder => (
            "The sync folder already has files in it".to_string(),
            format!(
                "There are already files in {folder}, and {product} can\u{2019}t tell whose they are, so it \
                 didn\u{2019}t start. Nothing was uploaded or deleted."
            ),
            "Keep them aside: they move to a new folder in \u{201c}Beebeeb - not uploaded\u{201d}, next to the sync \
             folder, and sync starts. If you want them in your account, move them back once sync is up to date. If \
             files stay behind, another program may have them open: close it and try again. Or choose another folder."
                .to_string(),
            FOUND,
        ),
        Refused::LostFolderNotKept => (
            "Changes that were never sent couldn\u{2019}t be kept".to_string(),
            format!(
                "The folder {folder} is gone, and {product} couldn\u{2019}t copy the changes in it that were never \
                 sent. Nothing was changed on {HERE} or in your account."
            ),
            format!(
                "Make sure {HERE} has free disk space, then make a new folder or choose another again. If you moved or \
                 renamed the folder, put it back, then try again."
            ),
            LOST,
        ),
        Refused::LostFolderKept {
            files,
            others,
            sealed,
            damaged,
            of_another_account: false,
            ..
        } => lost_folder_kept(files, others, sealed, damaged, &folder),
        Refused::LostFolderKept {
            files,
            others,
            sealed,
            damaged,
            in_place,
            ..
        } => another_accounts_lost_folder_kept(
            files,
            others,
            sealed,
            damaged,
            &folder,
            stays_in_place(in_place, off.in_place.as_deref()),
        ),
        Refused::KeptByFinder => (
            format!("Files kept on {HERE}"),
            format!(
                "Files that hadn\u{2019}t reached Beebeeb yet were kept on {HERE}, in the folder {folder}. They may be of \
                 another account that was signed in here."
            ),
            "If you still need them, copy them to a folder of your own.".to_string(),
            KEPT,
        ),
        Refused::IdentityUnknown => (
            "Sync can\u{2019}t confirm your account".to_string(),
            format!(
                "{product} couldn\u{2019}t confirm which account the files on {HERE} belong to, so it \
                 didn\u{2019}t sync. Nothing was uploaded or deleted."
            ),
            no_fix,
            NO_FIX,
        ),
        Refused::StopUnconfirmed => (
            format!("Quit and reopen {product}"),
            format!(
                "Sync didn\u{2019}t confirm that it stopped, so it can\u{2019}t start again until {product} \
                 restarts. Nothing was changed."
            ),
            format!("Quit {product}, then open it again."),
            RESTART,
        ),
        Refused::StopFinishing => (
            "Sync is still finishing".to_string(),
            format!(
                "The last stop of sync hasn\u{2019}t finished yet, so {product} didn\u{2019}t start it again. \
                 Nothing was changed."
            ),
            "Try again in a moment.".to_string(),
            RETRY,
        ),
        Refused::StateInUse => (
            "Another program is syncing".to_string(),
            format!(
                "Another {product} program, such as an older version or the command line, is syncing on {HERE}, \
                 so this one didn\u{2019}t start. Nothing was changed."
            ),
            "Quit the other one, then try again.".to_string(),
            RETRY,
        ),
        Refused::Other => (
            "Sync didn\u{2019}t start".to_string(),
            format!("Sync stopped as it started, or couldn\u{2019}t open its data on {HERE}. Nothing was changed."),
            format!("Try again. If it keeps happening, quit {product} and open it again."),
            RETRY,
        ),
    };
    Words {
        title,
        happened,
        fix,
        actions,
    }
}

/// How many of the files that can't be read the card names, before "and N more".
const UNREADABLE_SHOWN: usize = 3;

/// The previous account's files that can't be read: which, that nothing was changed, and what going on costs.
fn unreadable_files(files: &UnreadableFiles, product: &str) -> (String, String, String, &'static [Action]) {
    let count = files.names.len();
    let mut shown: Vec<String> =
        files.names.iter().take(UNREADABLE_SHOWN).map(|name| format!("\u{201c}{name}\u{201d}")).collect();
    let last = match count.saturating_sub(shown.len()) {
        0 if count > 1 => shown.pop(),
        0 => None,
        more => Some(format!("{more} more")),
    };
    let mut listed = shown.join(", ");
    if let Some(last) = last {
        listed = format!("{listed} and {last}");
    }
    let title = match count {
        1 => "1 file can\u{2019}t be read".to_string(),
        n => format!("{n} files can\u{2019}t be read"),
    };
    let go_on = if files.other_files {
        format!(
            "If you go on, the other files are copied to a new folder in \u{201c}Changes not sent\u{201d} on {HERE}, and \
             sync starts."
        )
    } else {
        "If you go on, sync starts.".to_string()
    };
    (
        title,
        format!(
            "The account that was signed in before on {HERE} has changes that were never sent. {product} can\u{2019}t read \
             {listed}. Nothing was copied, uploaded or deleted."
        ),
        format!(
            "{go_on} The changes in {listed} may be lost. You can also close this and sign in to that account again first."
        ),
        UNREADABLE,
    )
}

/// One sentence for a count, never a zero.
fn some(n: usize, one: &str, more: &str) -> Option<String> {
    match n {
        0 => None,
        1 => Some(one.to_string()),
        n => Some(more.replace("{n}", &n.to_string())),
    }
}

/// The files that may be damaged, and where they are: beside the other ones when there are any.
fn may_be_damaged(damaged: usize, files: usize, folder: &str) -> Option<String> {
    let place = match files {
        0 => format!("a new folder in {folder}"),
        _ => "the same folder".to_string(),
    };
    some(
        damaged,
        &format!("1 file may be damaged. It is in {place}, with \u{201c}may be damaged\u{201d} in its name."),
        &format!("{{n}} files may be damaged. They are in {place}, with \u{201c}may be damaged\u{201d} in their names."),
    )
}

/// The files that can't be read and could not be moved: that they stay, and in which folder.
fn stays_in_place(files: usize, folder: Option<&str>) -> Option<String> {
    let place = folder.map(|name| format!(", in the folder \u{201c}{name}\u{201d}")).unwrap_or_default();
    some(
        files,
        &format!("1 file can\u{2019}t be read. It stays on {HERE}{place}."),
        &format!("{{n}} files can\u{2019}t be read. They stay on {HERE}{place}."),
    )
}

/// M11: what became of a lost sync folder's changes: what was kept and where, and what could not be, never a zero.
fn lost_folder_kept(
    files: usize,
    others: usize,
    sealed: usize,
    damaged: usize,
    folder: &str,
) -> (String, String, String, &'static [Action]) {
    let happened = [
        some(
            files,
            &format!("1 file with changes that were never sent is now in a new folder in {folder}."),
            &format!("{{n}} files with changes that were never sent are now in a new folder in {folder}."),
        ),
        may_be_damaged(damaged, files, folder),
        some(
            sealed,
            &format!("1 document that was never sent is still encrypted and couldn\u{2019}t be opened. It stays on {HERE}."),
            &format!(
                "{{n}} documents that were never sent are still encrypted and couldn\u{2019}t be opened. They stay on {HERE}."
            ),
        ),
        some(
            others,
            "1 other change, such as an edit, a rename or a delete, wasn\u{2019}t sent.",
            "{n} other changes, such as an edit, a rename or a delete, weren\u{2019}t sent.",
        ),
    ];
    let mut fix = Vec::new();
    if files > 0 {
        fix.push("If you want the files in your account, move them into the new sync folder once sync is up to \
             date."
                .to_string());
    }
    if sealed > 0 {
        fix.push(format!("For the encrypted documents, contact {SUPPORT}."));
    }
    if others > 0 {
        fix.push("Make the other changes again if you still need them.".to_string());
    }
    (
        "Changes that were never sent".to_string(),
        happened.into_iter().flatten().collect::<Vec<_>>().join(" "),
        fix.join(" "),
        if files + damaged > 0 { KEPT } else { NO_FIX },
    )
}

/// [`lost_folder_kept`] when the changes are not known to be the signed-in account's own: what there was and where it
/// is, and no advice to put it in this account.
fn another_accounts_lost_folder_kept(
    files: usize,
    others: usize,
    sealed: usize,
    damaged: usize,
    folder: &str,
    in_place: Option<String>,
) -> (String, String, String, &'static [Action]) {
    let happened = [
        Some("The account that was signed in before had changes that were never sent.".to_string()),
        some(
            files,
            &format!("1 file is now in a new folder in {folder}."),
            &format!("{{n}} files are now in a new folder in {folder}."),
        ),
        may_be_damaged(damaged, files, folder),
        in_place.clone(),
        some(
            sealed,
            &format!("1 document is still encrypted and couldn\u{2019}t be opened. It stays on {HERE}."),
            &format!("{{n}} documents are still encrypted and couldn\u{2019}t be opened. They stay on {HERE}."),
        ),
        some(
            others,
            "1 other change, such as an edit, a rename or a delete, wasn\u{2019}t sent.",
            "{n} other changes, such as an edit, a rename or a delete, weren\u{2019}t sent.",
        ),
    ];
    (
        "Another account\u{2019}s changes were never sent".to_string(),
        happened.into_iter().flatten().collect::<Vec<_>>().join(" "),
        "Nothing was changed in your account.".to_string(),
        if files + damaged > 0 || in_place.is_some() { KEPT } else { NO_FIX },
    )
}

/// The registry's line (`shell::registry::DIALOGS`). Comment mode stays off: the modal names the sync folder.
pub const DIALOG: DialogFrame = DialogFrame {
    group: FrameGroup::SyncOffDialog,
    view: card,
    on_key: None,
    feedback: FeedbackPolicy::Denied("it names your sync folder"),
};

/// The card's width (the size of the board's small dialogs, `.wn-dlg` at 440 px).
pub const WIDTH: f32 = 440.0;
/// The card with four buttons (a lost sync folder): they do not fit in a line at 440.
pub const WIDE: f32 = 580.0;

/// The card: the title, what happened, what to do, and the buttons (the fix first, Close last). It opens by itself, also
/// while the person types in a document or a field: the keyboard is on no button and none is the default, so the next
/// Enter or Space quits nothing and moves no file. Where going on can cost changes, Close is the default: Enter closes the
/// card, as Esc does. Tab goes to the first button; Esc closes it (the shell's).
pub fn card(_dialog: &Dialog, s: &State, cx: &mut Cx<State>) -> El {
    let t = tokens::theme(crate::theme::dark(cx));
    let unknown = SyncOff {
        attempt: 0,
        kind: Refused::Other,
        folder: None,
        in_place: None,
        unreadable: UnreadableFiles::default(),
    };
    let off = s.shell.sync_off().unwrap_or(&unknown);
    if let Some(pending) = crate::frames::signin::discard_switch::CONFIRMATION.for_attempt(off.attempt) {
        return crate::frames::signin::discard_switch::card(&pending, cx);
    }
    cx.web_focus();
    let words = words(off, s.identity.product_name());
    let body = vec![
        kit::label("sync-off-happened", &words.happened, type_::BODY, t.text).wrap(),
        kit::label("sync-off-fix", &words.fix, type_::BODY, t.text_secondary).wrap(),
    ];
    let close_is_default = off.kind == Refused::OtherAccountsFilesUnreadable;
    let primary = if close_is_default { words.actions.len() - 1 } else { 0 };
    let only = words.actions.len() == 1;
    let mut foot = row().center_y().justify_end();
    for (index, action) in words.actions.iter().copied().enumerate() {
        let weight = if index == primary && (action != Action::Close || only || close_is_default) {
            Weight::Primary
        } else {
            Weight::Quiet
        };
        let mut button = settings_dialog::button(index, action.label(), weight, &t);
        if close_is_default && action == Action::Close {
            button = button.default_button();
        }
        // Enter on a focused button presses that button.
        foot = foot.child(match action {
            Action::TryAgain => banner::pressable(button, |s: &mut State, _: &mut Tx| crate::shell::host::try_sync_again(s)),
            Action::Quit => banner::pressable(button, |s: &mut State, tx: &mut Tx| {
                crate::shell::host::dispatch(s, Event::Escape);
                if !crate::frames::viewers::unsaved_guard::ask(s, crate::frames::viewers::unsaved_guard::Then::Quit) {
                    tx.quit();
                }
            }),
            Action::DiscardAndSwitch => banner::pressable(button, |s: &mut State, _: &mut Tx| {
                let Some(attempt) = s.shell.sync_off().map(|off| off.attempt) else {
                    return;
                };
                let actions = s.shell.actions.clone();
                // dc-175: with nothing to discard (what kept the switch out is gone, or only empty folders are left,
                // which the start removes itself) the press is a plain start rather than nothing at all.
                if !crate::frames::signin::discard_switch::CONFIRMATION.open(attempt, &*actions) {
                    crate::shell::host::try_sync_again(s);
                }
            }),
            Action::KeepAside => banner::pressable(button, |s: &mut State, _: &mut Tx| {
                let actions = s.shell.actions.clone();
                if let Err(error) = actions.keep_aside_and_switch() {
                    tracing::warn!(?error, "keep aside was not asked");
                }
                crate::shell::host::dispatch(s, Event::Escape);
            }),
            Action::KeepTheRest => banner::pressable(button, |s: &mut State, _: &mut Tx| {
                if let Err(error) = s.shell.actions.clone().keep_the_rest_and_switch() {
                    tracing::warn!(?error, "keep aside was not asked");
                }
                crate::shell::host::dispatch(s, Event::Escape);
            }),
            Action::MakeNewFolder => banner::pressable(button, |s: &mut State, _: &mut Tx| {
                if let Err(error) = s.shell.actions.clone().make_new_sync_folder() {
                    tracing::warn!(?error, "a new sync folder was not asked");
                }
                crate::shell::host::dispatch(s, Event::Escape);
            }),
            Action::ShowKept => banner::pressable(button, |s: &mut State, _: &mut Tx| {
                if let Err(error) = s.shell.actions.clone().show_kept_folder() {
                    tracing::warn!(?error, "the folder of the kept files was not opened");
                }
                crate::shell::host::dispatch(s, Event::Escape);
            }),
            Action::ChooseAnotherFolder => banner::pressable(button, |s: &mut State, _: &mut Tx| {
                // The first run's folder step is up and no start worked yet: its own picker asks.
                if let Some(setup) = s.setup.as_mut().filter(|setup| setup.can_choose_again()) {
                    setup.step = crate::frames::signin::setup::Step::Explorer;
                    setup.choose_folder();
                    crate::shell::host::dispatch(s, Event::Escape);
                    return;
                }
                if let Err(error) = s.shell.actions.clone().choose_another_sync_folder() {
                    tracing::warn!(?error, "another sync folder was not asked");
                }
                crate::shell::host::dispatch(s, Event::Escape);
            }),
            Action::Close => banner::pressable(button, |s: &mut State, _: &mut Tx| {
                crate::shell::host::dispatch(s, Event::Escape);
            }),
        });
    }
    dialog::card(
        &words.title,
        if words.actions.len() > 3 { WIDE } else { WIDTH },
        &words.title,
        None,
        body,
        foot,
        &t,
    )
    .key("sync-off")
}

/// The question about files that can't be read, and the card after it, over the Files window. Every name is invented.
pub const SCENES: &[Scene<State>] = &[
    ("other-files-unreadable-one", |s| show(s, unreadable_scene(&["Budget 2026.xlsx"], true))),
    ("other-files-unreadable-several", |s| {
        show(s, unreadable_scene(&["Budget 2026.xlsx", "Letter to the school.docx", "Lisbon.jpg"], true))
    }),
    ("other-files-unreadable-many", |s| {
        let names = ["Budget 2026.xlsx", "Letter to the school.docx", "Lisbon.jpg", "Notes.txt", "Recipe.pdf"];
        show(s, unreadable_scene(&names, true))
    }),
    ("other-files-unreadable-only", |s| show(s, unreadable_scene(&["Budget 2026.xlsx"], false))),
    // The second question: a file that turned unreadable after the first answer, with the one answered before.
    ("other-files-unreadable-again", |s| {
        show(s, unreadable_scene(&["Budget 2026.xlsx", "Letter to the school.docx"], true))
    }),
    ("other-files-kept", |s| show(s, kept_scene(4, 1, 0))),
    ("other-files-kept-in-place", |s| show(s, kept_scene(4, 0, 1))),
    ("other-files-in-place-only", |s| show(s, kept_scene(0, 0, 1))),
];

fn show(s: &mut State, off: SyncOff) {
    crate::shell::host::show_refusal_for_scene(s, off);
}

fn unreadable_scene(names: &[&str], other_files: bool) -> SyncOff {
    let mut unreadable = UnreadableFiles::default();
    unreadable.names = names.iter().map(|name| name.to_string()).collect();
    unreadable.other_files = other_files;
    SyncOff { attempt: 1, kind: Refused::OtherAccountsFilesUnreadable, folder: None, in_place: None, unreadable }
}

fn kept_scene(files: usize, damaged: usize, in_place: usize) -> SyncOff {
    SyncOff {
        attempt: 1,
        kind: Refused::LostFolderKept { files, others: 0, sealed: 0, damaged, in_place, of_another_account: true },
        folder: Some("Changes not sent".into()),
        in_place: (in_place > 0).then(|| "finder-writes".into()),
        unreadable: UnreadableFiles::default(),
    }
}

#[cfg(test)]
#[path = "sync_off_tests.rs"]
mod tests;
