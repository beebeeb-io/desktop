//! The part after the app quits: swap, start, and back again when the new version does not run. It runs in the finisher,
//! a process of its own (`lib.rs` says why).

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::{MacRefusal, UPDATE_REFUSED, UPDATED_FROM, is_version, stage};

/// How long the app may take to quit after its update was accepted.
pub const QUIT_BOUND: Duration = Duration::from_secs(120);

/// What the service tells its finisher, over a pipe. Names only: the finisher finds the app from its own place, as the
/// service did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The app that has to quit first.
    pub caller: i32,
    pub folder: String,
    pub unpacked: String,
    /// The version that is replaced.
    pub from: String,
    /// The version that replaces it.
    pub to: String,
}

impl Plan {
    pub fn encode(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}\n",
            self.caller, self.folder, self.unpacked, self.from, self.to
        )
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut lines = text.strip_suffix('\n')?.split('\n');
        let plan = Self {
            caller: lines.next()?.parse().ok().filter(|pid| *pid > 1)?,
            folder: lines.next()?.to_owned(),
            unpacked: lines.next()?.to_owned(),
            from: lines.next().filter(|version| is_version(version))?.to_owned(),
            to: lines.next().filter(|version| is_version(version))?.to_owned(),
        };
        lines.next().is_none().then_some(plan)
    }
}

/// Whether an app that was asked to start did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    Yes,
    No,
    /// The system never answered: it may be running.
    Unknown,
}

/// What the finisher needs of the system.
pub trait Host {
    /// Waits for the calling app to be gone; false when it stayed longer than [`QUIT_BOUND`].
    fn wait_for_quit(&self) -> bool;
    /// Exchanges the two apps in one step.
    fn swap(&self, staged: &Path, installed: &Path) -> io::Result<()>;
    fn start(&self, app: &Path, arguments: [&str; 2]) -> Started;
    /// Whether what is at `app` may still run as version `offered` in the place of `installed`.
    fn check(&self, app: &Path, installed: &str, offered: &str) -> Result<(), MacRefusal>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Updated,
    /// The new version is in place, and the system did not say whether it runs. The old copy stays beside it, until the
    /// next update removes it.
    Unconfirmed,
    /// The app never quit; it still is what it was.
    AppStayed,
    /// The old app is in place and was started again.
    KeptOld,
    /// The new version did not start and could not be moved away again.
    Stuck,
    /// The plan does not name a folder of ours.
    BadPlan,
}

/// Carries out `plan` for the installed `app`.
pub fn finish(app: &Path, plan: &Plan, host: &dyn Host) -> Outcome {
    let Some((folder, staged)) = stage::staged(app, &plan.folder, &plan.unpacked) else {
        return Outcome::BadPlan;
    };
    let clean_up = || {
        let _ = fs::remove_dir_all(&folder);
    };
    let start_old = |why: MacRefusal| {
        host.start(app, [UPDATE_REFUSED, why.code()]);
        Outcome::KeptOld
    };
    if !host.wait_for_quit() {
        clean_up();
        return Outcome::AppStayed;
    }
    if host.swap(&staged, app).is_err() {
        clean_up();
        return start_old(MacRefusal::SwapFailed);
    }
    // Checked again where it now is: the app had time to quit since the first check.
    if let Err(refusal) = host.check(app, &plan.from, &plan.to) {
        if host.swap(&staged, app).is_err() {
            return Outcome::Stuck;
        }
        clean_up();
        return start_old(refusal);
    }
    match host.start(app, [UPDATED_FROM, &plan.from]) {
        Started::Yes => {
            clean_up();
            Outcome::Updated
        }
        Started::Unknown => Outcome::Unconfirmed,
        Started::No if host.swap(&staged, app).is_ok() => {
            clean_up();
            start_old(MacRefusal::SwapFailed)
        }
        Started::No => Outcome::Stuck,
    }
}
