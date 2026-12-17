//! App lock at the engine, against the loopback fake of the password path (`lock_password_api_tests.rs`): core's rule
//! for who may change it and with which proof, the session a change was asked for, and the automatic lock. Every
//! name, address and password is invented. The restart (what a start does with it) is in `tests/host_contract.rs`.

use beebeeb_core::screen_lock::wait_after_ms;

use super::super::tests::{PASSWORD, SLOT, T0, WRONG, entry, open_engine, requests, secret, serial, server};
use super::*;
use crate::keychain::AuthSecretStore;
use crate::signin::memory_store::MemoryCredentials;

fn stored(credentials: &MemoryCredentials) -> Option<Vec<u8>> {
    entry(credentials, LockFlag::AppLock)
}

#[test]
fn app_lock_is_on_until_a_proof_given_for_that_change_turns_it_off_and_on_asks_nothing() {
    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    let turn = engine.session_turn();
    // A fresh profile has app lock OFF on every platform (win-22); turning it on is the person's explicit choice.
    assert_eq!(engine.app_lock_for(turn), Ok(false), "absent is off");
    assert!(!engine.app_lock_when_never_chosen());
    assert_eq!(engine.app_lock_source(), AppLockSource::Default);
    assert_eq!(stored(&credentials), None);
    assert_eq!(engine.set_app_lock_for_at(turn, true, None, T0), Ok(()));
    assert_eq!(stored(&credentials).as_deref(), Some(&b"1"[..]));
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    let asked = requests(&api);
    // Off without a proof, or with an empty password: core's "the proof comes first", nothing written or sent.
    assert_eq!(
        engine.set_app_lock_for_at(turn, false, None, T0),
        Err(AppLockRefused::ProofNeeded)
    );
    assert_eq!(
        engine.set_app_lock_for_at(turn, false, Some(AppLockProof::Password(secret(""))), T0),
        Err(AppLockRefused::ProofNeeded)
    );
    assert_eq!(stored(&credentials).as_deref(), Some(&b"1"[..]));
    // Windows Hello verified the person, for this change: off.
    assert_eq!(
        engine.set_app_lock_for_at(turn, false, Some(AppLockProof::PlatformVerified), T0),
        Ok(())
    );
    assert_eq!(stored(&credentials).as_deref(), Some(&b"0"[..]));
    assert_eq!(engine.app_lock_for(turn), Ok(false));
    // On asks for nothing.
    assert_eq!(engine.set_app_lock_for_at(turn, true, None, T0), Ok(()));
    assert_eq!(stored(&credentials).as_deref(), Some(&b"1"[..]));
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    assert_eq!(requests(&api), asked, "nothing of this was asked of the server");
}

#[test]
fn a_wrong_password_changes_nothing_and_says_the_wait_and_the_right_one_turns_it_off() {
    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    engine.set_app_lock_for(engine.session_turn(), true, None).unwrap(); // app lock is off until turned on (win-22)
    let turn = engine.session_turn();
    assert_eq!(
        engine.set_app_lock_for_at(turn, false, Some(AppLockProof::Password(secret(WRONG))), T0),
        Err(AppLockRefused::Wrong {
            wait_ms: wait_after_ms(1),
            local_check_off: false
        })
    );
    assert_eq!(stored(&credentials), None, "a wrong password writes nothing");
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    let after_the_wait = T0 + wait_after_ms(1) + 1;
    assert_eq!(
        engine.set_app_lock_for_at(
            turn,
            false,
            Some(AppLockProof::Password(secret(PASSWORD))),
            after_the_wait
        ),
        Ok(())
    );
    assert_eq!(stored(&credentials).as_deref(), Some(&b"0"[..]));
}

#[test]
fn an_answer_for_a_session_that_moved_on_writes_nothing() {
    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    let pressed = engine.session_turn();
    // The screen locks and opens again while the prompt is up: the press is of another turn.
    engine.lock_screen().unwrap();
    engine.unlock_screen_platform_verified(engine.session_turn()).unwrap();
    assert_eq!(engine.lock_state(), LockState::Open);
    assert_eq!(
        engine.set_app_lock_for_at(pressed, false, Some(AppLockProof::PlatformVerified), T0),
        Err(AppLockRefused::Overtaken)
    );
    assert_eq!(
        engine.set_app_lock_for_at(pressed, true, None, T0),
        Err(AppLockRefused::Overtaken)
    );
    assert_eq!(engine.app_lock_for(pressed), Err(AppLockRefused::Overtaken));
    assert_eq!(stored(&credentials), None);
}

#[test]
fn only_an_open_app_changes_it() {
    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    engine.lock_screen().unwrap();
    let turn = engine.session_turn();
    assert_eq!(
        engine.set_app_lock_for_at(turn, true, None, T0),
        Err(AppLockRefused::NotOpen)
    );
    assert_eq!(
        engine.set_app_lock_for_at(turn, false, Some(AppLockProof::PlatformVerified), T0),
        Err(AppLockRefused::NotOpen)
    );
    assert_eq!(stored(&credentials), None);
}

#[test]
fn the_automatic_lock_follows_app_lock_and_lock_now_locks_whatever_it_says() {
    let _serial = serial();
    let api = server();
    let (engine, _credentials) = open_engine(&api.base);
    engine.set_app_lock_for(engine.session_turn(), true, None).unwrap(); // app lock is off until turned on (win-22)
    // On (absent): away locks the screen, once; every earlier answer is for another turn.
    let before = engine.session_turn();
    assert_eq!(engine.lock_after_away(), LockState::ScreenLocked);
    let locked = engine.session_turn();
    assert_ne!(locked, before);
    assert_eq!(engine.lock_after_away(), LockState::ScreenLocked);
    assert_eq!(engine.session_turn(), locked, "already locked: not again");
    // Off: away changes nothing, and "Lock now" still locks.
    engine.unlock_screen_platform_verified(engine.session_turn()).unwrap();
    let turn = engine.session_turn();
    engine
        .set_app_lock_for_at(turn, false, Some(AppLockProof::PlatformVerified), T0)
        .unwrap();
    assert_eq!(engine.lock_after_away(), LockState::Open);
    assert_eq!(engine.session_turn(), turn);
    engine.lock_screen().unwrap();
    assert_eq!(engine.lock_state(), LockState::ScreenLocked);
}

#[test]
fn an_app_lock_entry_that_does_not_read_counts_as_on() {
    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    credentials
        .store_for(SLOT)
        .save_lock_flag(LockFlag::AppLock, b"maybe")
        .unwrap();
    assert_eq!(engine.app_lock_for(engine.session_turn()), Ok(true));
    assert_eq!(engine.lock_after_away(), LockState::ScreenLocked);
}

/// Fix-all 2, item 7a: where the setting comes from is told for the app's log. Never stored is the rule's default (core:
/// absent is on); a switch the person made is theirs, also when it says what the default says; an entry that is neither
/// value is not known, and counts as on.
#[test]
fn the_setting_says_whether_it_is_the_default_or_the_persons_own_choice() {
    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    let turn = engine.session_turn();
    assert_eq!(engine.app_lock_source(), AppLockSource::Default);
    assert_eq!(engine.app_lock_for(turn), Ok(false), "the default is off");
    // Turned on by the person: on, as before, and now their own.
    assert_eq!(engine.set_app_lock_for_at(turn, true, None, T0), Ok(()));
    assert_eq!(engine.app_lock_source(), AppLockSource::Person);
    assert_eq!(
        engine.set_app_lock_for_at(turn, false, Some(AppLockProof::PlatformVerified), T0),
        Ok(())
    );
    assert_eq!(engine.app_lock_source(), AppLockSource::Person);
    // Something that is neither value (another build's) is not a choice anyone made: on, said as unreadable.
    credentials
        .store_for(SLOT)
        .save_lock_flag(LockFlag::AppLock, b"maybe")
        .unwrap();
    assert_eq!(engine.app_lock_source(), AppLockSource::Unreadable);
    assert_eq!(AppLockSource::Default.word(), "default");
    assert_eq!(AppLockSource::Person.word(), "person");
}

/// Fix-all 2, item 7a (the owner, 2026-12-15): on a Mac without Touch ID a person who never chose has app lock off
/// (core's default for that computer), nothing is written for it, and Settings still offers the switch: on asks
/// nothing and is theirs from then on; off again needs its proof, as everywhere.
#[test]
fn on_a_mac_without_touch_id_app_lock_is_off_until_the_person_turns_it_on() {
    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    engine.ask_mac_touch_with(|| false);
    let turn = engine.session_turn();
    assert_eq!(engine.app_lock_device(), AppLockDevice::MacWithoutTouchId);
    assert_eq!(engine.app_lock_source(), AppLockSource::Default);
    assert_eq!(engine.app_lock_for(turn), Ok(false), "never chosen: off on this Mac");
    assert_eq!(engine.lock_after_away(), LockState::Open, "nothing locks by itself");
    assert_eq!(stored(&credentials), None, "the default writes nothing");
    assert_eq!(
        entry(&credentials, LockFlag::TouchSeen),
        None,
        "nor a mark: Touch ID never confirmed"
    );
    // The switch in Settings: on asks nothing.
    assert_eq!(engine.set_app_lock_for_at(turn, true, None, T0), Ok(()));
    assert_eq!(stored(&credentials).as_deref(), Some(&b"1"[..]));
    assert_eq!(engine.app_lock_source(), AppLockSource::Person);
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    // Off again is a weaker lock the person asks for: the proof comes first, here too.
    assert_eq!(
        engine.set_app_lock_for_at(turn, false, None, T0),
        Err(AppLockRefused::ProofNeeded)
    );
    assert_eq!(
        engine.lock_after_away(),
        LockState::ScreenLocked,
        "their own choice locks"
    );
}

/// Item 7a: only the absent entry follows the computer. On every other computer (nobody said) never chosen is on, as
/// before; an entry that does not read is on, also on a Mac without Touch ID; and the host is asked at every read,
/// so a finger added while the app runs counts at once.
#[test]
fn the_default_follows_the_computer_and_nothing_else_does() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    engine.set_app_lock_for(engine.session_turn(), true, None).unwrap(); // app lock is off until turned on (win-22)
    let turn = engine.session_turn();
    assert_eq!(
        engine.app_lock_device(),
        AppLockDevice::Other,
        "nobody said: every other computer"
    );
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    let touch_id = Arc::new(AtomicBool::new(false));
    let seen = touch_id.clone();
    engine.ask_mac_touch_with(move || seen.load(Ordering::SeqCst));
    assert_eq!(engine.app_lock_for(turn), Ok(false));
    // An entry that is neither value is not a default: it counts as on on this Mac too.
    credentials
        .store_for(SLOT)
        .save_lock_flag(LockFlag::AppLock, b"maybe")
        .unwrap();
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    credentials.store_for(SLOT).delete_lock_flag(LockFlag::AppLock).unwrap();
    assert_eq!(engine.app_lock_for(turn), Ok(false));
    // A finger was added in System Settings: the same absent entry is on, with no restart.
    touch_id.store(true, Ordering::SeqCst);
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    assert_eq!(stored(&credentials), None, "still nobody's choice");

    // The automatic lock takes an entry that does not read the same way on a Mac without Touch ID: it locks.
    let (engine, credentials) = open_engine(&api.base);
    engine.ask_mac_touch_with(|| false);
    assert_eq!(engine.lock_after_away(), LockState::Open, "never chosen: nothing locks");
    credentials
        .store_for(SLOT)
        .save_lock_flag(LockFlag::AppLock, b"maybe")
        .unwrap();
    assert_eq!(engine.lock_after_away(), LockState::ScreenLocked);
}

/// Item 7a, the review of 2026-12-15 ("with Touch ID unchanged"): a Mac that has had Touch ID never becomes one
/// without it. Its sensor going out of reach while the app runs (the lid closed on a dock, the keyboard switched off)
/// leaves the default on: nothing may turn off, with no proof, a lock that was on.
#[test]
fn a_mac_that_has_had_touch_id_keeps_its_lock_when_its_sensor_goes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    engine.set_app_lock_for(engine.session_turn(), true, None).unwrap(); // app lock is off until turned on (win-22)
    let turn = engine.session_turn();
    let touch_id = Arc::new(AtomicBool::new(true));
    let seen = touch_id.clone();
    engine.ask_mac_touch_with(move || seen.load(Ordering::SeqCst));
    assert_eq!(engine.app_lock_for(turn), Ok(true), "with Touch ID: on, as before");
    assert_eq!(
        entry(&credentials, LockFlag::TouchSeen).as_deref(),
        Some(&b"1"[..]),
        "the engine keeps that Touch ID could confirm"
    );
    // The sensor is out of reach.
    touch_id.store(false, Ordering::SeqCst);
    assert_eq!(engine.app_lock_device(), AppLockDevice::Other);
    assert_eq!(engine.app_lock_for(turn), Ok(true), "still on");
    assert_eq!(engine.app_lock_source(), AppLockSource::Default);
    assert_eq!(stored(&credentials), None, "and still nobody's choice");
    assert_eq!(
        engine.lock_after_away(),
        LockState::ScreenLocked,
        "the automatic lock still locks"
    );
}

/// A store that refuses the mark is asked again at the next read, and this run remembers by itself: the lock stays
/// on when the sensor goes, and the mark is there once the store takes it.
#[test]
fn a_store_that_refuses_the_touch_id_mark_is_asked_again_and_the_run_remembers() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let _serial = serial();
    let api = server();
    let (engine, credentials) = open_engine(&api.base);
    engine.set_app_lock_for(engine.session_turn(), true, None).unwrap(); // app lock is off until turned on (win-22)
    let turn = engine.session_turn();
    let touch_id = Arc::new(AtomicBool::new(true));
    let seen = touch_id.clone();
    engine.ask_mac_touch_with(move || seen.load(Ordering::SeqCst));
    credentials.fail_lock_writes(true);
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    assert_eq!(entry(&credentials, LockFlag::TouchSeen), None, "the store refused it");
    // The sensor goes while the store still refuses: this run remembers.
    touch_id.store(false, Ordering::SeqCst);
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    assert_eq!(entry(&credentials, LockFlag::TouchSeen), None);
    // The store takes writes again: the next read keeps it, with the sensor still out of reach.
    credentials.fail_lock_writes(false);
    assert_eq!(engine.app_lock_for(turn), Ok(true));
    assert_eq!(
        entry(&credentials, LockFlag::TouchSeen).as_deref(),
        Some(&b"1"[..]),
        "kept for the next start"
    );
}

/// The mark alone decides after a restart, and a store that will not say counts as "it could": the safe side is the
/// lock that stays on.
#[test]
fn the_touch_id_mark_keeps_the_default_on_and_one_that_cannot_be_read_does_too() {
    let _serial = serial();
    let api = server();
    for mark in [&b"1"[..], &b"maybe"[..]] {
        let (engine, credentials) = open_engine(&api.base);
    engine.set_app_lock_for(engine.session_turn(), true, None).unwrap(); // app lock is off until turned on (win-22)
        let turn = engine.session_turn();
        engine.ask_mac_touch_with(|| false);
        assert_eq!(engine.app_lock_for(turn), Ok(false), "never could: off");
        credentials
            .store_for(SLOT)
            .save_lock_flag(LockFlag::TouchSeen, mark)
            .unwrap();
        assert_eq!(engine.app_lock_device(), AppLockDevice::Other, "{mark:?}");
        assert_eq!(engine.app_lock_for(turn), Ok(true), "{mark:?}");
    }
    // It is one of the lock entries: removed with them at a sign-out and at an account's first sign-in.
    assert!(LockFlag::ALL.contains(&LockFlag::TouchSeen));
}
