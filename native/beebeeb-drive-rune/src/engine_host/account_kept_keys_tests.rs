//! The kept keys of other accounts in the account source on the real engine: the count is read for the session on
//! screen, none of an earlier session is held, and none kept or not known is no count. Every name is invented.

use super::*;

#[test]
fn the_kept_key_count_is_read_for_the_session_on_screen_only() {
    let server = server();
    let engine = engine_on(&server);
    let mut source = Source::new(engine.clone());
    source.opened(Pane::Account);
    assert_eq!(source.kept_keys(), None, "signed out: nothing is read");
    sign_in(&engine, &server.people[0]);
    assert!(source.pump().changed, "the page that shows reads for the new session");
    settle(&mut source);
    assert_eq!(source.kept_keys(), None, "this fixture keeps no key of another account");
    assert!(!source.kept_keys_failed());
    // A removal when none is kept removes nothing and fails nothing.
    source.remove_kept_keys();
    settle(&mut source);
    assert_eq!(source.kept_keys(), None);
    assert!(!source.kept_keys_failed(), "nothing stayed behind");
    // An answer for the session on screen is held.
    let first = stamp(&engine);
    let counted = |made_for: &Stamp, count| Answer::KeptKeys {
        made_for: Some(made_for.clone()),
        count,
    };
    source.take_in(counted(&first, Some(2)));
    assert_eq!(source.kept_keys(), Some(2));
    // A removal that left a key says so, also when the count after it is not known.
    source.take_in(Answer::KeptKeysRemoved {
        sent_for: first.0,
        made_for: Some(first.clone()),
        result: Err(()),
    });
    source.take_in(counted(&first, None));
    assert_eq!(source.kept_keys(), Some(2));
    assert!(source.kept_keys_failed());
    // Another account: the answer of the earlier session is not held.
    engine.sign_out_keeping_local_data().expect("signs out");
    sign_in(&engine, &server.people[1]);
    assert_eq!(source.kept_keys(), None, "the answer of the earlier session is dropped");
    assert!(source.pump().changed);
    settle(&mut source);
    source.take_in(counted(&first, Some(2)));
    assert_eq!(source.kept_keys(), None, "nor one that comes in late");
    source.take_in(counted(&stamp(&engine), Some(1)));
    assert_eq!(source.kept_keys(), Some(1), "the session on screen has its own");
    assert!(!source.kept_keys_failed());
}
