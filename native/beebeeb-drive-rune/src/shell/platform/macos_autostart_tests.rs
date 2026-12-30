//! Fakes only: nothing is registered and no LaunchAgents folder is read.

use std::cell::Cell;

use super::*;

struct Fake {
    status: Cell<Status>,
    fail: bool,
    calls: Cell<u32>,
}

fn fake(status: Status, fail: bool) -> Fake {
    Fake {
        status: Cell::new(status),
        fail,
        calls: Cell::new(0),
    }
}

impl LoginItems for Fake {
    fn status(&self) -> Status {
        self.status.get()
    }
    fn register(&self) -> Result<(), ()> {
        self.calls.set(self.calls.get() + 1);
        if self.fail {
            Err(())
        } else {
            self.status.set(Status::Enabled);
            Ok(())
        }
    }
    fn unregister(&self) -> Result<(), ()> {
        self.calls.set(self.calls.get() + 1);
        if self.fail {
            Err(())
        } else {
            self.status.set(Status::NotRegistered);
            Ok(())
        }
    }
}

#[test]
fn status_maps_to_on_or_off() {
    for (raw, on) in [(0, false), (1, true), (2, true), (3, false), (9, false), (-1, false)] {
        assert_eq!(Status::from_raw(raw).is_on(), on, "raw {raw}");
    }
}

#[test]
fn turning_on_and_off_registers_and_unregisters() {
    let items = fake(Status::NotRegistered, false);
    set_with(&items, true).unwrap();
    assert!(enabled_with(&items));
    set_with(&items, false).unwrap();
    assert!(!enabled_with(&items));
    assert_eq!(items.calls.get(), 2);
}

#[test]
fn asking_for_what_is_so_does_nothing() {
    let items = fake(Status::Enabled, true);
    set_with(&items, true).unwrap();
    assert_eq!(items.calls.get(), 0);
}

#[test]
fn a_refused_register_answers_os_with_fixed_words() {
    let items = fake(Status::NotRegistered, true);
    match set_with(&items, true) {
        Err(PlatformError::Os(words)) => assert_eq!(words, REGISTER_FAILED),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_legacy_agent_is_found_in_the_given_folder_only() {
    let dir = std::env::temp_dir().join(format!("bb-dm05-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(legacy_agent_in(&dir).is_none());
    std::fs::write(dir.join("Beebeeb.plist"), "x").unwrap();
    assert!(legacy_agent_in(&dir).is_some());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_nothing_at_all_is_left_off() {
    for (status, left_off) in [
        (Status::NotRegistered, true),
        (Status::NotFound, true),
        (Status::Enabled, false),
        (Status::RequiresApproval, false),
        (Status::Unknown(9), false),
    ] {
        assert_eq!(left_off_with(status), left_off, "{status:?}");
    }
}

#[test]
fn reopening_is_asked_and_taken_back_in_pairs() {
    let left = AtomicBool::new(false);
    for (on, call) in [
        (false, None),
        (true, Some(true)),
        (true, None),
        (false, Some(false)),
        (false, None),
    ] {
        assert_eq!(change(&left, on), call);
    }
}

#[test]
fn on_then_off_gives_one_call_back_to_appkit() {
    let left = AtomicBool::new(false);
    let calls = Cell::new(Vec::new());
    let mut tell = |on: bool| {
        let mut now = calls.take();
        now.push(on);
        calls.set(now);
    };
    // On, then off: one call each way, nothing while the answer stays the same.
    follow(&left, true, &mut tell);
    follow(&left, true, &mut tell);
    follow(&left, false, &mut tell);
    follow(&left, false, &mut tell);
    assert_eq!(calls.take(), vec![true, false]);
}

#[test]
fn a_read_for_reopening_is_due_at_most_once_in_ten_seconds() {
    let t0 = Instant::now();
    let seconds = Duration::from_secs;
    assert_eq!(wait_from(None, t0), Some(Duration::ZERO));
    assert_eq!(wait_from(Some(t0), t0 + seconds(10)), Some(Duration::ZERO));
    // Sooner: it waits for the rest of the ten seconds, and the ones after it need no read of their own.
    assert_eq!(wait_from(Some(t0), t0 + seconds(4)), Some(seconds(6)));
    assert_eq!(wait_from(Some(t0 + seconds(10)), t0 + seconds(5)), None);
}
