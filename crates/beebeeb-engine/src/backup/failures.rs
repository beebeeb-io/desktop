//! Why a file could not be backed up, in words for the Backups page ("Documents · the file is open in another app").
//! The reasons are what the uploader, the queue and the passes wrote (`state_db::backup_failures`); never a raw error.

use crate::diagnostic_redaction::{DiagnosticErrorCode, classify_error_code};

/// The words for `reason`; `detail` is the queue's own error for an upload that gave up (read here, never shown).
pub fn words(reason: &str, detail: Option<&str>) -> &'static str {
    match reason {
        "unreadable" => concat!(
            "the file is open in another app, or ",
            device_word!(),
            " doesn't let Beebeeb read it"
        ),
        "changing" => "it kept changing while it was backing up",
        "again" => "its upload was cut off each time",
        "refused" => "Beebeeb didn't take it",
        "locked" => "it was in use",
        "quota" => "there isn't enough space in your Beebeeb",
        "permission" => "this account may not add files to this backup",
        "key_replaced" => "it was made ready with an earlier key of your account",
        super::skips::UNREAD_FOLDER => concat!(device_word_cap!(), " doesn't let Beebeeb open this folder, so nothing in it is backed up"),
        super::skips::TOO_DEEP => "it is inside too many folders, so nothing in it is backed up",
        "gave_up" => gave_up(detail),
        _ => "it didn't upload",
    }
}

/// `reason` is about a folder with all that is in it, never one file.
pub fn is_folder(reason: &str) -> bool {
    matches!(reason, super::skips::UNREAD_FOLDER | super::skips::TOO_DEEP)
}

fn gave_up(detail: Option<&str>) -> &'static str {
    let Some(detail) = detail else {
        return "it didn't upload after 5 tries";
    };
    if detail == crate::state_db::STOPPED_PARENT_TRASHED {
        return "its folder in Backups is in the Trash";
    }
    match classify_error_code(detail) {
        DiagnosticErrorCode::Network | DiagnosticErrorCode::Timeout => "Beebeeb couldn't be reached",
        DiagnosticErrorCode::ServerError => "Beebeeb couldn't take it after 5 tries",
        _ => "it didn't upload after 5 tries",
    }
}
