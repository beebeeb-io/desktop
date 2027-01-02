//! The rule every OS shares for a notice of the engine: which alert it is ([`Kind`]), which switch of DW-0750 lets it
//! through ([`wanted`]) and the board's words ([`words`]). Windows toasts (`windows_toast`) and Mac notifications
//! (`macos_notify`) both decide here; only the last step, the OS call, differs.
//!
//! What it says: fixed text and nothing a person named. No file name, no path, no e-mail, no account id: a banner
//! shows on the lock screen and in the notification centre, where anyone near the screen reads it. A notice's own
//! text ([`Notice::BackupRefusal`] carries a path) is never put in one.

#[cfg(any(target_os = "macos", target_os = "windows"))]
use beebeeb_engine::config::DesktopConfig;
use beebeeb_engine::host::Notice;

#[cfg(target_os = "macos")]
use crate::shell::app::{Route, Section};

/// The alert a notice belongs to: one row (or group) of DW-0750.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// "New sign-ins and security changes": Always on, no switch.
    // Nothing raises one through a `Notice` yet; the account's own security alerts come from Beebeeb.
    #[allow(dead_code)]
    Security,
    /// DW-A11: another device asks to sign in and the request reached this PC. Security, so always on.
    // Raised on Windows only (`windows_toast::show_sign_in_request`).
    #[allow(dead_code)]
    SignInRequest,
    /// "Sync finished" (Sync on this PC).
    SyncFinished,
    /// "Files need a decision" (Sync on this PC).
    NeedsDecision,
    /// "Space on this PC" (Sync on this PC).
    LocalSpace,
    /// "Backup needs attention" (Backups on this PC).
    // Nothing raises one through a `Notice` yet: a refused move of Backups is DW-1182 ([`Kind::ServiceFolder`]).
    #[allow(dead_code)]
    BackupAttention,
    /// DW-1182: File Explorer was refused a move, rename or delete, of a service folder or of Backups (a refused
    /// Backups move, [`Notice::BackupRefusal`], is DW-1182 too). No row of its own: the person did it a moment
    /// ago, so only "Allow notifications" decides.
    ServiceFolder,
    /// A delete was not done, and the item is here again. No row of its own, as [`Kind::ServiceFolder`].
    DeleteRefused,
    /// The same for a delete or move of what somebody else shared.
    SomebodyElses,
    /// What the person moved into a shared folder is theirs alone to open. As [`Kind::ServiceFolder`]: they did it a
    /// moment ago, so only "Allow notifications" decides.
    MovedOwnerOnly,
    /// DW-0531: files only the person can open yet wait in a folder they share. Under the switch of "Files need a
    /// decision". A click opens the question (`engine_host::notifications::clicked`).
    NotSharedYet,
    /// What was changed or made in a share that ended is in the account's own files. No row of its own, as
    /// [`Kind::DeleteRefused`].
    NowInFiles,
}

/// This PC's notification switches ([`DesktopConfig`]'s `notify_*`), the ones a toast honours.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) struct Switches {
    pub allow: bool,
    pub sync_finished: bool,
    pub needs_decision: bool,
    pub local_space: bool,
    pub backup_attention: bool,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl Switches {
    pub(crate) fn from_config(config: &DesktopConfig) -> Self {
        Self {
            allow: config.notify_allow,
            sync_finished: config.notify_sync_complete,
            needs_decision: config.notify_needs_decision,
            local_space: config.notify_local_space,
            backup_attention: config.notify_backup_attention,
        }
    }
}

/// The alert a notice is.
pub(crate) fn kind_of(notice: &Notice) -> Kind {
    match notice {
        Notice::SyncComplete => Kind::SyncFinished,
        Notice::QuotaWarning { .. } => Kind::LocalSpace,
        Notice::Conflict { .. } => Kind::NeedsDecision,
        Notice::BackupRefusal { .. } => Kind::ServiceFolder,
        Notice::ServiceFolderRefused => Kind::ServiceFolder,
        Notice::DeleteRefused { shared: false } => Kind::DeleteRefused,
        Notice::DeleteRefused { shared: true } => Kind::SomebodyElses,
        Notice::MovedOwnerOnly => Kind::MovedOwnerOnly,
        Notice::NotSharedYet => Kind::NotSharedYet,
        Notice::NowInFiles => Kind::NowInFiles,
    }
}

#[cfg(target_os = "macos")]
impl Kind {
    /// The name the kind goes along as in a notification's `userInfo`, and that a click reads back. Only this
    /// string goes along: no file name, no item id, no path (the notification centre keeps it).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Kind::Security => "security",
            Kind::SignInRequest => "sign-in-request",
            Kind::SyncFinished => "sync-finished",
            Kind::NeedsDecision => "needs-decision",
            Kind::LocalSpace => "local-space",
            Kind::BackupAttention => "backup-attention",
            Kind::ServiceFolder => "service-folder",
            Kind::DeleteRefused => "delete-refused",
            Kind::SomebodyElses => "somebody-elses",
            Kind::MovedOwnerOnly => "moved-owner-only",
            Kind::NotSharedYet => "not-shared-yet",
            Kind::NowInFiles => "now-in-files",
        }
    }

    /// The kind [`Kind::key`] names; `None` for anything else (a notice of another version, or not ours).
    pub(crate) fn from_key(key: &str) -> Option<Kind> {
        Some(match key {
            "security" => Kind::Security,
            "sign-in-request" => Kind::SignInRequest,
            "sync-finished" => Kind::SyncFinished,
            "needs-decision" => Kind::NeedsDecision,
            "local-space" => Kind::LocalSpace,
            "backup-attention" => Kind::BackupAttention,
            "service-folder" => Kind::ServiceFolder,
            "delete-refused" => Kind::DeleteRefused,
            "somebody-elses" => Kind::SomebodyElses,
            "moved-owner-only" => Kind::MovedOwnerOnly,
            "not-shared-yet" => Kind::NotSharedYet,
            "now-in-files" => Kind::NowInFiles,
            _ => return None,
        })
    }

    /// Where a click on a notification of this kind goes. A conflict (`NeedsDecision`) and a problem (a
    /// refused folder or delete, or a backup that needs attention) open Activity: Sync history and its
    /// problems. What only the person can open yet is in Shared (a click on [`Kind::NotSharedYet`] opens its question there,
    /// `engine_host::notifications::clicked`). Everything else opens Home: Files.
    pub(crate) fn route(self) -> Route {
        match self {
            Kind::NeedsDecision
            | Kind::BackupAttention
            | Kind::ServiceFolder
            | Kind::DeleteRefused
            | Kind::SomebodyElses => Route::section(Section::SyncHistory),
            Kind::MovedOwnerOnly | Kind::NotSharedYet => Route::section(Section::Shared),
            Kind::Security | Kind::SignInRequest | Kind::SyncFinished | Kind::LocalSpace | Kind::NowInFiles => {
                Route::section(Section::Files)
            }
        }
    }
}

/// Whether a toast of this kind is shown: Security always (the pane says these cannot be turned off, so not even
/// "Allow notifications" silences them); every other kind needs "Allow notifications" and its own switch.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn wanted(kind: Kind, switches: &Switches) -> bool {
    match kind {
        Kind::Security | Kind::SignInRequest => true,
        _ if !switches.allow => false,
        Kind::SyncFinished => switches.sync_finished,
        Kind::NeedsDecision | Kind::NotSharedYet => switches.needs_decision,
        Kind::LocalSpace => switches.local_space,
        Kind::BackupAttention => switches.backup_attention,
        Kind::ServiceFolder
        | Kind::DeleteRefused
        | Kind::SomebodyElses
        | Kind::MovedOwnerOnly
        | Kind::NowInFiles => true,
    }
}

/// A toast's two lines.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Words {
    pub title: &'static str,
    pub body: &'static str,
}

/// The words of a kind: the board's (DW-0750's row titles and sentences; DW-1182 and DW-0425 for the folder).
/// Fixed text only, so nothing a person named can reach a toast.
pub(crate) fn words(kind: Kind) -> Words {
    match kind {
        Kind::Security => Words {
            title: "Security change on your account",
            body: "Open Beebeeb to see what changed.",
        },
        Kind::SignInRequest => Words {
            title: "Sign-in request",
            body: "Another device is asking to sign in. Open Beebeeb to approve or deny.",
        },
        Kind::SyncFinished => Words {
            title: "Sync finished",
            body: concat!("Everything on ", beebeeb_engine::device_word!(), " has synced."),
        },
        Kind::NeedsDecision => Words {
            title: "Files need a decision",
            body: "A file changed in two places.",
        },
        Kind::LocalSpace => Words {
            title: concat!("Space on ", beebeeb_engine::device_word!()),
            body: "Downloaded files are near their limit.",
        },
        Kind::BackupAttention => Words {
            title: "Backup needs attention",
            body: "A folder Beebeeb backs up was kept in place.",
        },
        Kind::ServiceFolder => Words {
            title: "Beebeeb manages this folder",
            body: "Backups and the folders Beebeeb services keep can't be moved, renamed or deleted. You can open and download what's inside.",
        },
        Kind::DeleteRefused => Words {
            title: "Couldn't move to Trash",
            body: "It is back in its folder. Nothing was lost.",
        },
        Kind::SomebodyElses => Words {
            title: "Couldn't move or delete",
            body: beebeeb_engine::drive_v2::status::SOMEBODY_ELSES,
        },
        // The sentence a file made in a shared folder gets.
        Kind::MovedOwnerOnly => Words {
            title: "Moved to a shared folder",
            body: beebeeb_engine::owner_keys::OWNER_ONLY_NOTICE,
        },
        Kind::NotSharedYet => Words {
            title: crate::engine_host::notifications::TITLE,
            body: crate::engine_host::notifications::BODY,
        },
        Kind::NowInFiles => Words {
            title: "Not shared with you any more",
            body: "What you changed or made there and was not sent yet is in Files.",
        },
    }
}

/// The words of a notice.
#[allow(dead_code)] // Windows tests read it
pub(crate) fn words_of(notice: &Notice) -> Words {
    words(kind_of(notice))
}

/// Whether `notice` is shown under `switches`, and the words if so: the one decision both OSes act on.
#[cfg(target_os = "macos")]
pub(crate) fn to_show(notice: &Notice, switches: &Switches) -> Option<Words> {
    let kind = kind_of(notice);
    wanted(kind, switches).then(|| words(kind))
}
