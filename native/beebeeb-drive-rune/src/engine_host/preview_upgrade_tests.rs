//! The upgrade job with a fake engine and a fake decoder.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::*;

/// A one-pixel PNG, decoded by the engine into an [`Upright`].
fn tiny() -> Upright {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[200u8; 16]).unwrap();
    }
    encode::decode(&bytes).unwrap()
}

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.changed.wait(open).unwrap();
        }
    }
    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

struct Fake {
    session: AtomicU64,
    downloads: AtomicUsize,
    copies: AtomicUsize,
    has_copy: AtomicBool,
    remakes: Mutex<Vec<(String, i64, u32)>>,
    /// When set, a download waits at this gate after its progress.
    hold: Mutex<Option<Arc<Gate>>>,
}

impl Fake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            session: AtomicU64::new(1),
            downloads: AtomicUsize::new(0),
            copies: AtomicUsize::new(0),
            has_copy: AtomicBool::new(true),
            remakes: Mutex::new(Vec::new()),
            hold: Mutex::new(None),
        })
    }
}

impl UpgradeEngine for Fake {
    fn session(&self) -> SessionGeneration {
        SessionGeneration::for_test(self.session.load(Ordering::SeqCst))
    }
    fn signed_in(&self) -> bool {
        true
    }
    fn facts(&self, _session: SessionGeneration, file_id: &str) -> Option<OriginalFacts> {
        let bytes = if file_id == "big" { ORIGINAL_MAX + 1 } else { 10 };
        Some(OriginalFacts {
            name: "a.jpg".into(),
            version: 3,
            bytes,
        })
    }
    fn local_copy(&self, _s: SessionGeneration, _id: &str, _max: u64) -> Option<Zeroizing<Vec<u8>>> {
        self.copies.fetch_add(1, Ordering::SeqCst);
        self.has_copy
            .load(Ordering::SeqCst)
            .then(|| Zeroizing::new(vec![1, 2, 3]))
    }
    fn download(
        &self,
        _id: &str,
        _max: u64,
        progress: &(dyn Fn(u64, u64) + Send + Sync + 'static),
        _cancel: &AtomicBool,
    ) -> Result<Zeroizing<Vec<u8>>, UpgradeFailed> {
        self.downloads.fetch_add(1, Ordering::SeqCst);
        progress(5, 10);
        let gate = self.hold.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        progress(10, 10);
        Ok(Zeroizing::new(vec![1, 2, 3]))
    }
    fn remake(
        &self,
        _s: SessionGeneration,
        id: &str,
        version: i64,
        _u: &Upright,
        px: u32,
    ) -> Result<(), UpgradeFailed> {
        self.remakes.lock().unwrap().push((id.to_string(), version, px));
        Ok(())
    }
    fn wake(&self) {}
}

struct FakeDecoder;

impl UpgradeDecoder for FakeDecoder {
    fn decode(&self, bytes: &[u8], _name: &str, _px: u32) -> Option<Upright> {
        (bytes == [1, 2, 3]).then(tiny)
    }
}

fn setting() -> PreviewSetting {
    PreviewSetting {
        px: 3840,
        ..PreviewSetting::default()
    }
}

fn upgrader(fake: &Arc<Fake>) -> Upgrader<Fake, FakeDecoder> {
    Upgrader::new(fake.clone(), Arc::new(FakeDecoder))
}

fn until(up: &Upgrader<Fake, FakeDecoder>, id: &str, want: impl Fn(UpgradeState) -> bool) -> UpgradeState {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let state = up.state(id);
        if want(state) || Instant::now() > end {
            return state;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_stub_starts_nothing_and_says_idle() {
    let stub = NoUpgrades;
    assert!(!stub.start("an-id", PreviewSetting::default(), UpgradeFrom::Download));
    assert_eq!(stub.state("an-id"), UpgradeState::Idle);
}

#[test]
fn a_local_copy_makes_no_download() {
    let fake = Fake::new();
    let up = upgrader(&fake);
    assert!(up.start("one", setting(), UpgradeFrom::LocalCopy));
    assert_eq!(until(&up, "one", |s| s == UpgradeState::Done), UpgradeState::Done);
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 0);
    assert_eq!(*fake.remakes.lock().unwrap(), vec![("one".to_string(), 3, 3840)]);
}

#[test]
fn a_download_reports_progress_then_done() {
    let fake = Fake::new();
    let gate = Arc::new(Gate::default());
    *fake.hold.lock().unwrap() = Some(gate.clone());
    let up = upgrader(&fake);
    assert!(up.start("one", setting(), UpgradeFrom::Download));
    let running = until(&up, "one", |s| s == UpgradeState::Running { done: 5, total: 10 });
    assert_eq!(running, UpgradeState::Running { done: 5, total: 10 });
    gate.open();
    assert_eq!(until(&up, "one", |s| s == UpgradeState::Done), UpgradeState::Done);
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(fake.remakes.lock().unwrap().len(), 1);
}

#[test]
fn a_copy_that_is_gone_falls_back_to_the_download() {
    let fake = Fake::new();
    fake.has_copy.store(false, Ordering::SeqCst);
    let up = upgrader(&fake);
    up.start("one", setting(), UpgradeFrom::LocalCopy);
    assert_eq!(until(&up, "one", |s| s == UpgradeState::Done), UpgradeState::Done);
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_lock_mid_run_ends_it_with_nothing_uploaded() {
    let fake = Fake::new();
    let gate = Arc::new(Gate::default());
    *fake.hold.lock().unwrap() = Some(gate.clone());
    let up = upgrader(&fake);
    up.start("one", setting(), UpgradeFrom::Download);
    until(&up, "one", |s| matches!(s, UpgradeState::Running { done: 5, .. }));
    // The vault locks: the session turns.
    fake.session.store(2, Ordering::SeqCst);
    assert_eq!(up.state("one"), UpgradeState::Idle);
    gate.open();
    std::thread::sleep(Duration::from_millis(300));
    assert!(fake.remakes.lock().unwrap().is_empty());
    assert_eq!(up.state("one"), UpgradeState::Idle);
}

#[test]
fn stop_all_wipes_the_running_one_and_the_line() {
    let fake = Fake::new();
    let gate = Arc::new(Gate::default());
    *fake.hold.lock().unwrap() = Some(gate.clone());
    let up = upgrader(&fake);
    up.start("one", setting(), UpgradeFrom::Download);
    until(&up, "one", |s| matches!(s, UpgradeState::Running { done: 5, .. }));
    up.start("two", setting(), UpgradeFrom::LocalCopy);
    up.stop_all();
    gate.open();
    std::thread::sleep(Duration::from_millis(300));
    assert!(fake.remakes.lock().unwrap().is_empty());
    assert_eq!(up.state("one"), UpgradeState::Idle);
    assert_eq!(up.state("two"), UpgradeState::Idle);
}

#[test]
fn a_fourth_waiting_start_drops_the_oldest() {
    let fake = Fake::new();
    let gate = Arc::new(Gate::default());
    *fake.hold.lock().unwrap() = Some(gate.clone());
    let up = upgrader(&fake);
    up.start("run", setting(), UpgradeFrom::Download);
    until(&up, "run", |s| matches!(s, UpgradeState::Running { done: 5, .. }));
    for id in ["w1", "w2", "w3", "w4"] {
        assert!(up.start(id, setting(), UpgradeFrom::LocalCopy));
    }
    gate.open();
    assert_eq!(until(&up, "w4", |s| s == UpgradeState::Done), UpgradeState::Done);
    assert_eq!(until(&up, "w2", |s| s == UpgradeState::Done), UpgradeState::Done);
    assert_eq!(until(&up, "w3", |s| s == UpgradeState::Done), UpgradeState::Done);
    assert_eq!(up.state("w1"), UpgradeState::Idle);
    let made: Vec<String> = fake.remakes.lock().unwrap().iter().map(|r| r.0.clone()).collect();
    assert_eq!(made, vec!["run", "w2", "w3", "w4"]);
}

#[test]
fn an_original_over_the_limit_is_refused_without_a_download() {
    let fake = Fake::new();
    let up = upgrader(&fake);
    up.start("big", setting(), UpgradeFrom::Download);
    assert_eq!(
        until(&up, "big", |s| s != UpgradeState::Idle
            && !matches!(s, UpgradeState::Running { .. })),
        UpgradeState::Failed(UpgradeFailed::TooLarge)
    );
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 0);
}
