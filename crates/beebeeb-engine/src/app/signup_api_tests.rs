//! The pure parts of creating an account: which addresses the engine keeps, the password's verdict
//! and an attempt that was left. The steps against a server are tested through the native source
//! (`engine_host/signup_tests.rs`), on the engine's fake server.

use serde_json::json;

use super::{device_name_to_send, key_made, own_https_address, SignupAttempt, SignupCodeProblem, SignupHint};

fn address(text: &str) -> Option<String> {
    own_https_address(Some(&json!(text)))
}

#[test]
fn only_an_https_page_on_beebeebs_own_domain_is_kept() {
    assert_eq!(
        address("https://app.beebeeb.io/signup").as_deref(),
        Some("https://app.beebeeb.io/signup")
    );
    assert_eq!(address("https://beebeeb.io").as_deref(), Some("https://beebeeb.io"));
    for refused in [
        "http://app.beebeeb.io/signup",
        "https://evil.example/signup",
        "https://beebeeb.io.evil.example/signup",
        "https://evilbeebeeb.io/signup",
        "https://user@app.beebeeb.io/signup",
        "https://app.beebeeb.io:8443/signup",
        "https://app.beebeeb.io\\@evil.example/",
        "https://app.beebeeb.io/sign up",
        "javascript:alert(1)",
        "",
    ] {
        assert_eq!(address(refused), None, "{refused}");
    }
    assert_eq!(own_https_address(None), None);
    assert_eq!(own_https_address(Some(&json!(7))), None);
}

#[test]
fn the_password_is_judged_by_cores_rules_with_no_server_numbers_yet() {
    let attempt = SignupAttempt::new();
    let short = attempt.verdict("short");
    assert_eq!(
        (short.level, short.meets_minimum, short.min_length, short.missing),
        (1, false, 12, 7)
    );
    assert_eq!(short.hint, SignupHint::MoreCharacters);
    let fair = attempt.verdict("alllowercaseletters");
    assert_eq!(
        (fair.level, fair.meets_minimum, fair.hint),
        (2, true, SignupHint::MixCaseAndNumberOrSymbol)
    );
    let strong = attempt.verdict("Mixed-Case-and-1-number");
    assert_eq!((strong.level, strong.hint), (4, SignupHint::None));
}

#[test]
fn the_phrase_counts_as_shown_only_after_a_draw_was_lent() {
    let attempt = SignupAttempt::new();
    assert!(
        !attempt.phrase_was_shown(),
        "nothing drawn yet: signup_phrase_saved refuses"
    );
    // The grid asks, but the worker holds no flow: nothing is lent, so nothing was shown.
    *super::locked(&attempt.phrase_made) = true;
    attempt.with_phrase(&mut |_| {});
    assert!(!attempt.phrase_was_shown());
    *super::locked(&attempt.phrase_shown) = true;
    assert!(attempt.phrase_was_shown());
    attempt.cancel();
    assert!(!attempt.phrase_was_shown());
}

#[test]
fn a_left_attempt_holds_nothing_and_calls_that_started_before_see_it() {
    let attempt = SignupAttempt::new();
    let epoch = attempt.epoch();
    *super::locked(&attempt.phrase_made) = true;
    *super::locked(&attempt.web) = Some("https://beebeeb.io/x".to_string());
    attempt.leave();
    assert!(!attempt.current(epoch), "a call that began before sees it was left");
    attempt.cancel();
    assert!(!*super::locked(&attempt.phrase_made));
    assert_eq!(attempt.web_address(), None);
    let mut lent = false;
    attempt.with_phrase(&mut |_| lent = true);
    assert!(!lent, "no phrase is lent by an attempt that holds none");
}

#[test]
fn a_master_key_that_could_not_be_made_is_an_error_unless_it_was_already_recorded() {
    assert_eq!(key_made(Some(true), false), Ok(true));
    assert_eq!(key_made(Some(false), false), Err(SignupCodeProblem::Other));
    assert_eq!(key_made(None, false), Err(SignupCodeProblem::Left));
    // A code asked again after the key was recorded as saved: nothing to make, nothing to say.
    assert_eq!(key_made(Some(false), true), Ok(false));
}

#[test]
fn cancelling_forgets_that_the_key_was_recorded() {
    let attempt = SignupAttempt::new();
    *super::locked(&attempt.phrase_recorded) = true;
    attempt.cancel();
    assert!(!*super::locked(&attempt.phrase_recorded));
}

#[test]
fn a_device_name_is_made_fit_for_the_server() {
    let sent = |typed: &str| device_name_to_send(typed);
    assert_eq!(sent("Study").as_deref(), Some("Study"));
    assert_eq!(sent("  My study PC \t").as_deref(), Some("My study PC"));
    assert_eq!(sent("Stu\u{7}dy\r\n\u{85}").as_deref(), Some("Study"));
    assert_eq!(sent(&"é".repeat(70)), Some("é".repeat(64)), "characters, not bytes");
    let cut_at_a_space = format!("{} tail", "a".repeat(63));
    assert_eq!(sent(&cut_at_a_space), Some("a".repeat(63)));
    for nothing in ["", "   ", "\n\t", " \u{0} "] {
        assert_eq!(sent(nothing), None);
    }
}
