//! Why an update was not installed: the one place in this crate that holds the codes. Task 06 replaces this file with
//! the updater crate's type of the same name (epic drive-mac-093, Interfaces); nothing else has to change.

use std::fmt;

/// Why the service, or the check it was given, refused. The text code is stable: it travels to the app, also as the
/// value of `--update-refused`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacRefusal {
    BadArchive,
    BadSignature,
    WrongTeam,
    WrongIdentifier,
    NotNotarised,
    NotNewer,
    NotWritable,
    Translocated,
    DiskImage,
    SwapFailed,
    ServiceUnavailable,
}

impl MacRefusal {
    pub const ALL: [Self; 11] = [
        Self::BadArchive,
        Self::BadSignature,
        Self::WrongTeam,
        Self::WrongIdentifier,
        Self::NotNotarised,
        Self::NotNewer,
        Self::NotWritable,
        Self::Translocated,
        Self::DiskImage,
        Self::SwapFailed,
        Self::ServiceUnavailable,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::BadArchive => "bad_archive",
            Self::BadSignature => "bad_signature",
            Self::WrongTeam => "wrong_team",
            Self::WrongIdentifier => "wrong_identifier",
            Self::NotNotarised => "not_notarised",
            Self::NotNewer => "not_newer",
            Self::NotWritable => "not_writable",
            Self::Translocated => "translocated",
            Self::DiskImage => "disk_image",
            Self::SwapFailed => "swap_failed",
            Self::ServiceUnavailable => "service_unavailable",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|refusal| refusal.code() == code)
    }
}

impl fmt::Display for MacRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for MacRefusal {}
