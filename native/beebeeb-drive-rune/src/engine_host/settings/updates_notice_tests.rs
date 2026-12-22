//! M11: the offer outside Settings, on the updater's own test doubles and a signed-out engine: the b, the sign-in
//! window, its button; nothing when up to date, after a failed check, or once the offer is gone.

use super::*;
use crate::State;
use crate::shell::host::Shell;
use crate::shell::tray::tray_model;
use crate::shell::update_notice::{IN_PLACE, Stage, UpdateNotice};

fn offering(key: &TestKey, installed: &str, offered: &str, engine: &Arc<Engine<MemoryCredentials>>) -> Rig {
    let release = Publish::new(Line::Stable, offered, testkit::artifact_bytes(4096));
    let options = Options {
        presence: presence_of(engine),
        ..Options::default()
    };
    rig_with(key, installed, Channel::Stable, serving(key, &[release]), options)
}

/// The running window, signed out, with the rig's updater behind Settings' source and the app's own poll.
fn signed_out_window(
    part: UpdatesPart,
    engine: &Arc<Engine<MemoryCredentials>>,
) -> rune::Runtime<State> {
    let fixture = Arc::new(crate::shell::actions::FixtureEngine::signed_out());
    let shell = Shell::fixture_on(fixture, crate::shell::platform::current());
    let mut state = crate::shell::state::init_on_engine(shell, engine.clone());
    state.settings.source = Box::new(EngineSettingsSource::for_identity(engine.clone(), &TEST).with_updates(Some(part)));
    let env = rune::Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = rune::Runtime::new(state, crate::view, (958.0, 638.0), env);
    rt.poll = Some(crate::shell::host::poll);
    rt.frame(0.0);
    rt
}

fn element(rt: &rune::Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

/// Polls until `done`, at most 10 s.
fn wait(rt: &mut rune::Runtime<State>, done: impl Fn(&rune::Runtime<State>) -> bool) {
    let began = Instant::now();
    while !done(rt) {
        assert!(began.elapsed() < Duration::from_secs(10), "never happened: {:?}", rt.state.global.update);
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(0.05);
    }
}

/// The button under the update's words on the sign-in window.
fn update_button(rt: &rune::Runtime<State>) -> Option<rune::ElementInfo> {
    let word = rt.state.global.update.as_ref()?.button()?;
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.label.as_deref() == Some(word))
}

/// Signed out: the offer reaches the b, its tooltip and the sign-in window, inside the window; the button is
/// Settings' one press (download, check, hand off).
#[test]
fn signed_out_the_offer_reaches_the_b_and_the_sign_in_window_and_its_button_presses() {
    let engine = engine();
    let rig = offering(&TestKey::generate(), "0.9.1", "0.9.2", &engine);
    let did = rig.did.clone();
    let mut rt = signed_out_window(rig.part, &engine);
    wait(&mut rt, |rt| rt.state.global.update.is_some());
    rt.frame(0.05);
    assert_eq!(
        rt.state.global.update,
        Some(UpdateNotice {
            version: "0.9.2".into(),
            stage: Stage::Available,
            says: None,
        })
    );
    assert_eq!(rt.state.shell.tray_model().label, "Signed out");
    assert!(
        rt.state.shell.tray_model().tooltip.ends_with(": signed out, update available"),
        "{}",
        rt.state.shell.tray_model().tooltip
    );
    let button = update_button(&rt).expect("the sign-in window has the button");
    assert!(button.rect.y + button.rect.h <= 638.0, "inside the window: {:?}", button.rect);
    if !IN_PLACE {
        return;
    }
    assert!(did.lock().unwrap().is_empty(), "a check installs nothing");
    rt.update(|s, _| crate::shell::host::install_update(s));
    wait(&mut rt, |_| did.lock().unwrap().contains(&"launch"));
    assert_eq!(*did.lock().unwrap(), ["stop", "launch"], "one press, one hand-off");
}

/// Up to date, and a check that got no answer: nothing is said anywhere.
#[test]
fn nothing_is_said_when_up_to_date_or_when_the_check_failed() {
    for offline in [false, true] {
        let engine = engine();
        let rig = offering(&TestKey::generate(), "0.9.2", "0.9.2", &engine);
        rig.offline.store(offline, Ordering::SeqCst);
        let seen = rig.seen.clone();
        let mut rt = signed_out_window(rig.part, &engine);
        wait(&mut rt, |_| !seen.lock().unwrap().is_empty());
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(5));
            rt.frame(0.05);
        }
        assert_eq!(rt.state.global.update, None, "offline: {offline}");
        assert!(element(&rt, "au-update").is_none());
        assert!(rt.state.shell.tray_model().tooltip.ends_with(": signed out"));
    }
}

/// The release is withdrawn: the next check takes the words away everywhere.
#[test]
fn a_withdrawn_offer_is_no_longer_said() {
    let engine = engine();
    let key = TestKey::generate();
    let rig = offering(&key, "0.9.1", "0.9.2", &engine);
    let next = rig.next.clone();
    let mut rt = signed_out_window(rig.part, &engine);
    wait(&mut rt, |rt| rt.state.global.update.is_some());
    let installed = Publish::new(Line::Stable, "0.9.1", testkit::artifact_bytes(4096));
    *next.lock().unwrap() = Some(serving(&key, &[installed]));
    rt.update(|s, _| s.settings.source.check_for_updates());
    wait(&mut rt, |rt| rt.state.global.update.is_none());
    rt.frame(0.05);
    assert!(element(&rt, "au-update").is_none());
    assert!(rt.state.shell.tray_model().tooltip.ends_with(": signed out"));
}
