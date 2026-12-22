//! Small files go up several at once, and a change made on another device lands while they do (drive-parallel-small-uploads).
//! The whole engine, as the app runs it, against the fake account behind a server that answers after 100 ms.
//!
//! 1. 356 files of a few bytes: at least 3 times as fast as one after another. "One after another" is not a second run:
//!    it is the requests the uploads made times the 100 ms each took, which a queue that sends one file at a time can
//!    never beat.
//! 2. A newer version saved on another device just after the upload began is on this PC within 30 s, while files are
//!    still going up.
//!
//! Each scenario in a process of its own (the state folder is set once per process). Everything invented.

mod common;

#[cfg(not(target_os = "macos"))]
mod scenarios {
    use super::common;
    use beebeeb_engine::app::SyncStart;
    use beebeeb_engine::state_db::StateDb;
    use beebeeb_engine::test_api::{Handler, Request};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    pub const REMOTE: &str = "c0940000-0000-4000-8000-000000000001";
    /// What the server takes for every answer.
    pub const ANSWER: Duration = Duration::from_millis(100);

    /// Runs `scenario` in a child process of this test binary.
    pub fn in_own_process(name: &str, scenario: impl FnOnce()) {
        const SCENARIO: &str = "BB_PARALLEL_UPLOADS_SCENARIO";
        if std::env::var(SCENARIO).ok().as_deref() == Some(name) {
            scenario();
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([name, "--exact", "--nocapture", "--test-threads=1"])
            .env(SCENARIO, name)
            .output()
            .expect("the scenario's own process");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        for line in stderr.lines().filter(|line| line.starts_with("measured:")) {
            eprintln!("{line}");
        }
        assert!(
            out.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{name}, in its own process ({}):\n--- stdout\n{stdout}\n--- stderr\n{stderr}",
            out.status,
        );
    }

    /// What the server saw of the uploads: when each request began and ended.
    #[derive(Default)]
    pub struct Seen {
        pub first_init: Option<Instant>,
        pub last_complete: Option<Instant>,
        pub inits: usize,
        pub completes: usize,
        /// Every request of an upload, the reads of its row included, between the first init and the last complete.
        pub requests: usize,
        /// Parts of a file are not answered while this is set.
        pub hold_parts: bool,
        pub parts_held: usize,
    }

    /// Lets go of held parts when a scenario ends, also by a failed check: the server waits for its answers.
    pub struct LetGo(pub Arc<Mutex<Seen>>);
    impl Drop for LetGo {
        fn drop(&mut self) {
            self.0.lock().unwrap_or_else(|p| p.into_inner()).hold_parts = false;
        }
    }

    pub fn start() -> (common::Setup, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let watch = seen.clone();
        let s = common::setup_with(move |inner, _, _| -> Handler {
            Arc::new(move |req: &Request| {
                let upload = req.path.starts_with("/api/v1/uploads/");
                if upload {
                    let mut seen = watch.lock().unwrap();
                    seen.requests += 1;
                    if req.path.ends_with("/init") {
                        seen.inits += 1;
                        seen.first_init.get_or_insert_with(Instant::now);
                    }
                }
                std::thread::sleep(ANSWER);
                if upload && req.path.contains("/chunks/") && watch.lock().unwrap().hold_parts {
                    watch.lock().unwrap().parts_held += 1;
                    while watch.lock().unwrap().hold_parts {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                let reply = inner(req);
                if upload && req.path.ends_with("/complete") && reply.status == 200 {
                    let mut seen = watch.lock().unwrap();
                    seen.completes += 1;
                    seen.last_complete = Some(Instant::now());
                }
                reply
            })
        });
        s.account
            .add_file_with_content(REMOTE, None, "From another device.txt", b"version one");
        s.sign_in();
        s.unlock();
        let folder = s.home.join("Beebeeb Test");
        assert_eq!(s.engine.start_sync(folder.clone()), Ok(SyncStart::Started));
        s.engine.use_sync_root_for_test(folder);
        assert!(common::wait_for_rows(&s.state_db(), 8) >= 8);
        std::thread::sleep(Duration::from_secs(3));
        view(&s);
        (s, seen)
    }

    /// `count` new files of a few bytes, queued while sync is paused so that they are one queue, then sent.
    pub fn queue_small_files(s: &common::Setup, count: usize) {
        s.engine.pause().expect("paused");
        let folder = s.home.join("Beebeeb Test");
        for n in 0..count {
            let name = format!("small {n:03}.txt");
            std::fs::write(folder.join(&name), format!("file {n}")).unwrap();
            s.engine.list_new_file(&name);
        }
        assert!(
            common::wait_until(60, || queued(s) == count),
            "{} of {count} files are queued",
            queued(s)
        );
        s.engine.resume().expect("resumed");
    }

    /// This test's own view of the engine's database, opened once: an open writes, and one while the engine sends can
    /// find the database busy.
    pub fn view(s: &common::Setup) -> &'static StateDb {
        static VIEW: std::sync::OnceLock<StateDb> = std::sync::OnceLock::new();
        VIEW.get_or_init(|| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                match StateDb::open(s.state_db()) {
                    Ok(db) => return db,
                    Err(error) => assert!(Instant::now() < deadline, "the database does not open: {error}"),
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        })
    }

    pub fn queued(s: &common::Setup) -> usize {
        view(s).list_due_operations(i64::MAX).map_or(usize::MAX, |due| due.len())
    }

    /// The version of [`REMOTE`] this PC lists.
    pub fn remote_version(s: &common::Setup) -> i64 {
        view(s)
            .get_file_contract_state(REMOTE)
            .ok()
            .flatten()
            .map_or(0, |contract| contract.current_version)
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn small_files_go_up_together_and_another_devices_change_lands_meanwhile() {
    use scenarios::*;
    use std::time::{Duration, Instant};
    in_own_process("small_files_go_up_together_and_another_devices_change_lands_meanwhile", || {
        const FILES: usize = 356;
        let (s, seen) = start();
        assert_eq!(remote_version(&s), 1);
        queue_small_files(&s, FILES);
        assert!(
            common::wait_until(60, || seen.lock().unwrap().completes >= 5),
            "the uploads did not begin"
        );
        s.account.push_newer_version(REMOTE, b"version two, from the other device").unwrap();
        let pushed = Instant::now();
        let mut landed = None;
        let done = common::wait_until(600, || {
            if landed.is_none() && remote_version(&s) == 2 {
                landed = Some((pushed.elapsed(), seen.lock().unwrap().completes));
            }
            landed.is_some() && seen.lock().unwrap().completes >= FILES && queued(&s) == 0
        });
        let seen = seen.lock().unwrap();
        let took = seen.last_complete.unwrap().duration_since(seen.first_init.unwrap());
        let one_by_one = ANSWER * u32::try_from(seen.requests).unwrap();
        eprintln!(
            "measured: files={} upload_ms={} requests={} one_by_one_ms={} remote_change={landed:?}",
            seen.completes,
            took.as_millis(),
            seen.requests,
            one_by_one.as_millis(),
        );
        assert!(done, "not everything arrived");
        assert_eq!((seen.inits, seen.completes), (FILES, FILES), "each file is sent once");
        assert!(took * 3 <= one_by_one, "{took:?} is not 3 times as fast as {one_by_one:?}");
        let (after, _) = landed.unwrap();
        assert!(after <= Duration::from_secs(30), "the other device's change took {after:?}");
        s.engine.stop();
    });
}

/// One large file that takes hours: the other device's change is here within 30 s, and so is the next one. Then the app
/// stops with the server still silent: within 3 s, and nothing is sent after.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_change_lands_while_one_large_file_goes_up_and_a_stop_ends_it() {
    use scenarios::*;
    use std::time::{Duration, Instant};
    in_own_process("a_change_lands_while_one_large_file_goes_up_and_a_stop_ends_it", || {
        let (s, seen) = start();
        let _let_go = LetGo(seen.clone());
        seen.lock().unwrap().hold_parts = true;
        std::fs::write(s.home.join("Beebeeb Test").join("large.bin"), vec![7u8; 24 * 1024 * 1024]).unwrap();
        s.engine.list_new_file("large.bin");
        assert!(
            common::wait_until(90, || seen.lock().unwrap().parts_held > 0),
            "the large file did not begin"
        );
        for version in 2..4 {
            s.account.push_newer_version(REMOTE, format!("version {version}").as_bytes()).unwrap();
            let pushed = Instant::now();
            assert!(
                common::wait_until(30, || remote_version(&s) == version),
                "version {version} is not here after 30 s"
            );
            eprintln!("measured: beside one large file remote_change_ms={}", pushed.elapsed().as_millis());
        }
        assert_eq!((queued(&s), seen.lock().unwrap().completes), (1, 0), "the large file is still going up");
        let stop = Instant::now();
        s.engine.stop();
        let took = stop.elapsed();
        eprintln!("measured: stop_ms={}", took.as_millis());
        assert!(took <= Duration::from_secs(3), "the stop took {took:?}");
        let requests = seen.lock().unwrap().requests;
        seen.lock().unwrap().hold_parts = false;
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(seen.lock().unwrap().requests, requests, "something was sent after the stop");
    });
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
