//! M11: an update the updater offers, told to the person outside Settings: the b's tooltip, its flyout (DW-1210),
//! one line under the Files window's toolbar, and the sign-in window.
//!
//! It is made from the one thing Settings draws (`General::update`), so the button does what Settings' button does
//! and no version is offered that Settings would not offer. Nothing here checks, asks or times anything: the updater's
//! worker wakes the window, and the window's poll hands a changed notice on ([`follow`]).

use crate::State;
use crate::frames::settings::source::{Press, Update};

/// Where the offered version stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// On offer, not downloaded.
    Available,
    /// Downloaded and verified: it waits for the person's press.
    Downloaded,
    /// The press is being worked on, or no press can install now; `says` is why.
    Working,
    /// A step of the press failed and nothing was installed; `says` is what failed.
    Failed,
    /// A step failed and only the download page can help; the button opens it.
    DownloadPage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateNotice {
    pub version: String,
    pub stage: Stage,
    /// The updater's own words, while a press is worked on or after one did not go through.
    pub says: Option<String>,
}

impl UpdateNotice {
    pub fn of(update: &Update) -> Option<UpdateNotice> {
        let Update::Available { version, press, says } = update else {
            return None;
        };
        let stage = match press {
            Press::Restart if says.is_some() => Stage::Downloaded,
            Press::Restart => Stage::Available,
            Press::Retry => Stage::Failed,
            Press::DownloadPage => Stage::DownloadPage,
            Press::Wait => Stage::Working,
        };
        Some(UpdateNotice {
            version: version.clone(),
            stage,
            says: says.clone(),
        })
    }

    /// A newer version on offer, for tests and the board's frames.
    pub fn sample() -> UpdateNotice {
        UpdateNotice {
            version: "0.9.2".into(),
            stage: Stage::Available,
            says: None,
        }
    }

    /// Nothing is happening to it: the offer as it stands.
    pub fn quiet(&self) -> bool {
        matches!(self.stage, Stage::Available | Stage::Downloaded)
    }

    /// Its line may be closed: not while a press is worked on. The words that stand until Beebeeb restarts may be too:
    /// nothing is worked on then.
    pub fn dismissible(&self) -> bool {
        use crate::engine_host::settings::updates::{HELD_BACK, SYNC_UNCONFIRMED};
        self.stage != Stage::Working || matches!(self.says.as_deref(), Some(HELD_BACK | SYNC_UNCONFIRMED))
    }

    /// The button's words; `None` while the press is worked on.
    pub fn button(&self) -> Option<&'static str> {
        match self.stage {
            Stage::Working => None,
            Stage::Failed => Some(Press::Retry.label()),
            Stage::DownloadPage => Some(Press::DownloadPage.label()),
            Stage::Available | Stage::Downloaded => Some(Press::Restart.label()),
        }
    }

    pub fn title(&self) -> String {
        match self.stage {
            Stage::Downloaded => format!("Version {} is downloaded", self.version),
            _ => format!("Version {} is available", self.version),
        }
    }

    /// The line under the title.
    pub fn line(&self) -> String {
        match (&self.says, self.quiet()) {
            (Some(says), false) => says.clone(),
            _ => "Restart to apply the update.".into(),
        }
    }

    /// The one sentence of the Files window's line.
    pub fn sentence(&self) -> String {
        match (&self.says, self.quiet()) {
            (Some(says), false) => says.clone(),
            _ if self.stage == Stage::Downloaded => {
                format!("Version {} is downloaded and ready to install.", self.version)
            }
            _ => format!("Version {} is available.", self.version),
        }
    }
}

/// For the window's poll: takes what Settings' source says now and hands a change to the window's line, the
/// sign-in window, the b and the flyout. `true`: it changed.
pub fn follow(s: &mut State) -> bool {
    let notice = UpdateNotice::of(&s.settings.source.general().update);
    if s.global.update == notice {
        return false;
    }
    s.global.update = notice.clone();
    s.shell.set_update(notice);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(press: Press, says: Option<&str>) -> Option<UpdateNotice> {
        UpdateNotice::of(&Update::Available {
            version: "0.9.2".into(),
            press,
            says: says.map(str::to_string),
        })
    }

    #[test]
    fn settings_offer_becomes_one_notice_per_stage() {
        assert_eq!(UpdateNotice::of(&Update::Current), None);
        let waits = "Version 0.9.2 is downloaded and verified.";
        let cases = [
            (Press::Restart, None, Stage::Available, Some("Restart to update")),
            (Press::Restart, Some(waits), Stage::Downloaded, Some("Restart to update")),
            (Press::Wait, Some("Starting the update\u{2026}"), Stage::Working, None),
            (Press::Retry, Some("The download stopped."), Stage::Failed, Some("Try again")),
        ];
        for (press, says, stage, button) in cases {
            let notice = offered(press, says).expect("an offer");
            assert_eq!(notice.stage, stage);
            assert_eq!(notice.button(), button, "{stage:?}");
        }
    }

    #[test]
    fn available_and_downloaded_read_differently_and_a_failure_says_what_failed() {
        let available = offered(Press::Restart, None).expect("an offer");
        assert_eq!(available.title(), "Version 0.9.2 is available");
        assert_eq!(available.sentence(), "Version 0.9.2 is available.");
        let downloaded = offered(Press::Restart, Some("waits")).expect("an offer");
        assert_eq!(available.line(), "Restart to apply the update.");
        assert_eq!(downloaded.title(), "Version 0.9.2 is downloaded");
        assert_eq!(downloaded.sentence(), "Version 0.9.2 is downloaded and ready to install.");
        let failed = offered(Press::Retry, Some("Nothing was installed.")).expect("an offer");
        assert_eq!(failed.line(), "Nothing was installed.");
        assert_eq!(failed.sentence(), "Nothing was installed.");
    }
}
