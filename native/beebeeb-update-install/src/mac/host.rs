//! What the finisher asks of the system: wait for the app to quit, swap, start.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSDate, NSError, NSRunLoop, NSString, NSURL};

use super::note;
use super::service::{info, program};
use crate::finish::{Host, QUIT_BOUND, Started, is_program_of};
use crate::{Check, MacRefusal, sys};

/// How long the system may take to say whether the app started. 11 s was measured on a busy Mac.
const START_BOUND: Duration = Duration::from_secs(90);
/// How long the app may then take until it says itself that it has launched. The system counts a process as started while
/// it still holds it back, under its dialog that the app is damaged.
const LAUNCH_BOUND: Duration = Duration::from_secs(90);
/// How often that is looked at.
const LOOK: Duration = Duration::from_millis(250);
/// How long a process may take to go once it is killed.
const KILL_BOUND: Duration = Duration::from_secs(10);
/// A new version that ends within this time after its launch did not start.
const STAYS_UP: Duration = Duration::from_secs(5);
/// How many processes of one app are ended at most, so that it cannot go on for ever.
const MOST_ENDED: usize = 16;
/// `proc_listpids`: the processes of one user (`PROC_UID_ONLY` in `sys/proc_info.h`).
const OF_USER: u32 = 4;

/// Watches one process for its end, from the moment it is made: the number cannot come to mean another process.
pub(super) struct Exit(Option<OwnedFd>);

impl Exit {
    pub(super) fn watch(pid: i32) -> io::Result<Self> {
        // SAFETY: a new descriptor, owned at once; one change is read from a value that outlives the call.
        unsafe {
            let queue = libc::kqueue();
            if queue < 0 {
                return Err(io::Error::last_os_error());
            }
            let queue = OwnedFd::from_raw_fd(queue);
            let watch = libc::kevent {
                ident: pid as usize,
                filter: libc::EVFILT_PROC,
                flags: libc::EV_ADD,
                fflags: libc::NOTE_EXIT,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            if libc::kevent(
                queue.as_raw_fd(),
                &raw const watch,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            ) == 0
            {
                return Ok(Self(Some(queue)));
            }
            match io::Error::last_os_error() {
                // Gone already.
                error if error.raw_os_error() == Some(libc::ESRCH) => Ok(Self(None)),
                error => Err(error),
            }
        }
    }

    /// Whether the process ended within `bound`.
    pub(super) fn within(&self, bound: Duration) -> bool {
        let Some(queue) = &self.0 else { return true };
        let bound = libc::timespec {
            tv_sec: bound.as_secs() as libc::time_t,
            tv_nsec: libc::c_long::from(bound.subsec_nanos()),
        };
        // SAFETY: `kevent` is plain data; one event is written to a place that is valid during the call. No signal
        // handler is installed in the finisher, so the wait is not interrupted.
        unsafe {
            let mut event: libc::kevent = std::mem::zeroed();
            libc::kevent(
                queue.as_raw_fd(),
                std::ptr::null(),
                0,
                &raw mut event,
                1,
                &raw const bound,
            ) == 1
        }
    }
}

pub(super) struct MacHost<'a> {
    pub(super) exit: Exit,
    pub(super) check: &'a dyn Check,
}

impl Host for MacHost<'_> {
    fn check(&self, app: &Path, installed: &str, offered: &str) -> Result<(), MacRefusal> {
        self.check.bundle(app, installed, offered)
    }

    fn wait_for_quit(&self) -> bool {
        self.exit.within(QUIT_BOUND)
    }

    fn swap(&self, staged: &Path, installed: &Path) -> io::Result<()> {
        let result = sys::exchange(staged, installed);
        match &result {
            Ok(()) => note("swapped"),
            Err(error) => note(&format!("swap failed: code {}", error.raw_os_error().unwrap_or(0))),
        }
        result
    }

    fn open(&self, app: &Path, arguments: [&str; 2]) -> (Option<i32>, Started) {
        let Some(path) = app.to_str() else {
            return (None, Started::No);
        };
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let how = NSWorkspaceOpenConfiguration::configuration();
        how.setArguments(&NSArray::from_retained_slice(&arguments.map(NSString::from_str)));
        // Never the one that has just quit, which the system may still count as running.
        how.setCreatesNewApplicationInstance(true);
        // An app that cannot be opened is our answer to give, not a dialog of the system's.
        how.setPromptsUserIfNeeded(false);
        how.setAddsToRecentItems(false);
        let (told, answer) = mpsc::channel();
        let handler = RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
            // SAFETY: the system hands an object or null for each, alive for this call.
            let (app, error) = unsafe { (app.as_ref(), error.as_ref()) };
            let _ = told.send(match app {
                Some(app) => Ok(app.processIdentifier()),
                None => Err(error.map_or(0, NSError::code)),
            });
        });
        NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(&url, &how, Some(&handler));
        match answer.recv_timeout(START_BOUND) {
            Ok(Ok(pid)) => (Some(pid), launched(pid, Exit::watch(pid))),
            Ok(Err(code)) => {
                note(&format!("not started: code {code}"));
                (None, Started::No)
            }
            Err(_) => {
                note("the system did not say whether the app started");
                (None, Started::Unknown)
            }
        }
    }

    fn running(&self, app: &Path, seen: &[i32]) -> Option<(i32, Started)> {
        // The app itself, not a helper beside it, which never comes up as an app.
        let name = info(app, "CFBundleExecutable")?;
        let (pid, exit) = find(app, seen, |program| {
            program.file_name().is_some_and(|file| file == name.as_str())
        })?;
        note("a copy runs already");
        Some((pid, launched(pid, exit)))
    }

    fn end(&self, app: &Path) {
        let mut seen = Vec::new();
        while seen.len() < MOST_ENDED {
            let Some((pid, exit)) = find(app, &seen, |_| true) else {
                return;
            };
            seen.push(pid);
            // SAFETY: takes numbers. `pid` was found to run from `app` after its end was watched for.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            let ended = exit.is_ok_and(|exit| exit.within(KILL_BOUND));
            note(if ended {
                "ended a running copy"
            } else {
                "a running copy did not end"
            });
        }
    }
}

/// A process of this user that runs a program directly in `app`'s `Contents/MacOS`, watched for its end.
fn find(app: &Path, seen: &[i32], which: impl Fn(&Path) -> bool) -> Option<(i32, io::Result<Exit>)> {
    let runs = |pid: i32| program(pid).is_some_and(|program| which(&program) && is_program_of(&program, app));
    processes()
        .into_iter()
        .filter(|pid| *pid > 1 && !seen.contains(pid) && runs(*pid))
        .map(|pid| (pid, Exit::watch(pid)))
        // Asked again now that it is watched: until then the number could come to mean another process.
        .find(|(pid, _)| runs(*pid))
}

/// The processes of this user.
fn processes() -> Vec<i32> {
    // SAFETY: without a buffer the size that is needed now is told, in bytes.
    let needed = unsafe { libc::proc_listpids(OF_USER, sys::user(), std::ptr::null_mut(), 0) };
    // Room for some that start in between.
    let mut pids = vec![0i32; needed.max(0) as usize / size_of::<i32>() + 64];
    // SAFETY: a buffer writable for the size given, in bytes.
    let filled = unsafe {
        libc::proc_listpids(
            OF_USER,
            sys::user(),
            pids.as_mut_ptr().cast(),
            size_of_val(pids.as_slice()) as libc::c_int,
        )
    };
    pids.truncate(filled.max(0) as usize / size_of::<i32>());
    pids
}

/// Whether the app that now runs as `pid` comes up and stays up. One that does not come up is ended, so that nothing runs
/// from the copy that is moved away again.
fn launched(pid: i32, exit: io::Result<Exit>) -> Started {
    let Ok(exit) = exit else {
        note("started, but could not be watched");
        return Started::Unknown;
    };
    let until = Instant::now() + LAUNCH_BOUND;
    loop {
        if exit.within(LOOK) {
            note("started, and ended at once");
            return Started::No;
        }
        // What the system tells about a running app changes only while the main thread's run loop runs.
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
        if NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .is_some_and(|app| app.isFinishedLaunching())
        {
            break;
        }
        if Instant::now() > until {
            // SAFETY: takes numbers. The process is watched and has not ended, so `pid` is still it.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            note("started, but never came up");
            return if exit.within(KILL_BOUND) {
                Started::No
            } else {
                Started::Unknown
            };
        }
    }
    if exit.within(STAYS_UP) {
        note("launched, and ended at once");
        return Started::No;
    }
    note("started");
    Started::Yes
}
