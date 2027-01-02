//! The lock's lines in the app's log, for the real-app lane (`scripts/realtest`, which keeps the app's stderr and its
//! file log): what the app lock decided at the start, and what a lock did with an open document. Fixed words, and
//! the words of the setting (`on`, `off`, `default`, `person`): never a name, a path or a byte.

use beebeeb_engine::app::lock_password_api::{AppLockSource, LockAfter};

/// A stderr line; a test reads the lines this thread wrote.
fn line(text: String) {
    eprintln!("{text}");
    #[cfg(test)]
    LINES.with(|lines| lines.borrow_mut().push(text));
}

#[cfg(test)]
thread_local! {
    static LINES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Test: the stderr lines this thread wrote since the last call, taken.
#[cfg(test)]
pub fn take_lines() -> Vec<String> {
    LINES.with(|lines| std::mem::take(&mut *lines.borrow_mut()))
}

/// The app lock at the start of a run: whether this Mac can confirm the person by touch (`biometrics`), whether the lock
/// is on, where that comes from (`default`: nothing was ever stored, so the rule's own default stands; `person`: the
/// person's own choice, a switch they made), and how long it waits before it locks again (`label`: the menu's words;
/// the file log says the seconds of idle time that lock it). The words of the file log's line are literals of this one
/// call: the log's vocabulary (`log_file`) lets only those words through.
pub fn app_lock_decision(
    biometrics: bool,
    lock_on: Option<bool>,
    source: AppLockSource,
    after: Option<LockAfter>,
    label: &str,
) {
    line(format!(
        "app lock: biometrics={} lock={} source={} after={label}",
        if biometrics { "yes" } else { "no" },
        match lock_on {
            Some(true) => "on",
            Some(false) => "off",
            None => "unknown",
        },
        source.word(),
    ));
    tracing::info!(
        biometrics = if biometrics { "yes" } else { "no" },
        lock = match lock_on {
            Some(true) => "on",
            Some(false) => "off",
            None => "unknown",
        },
        source = match source {
            AppLockSource::Default => "default",
            AppLockSource::Person => "person",
            AppLockSource::Unreadable => "unreadable",
        },
        after_seconds = after.map_or(0, |after| after.idle().as_secs()),
        "app lock at the start"
    );
}

/// The screen locked while a file was open in the window: the file stays as it is, covered, until the screen opens.
pub fn kept_open_file() {
    line("locked with an open document: kept".to_string());
    tracing::info!("locked with an open document: kept");
}

/// The screen opened on the lock that covered an open file: it is the same file, in the same state, not read again.
pub fn back_as_it_was() {
    line("unlocked: the open document is back as it was".to_string());
    tracing::info!("unlocked: the open document is back as it was");
}
