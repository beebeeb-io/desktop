//! The part after the app quits: swap, start, and back again when the new version does not run. It runs in the finisher,
//! a process of its own (`lib.rs` says why).
//!
//! The person can open the app at any moment of it. The app runs once: of two copies the later one hands over to the first
//! and ends. So a copy that ends says nothing by itself; what counts is whether any copy runs from the app's place
//! ([`start`]). And nothing may keep running from a copy that is moved away: it is ended first.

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
    /// Opens `app` and sees whether it comes up. With the number of its process, when the system gave one.
    fn open(&self, app: &Path, arguments: [&str; 2]) -> (Option<i32>, Started);
    /// The same for a copy that runs from `app` already, whoever opened it. `None` when there is none, those in `seen`
    /// left out. A copy counts for where its files are now: one from before a swap belongs to the other place.
    fn running(&self, app: &Path, seen: &[i32]) -> Option<(i32, Started)>;
    /// Ends every copy that runs from `app`.
    fn end(&self, app: &Path);
    /// Whether what is at `app` may still run as version `offered` in the place of `installed`.
    fn check(&self, app: &Path, installed: &str, offered: &str) -> Result<(), MacRefusal>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Updated,
    /// The new version is in place, and the system did not say whether it runs. The old copy was started from beside it
    /// (it hands over and ends when the new one does run), and stays there until the next update removes it.
    Unconfirmed,
    /// The app never quit; it still is what it was.
    AppStayed,
    /// The old app is in place and was started again.
    KeptOld,
    /// The new version did not start and could not be moved away again. The old copy was started from beside it.
    Stuck,
    /// The plan does not name a folder of ours.
    BadPlan,
}

/// How many copies are looked at before an app counts as not started.
const COPIES: usize = 4;

/// Starts `app`, unless a copy of it runs already. When ours does not stay, another copy that runs is the answer.
fn start(host: &dyn Host, app: &Path, arguments: [&str; 2]) -> Started {
    let mut seen = Vec::new();
    let mut opened = false;
    let mut answer = Started::No;
    for _ in 0..COPIES {
        let (pid, started) = match host.running(app, &seen) {
            Some((pid, started)) => (Some(pid), started),
            None if !opened => {
                opened = true;
                host.open(app, arguments)
            }
            None => break,
        };
        seen.extend(pid);
        match started {
            Started::Yes => return Started::Yes,
            // It may still be running: a later "no" is about another copy.
            Started::Unknown => answer = Started::Unknown,
            Started::No => {}
        }
    }
    answer
}

/// Whether `program` is a file directly in the `Contents/MacOS` of `app`, by the folder itself: one folder can have
/// several paths.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_program_of(program: &Path, app: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let folder = |path: &Path| fs::metadata(path).ok().map(|about| (about.dev(), about.ino()));
    let Some(name) = app.file_name() else { return false };
    program
        .parent()
        // By name first, so that no other app's folder is looked at.
        .filter(|parent| parent.ends_with(Path::new(name).join("Contents/MacOS")))
        .and_then(folder)
        .is_some_and(|found| folder(&app.join("Contents/MacOS")) == Some(found))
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
        start(host, app, [UPDATE_REFUSED, why.code()]);
        Outcome::KeptOld
    };
    // The old copy, from our folder, which therefore stays.
    let start_beside = |outcome: Outcome| {
        start(host, &staged, [UPDATE_REFUSED, MacRefusal::Stuck.code()]);
        outcome
    };
    let swap_back = || {
        host.end(app);
        let back = host.swap(&staged, app).is_ok();
        if back {
            // One that was opened just before the swap.
            host.end(&staged);
        }
        back
    };
    if !host.wait_for_quit() {
        clean_up();
        return Outcome::AppStayed;
    }
    if let Err(error) = host.swap(&staged, app) {
        clean_up();
        return start_old(stage::swap_failed(&error));
    }
    // Checked again where it now is: the app had time to quit since the first check.
    if let Err(refusal) = host.check(app, &plan.from, &plan.to) {
        if !swap_back() {
            return start_beside(Outcome::Stuck);
        }
        clean_up();
        return start_old(refusal);
    }
    match start(host, app, [UPDATED_FROM, &plan.from]) {
        Started::Yes => {
            clean_up();
            Outcome::Updated
        }
        Started::Unknown => start_beside(Outcome::Unconfirmed),
        Started::No if swap_back() => {
            clean_up();
            start_old(MacRefusal::SwapFailed)
        }
        Started::No => start_beside(Outcome::Stuck),
    }
}
