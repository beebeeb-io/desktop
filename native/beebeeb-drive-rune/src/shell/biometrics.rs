//! Whether this computer can confirm the person by touch: Touch ID on a Mac (fix-all 2, item 7a). The lock's words are
//! built on it. A Mac without Touch ID (a Mac mini, a Mac with its lid closed on an external keyboard, a virtual machine, a
//! fingerprint that was never added) opens the lock with the account password alone, and the Settings row and the first
//! run's step must say that, not "Touch ID".
//!
//! Asked of the platform's own seam (`platform::windows_hello::availability`: on a Mac, `LAContext`'s biometrics
//! policy), kept for a few seconds so the frames can ask on every draw. Windows keeps its Windows Hello words: this says
//! "available" wherever the answer is not a Mac's. A test says what it wants ([`force`]); a test that says
//! nothing gets the board's words (Touch ID is there).
//!
//! Nothing here opens a lock or decides a rule: the default of the app lock, and what the lock asks, are core's. On a
//! Mac the engine asks [`available`] for that default (`Engine::ask_mac_touch_with`, said in `engine_host::open`):
//! where Touch ID cannot confirm and never could, the app lock of a person who never chose is off (the owner,
//! 2026-12-15).

/// The Mac this runs on can confirm the person by touch, now.
pub fn available() -> bool {
    #[cfg(test)]
    {
        FORCED.with(std::cell::Cell::get).unwrap_or(true)
    }
    #[cfg(not(test))]
    {
        measured()
    }
}

/// Asks [`available`] on a thread of its own, at a start or a wake that may show the lock screen: that screen has the
/// answer by the time it asks for a finger, and the window waits for nothing. Nothing is asked of the person.
pub fn ask_ahead() {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        let _ = std::thread::Builder::new().name("touch-id-there".into()).spawn(available);
    }
}

/// What opens the lock, as the Lock Beebeeb row names it: "Touch ID" (Windows: "Windows Hello"), or "Account password"
/// where this computer cannot confirm by touch.
pub fn unlock_how() -> &'static str {
    if available() {
        beebeeb_engine::unlock_name!()
    } else {
        "Account password"
    }
}

/// What the lock asks for in "Ask for ... when you open the app": "Touch ID", or "your account password".
pub fn ask_for() -> &'static str {
    if available() {
        beebeeb_engine::unlock_name!()
    } else {
        "your account password"
    }
}

/// The way out a sentence offers besides the internet: " or use Touch ID" where there is one, nothing where there is not.
pub fn or_use() -> String {
    if available() {
        format!(" or use {}", beebeeb_engine::unlock_name!())
    } else {
        String::new()
    }
}

#[cfg(not(test))]
fn measured() -> bool {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// How long an answer stands: a fingerprint added in System Settings is seen within this.
    const KEPT_FOR: Duration = Duration::from_secs(30);
    static KEPT: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

    // Test hook for machines with no Touch ID (the VM lane): `BB_FORCE_BIOMETRICS=1` says "Touch ID is there", so the
    // lock screen draws and asks as on a Touch ID Mac. It changes only what is drawn and asked: the prompt itself
    // still reports the machine's real answer, and every rule stays core's. Safe in a release build.
    if std::env::var_os("BB_FORCE_BIOMETRICS").is_some_and(|v| v == "1") {
        return true;
    }
    // Only a Mac's answer is read; Windows says what it said before this existed.
    if !cfg!(target_os = "macos") {
        return true;
    }
    let mut kept = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, answer)) = *kept
        && at.elapsed() < KEPT_FOR
    {
        return answer;
    }
    let answer =
        super::platform::windows_hello::availability() == super::platform::windows_hello::HelloAvailability::Available;
    *kept = Some((Instant::now(), answer));
    answer
}

#[cfg(test)]
thread_local! {
    static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Test: this thread says `answer` until the guard drops (then it is the board's again, "Touch ID is there").
#[cfg(test)]
pub fn force(answer: bool) -> Forced {
    FORCED.with(|forced| forced.set(Some(answer)));
    Forced
}

/// Puts the thread's answer back (see [`force`]).
#[cfg(test)]
pub struct Forced;

#[cfg(test)]
impl Drop for Forced {
    fn drop(&mut self) {
        FORCED.with(|forced| forced.set(None));
    }
}
