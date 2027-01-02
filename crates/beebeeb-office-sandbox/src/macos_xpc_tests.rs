//! The app's side of a helper that is an XPC service, held with a fake service: one document at a time, checked
//! before any grant, ended by the app. And, with the system's own objects, what a grant carries.

use std::sync::atomic::AtomicUsize;

use super::super::{service, ChildInner, SectionInner};
use super::*;
use crate::Access;

/// One grant given to a fake service.
type Grant = (u64, u64, bool, usize, usize);

/// What a fake service does and what was done to it.
#[derive(Debug)]
struct Script {
    answer: Option<(Status, c_int)>,
    facts: ServiceFacts,
    /// How long after the kill its process is gone.
    dies_after: Duration,
    memory_bytes: AtomicU64,
    kills: AtomicUsize,
    killed_at: Mutex<Option<Instant>>,
    /// Gone without the app's kill (its own memory watch, a crash).
    ended_itself: AtomicBool,
    grants: Mutex<Vec<Grant>>,
    /// How long the system takes to start the service and the service to answer (dm-84): past the app's bound, no
    /// answer comes in time.
    answer_after: Duration,
    /// The bound the app gave the start.
    bound: Mutex<Option<Duration>>,
    /// What the first look at the process says, when it differs from `facts` (a kernel that lags the self-report).
    first_facts: Mutex<Option<ServiceFacts>>,
    /// How many times the facts were read.
    looks: AtomicUsize,
}

#[derive(Debug)]
struct Fake(Arc<Script>);

impl Link for Fake {
    fn start(&self, stdin: &OwnedFd, stdout: &OwnedFd, memory_bytes: u64, bound: Duration) -> Option<(Status, c_int)> {
        assert!(stdin.as_raw_fd() > 2 && stdout.as_raw_fd() > 2);
        self.0.memory_bytes.store(memory_bytes, Ordering::SeqCst);
        *lock(&self.0.bound) = Some(bound);
        if self.0.answer_after > bound {
            return None;
        }
        self.0.answer
    }

    fn facts(&self, _pid: c_int, status: Option<Status>) -> ServiceFacts {
        self.0.looks.fetch_add(1, Ordering::SeqCst);
        let facts = lock(&self.0.first_facts).take().unwrap_or(self.0.facts);
        ServiceFacts {
            facts: Facts { status, ..facts.facts },
            ..facts
        }
    }

    fn grant(&self, wire: u64, len: u64, writable: bool, region: *mut u8, span: usize) -> Result<(), i32> {
        lock(&self.0.grants).push((wire, len, writable, region as usize, span));
        Ok(())
    }

    fn kill(&self) {
        self.0.kills.fetch_add(1, Ordering::SeqCst);
        lock(&self.0.killed_at).get_or_insert_with(Instant::now);
    }

    fn ended_within(&self, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        loop {
            let gone = self.0.ended_itself.load(Ordering::SeqCst)
                || lock(&self.0.killed_at).is_some_and(|at| at.elapsed() >= self.0.dies_after);
            if gone || Instant::now() >= deadline {
                return gone;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn app_sandbox() -> Status {
    Status {
        state: STATE_APP_SANDBOX,
        profile_version: PROFILE_VERSION,
    }
}

/// The facts of a service in an App Sandbox with the one entitlement, as measured.
fn vouched() -> ServiceFacts {
    let asked = APP_SANDBOX_DENIES.len() + HOME_CHECKS.len();
    ServiceFacts {
        facts: Facts {
            status: Some(app_sandbox()),
            sandboxed: true,
            denied: APP_SANDBOX_DENIES.len(),
            allowed: MUST_BE_ALLOWED.len(),
        },
        app_denied: asked,
        app_asked: asked,
        first_allowed: None,
        signature_valid: true,
        entitlements: Some((1, true)),
    }
}

fn script(facts: ServiceFacts) -> Arc<Script> {
    Arc::new(Script {
        answer: Some((app_sandbox(), 4242)),
        facts,
        dies_after: Duration::ZERO,
        memory_bytes: AtomicU64::new(0),
        kills: AtomicUsize::new(0),
        killed_at: Mutex::new(None),
        ended_itself: AtomicBool::new(false),
        grants: Mutex::new(Vec::new()),
        answer_after: Duration::ZERO,
        bound: Mutex::new(None),
        first_facts: Mutex::new(None),
        looks: AtomicUsize::new(0),
    })
}

/// The service start's waits, with a short reap and recheck so no test waits seconds for them.
const QUICK: Bounds = Bounds {
    handshake: SERVICE_HANDSHAKE_BOUND,
    reap: Duration::from_millis(40),
    recheck: Duration::from_millis(5),
};

/// A service slot of the test's own, so no test waits for another's.
fn slot() -> &'static Slot {
    Box::leak(Box::new(Slot::new()))
}

fn started(script: &Arc<Script>, slot: &'static Slot) -> Result<(ServiceChild, Pipes), SandboxError> {
    let guard = slot.take(Duration::ZERO).expect("the service is free");
    start_service(
        Box::new(Fake(Arc::clone(script))),
        guard,
        Limits { memory_bytes: 3 << 20 },
        QUICK,
    )
}

/// (c) One document per process: while one helper runs a second start waits and is then turned away; once the
/// first is closed, and its process is gone, the second gets the service.
#[test]
fn a_second_document_waits_until_the_first_is_closed_and_its_process_is_gone() {
    let slot = slot();
    let first = Arc::new(Script {
        dies_after: Duration::from_millis(60),
        ..Arc::into_inner(script(vouched())).unwrap()
    });
    let (child, _pipes) = started(&first, slot).unwrap();
    assert_eq!(child.id(), 4242);
    assert_eq!(
        first.memory_bytes.load(Ordering::SeqCst),
        3 << 20,
        "its memory limit went with the pipes"
    );

    let waited = Instant::now();
    assert!(
        slot.take(Duration::from_millis(40)).is_none(),
        "turned away while the first runs"
    );
    assert!(waited.elapsed() >= Duration::from_millis(40), "after waiting for it");
    assert_eq!(
        first.kills.load(Ordering::SeqCst),
        0,
        "the first document was left alone"
    );

    let closer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        drop(child);
    });
    let second = slot
        .take(Duration::from_secs(5))
        .expect("free once the first is closed");
    // Its close waited a short while only (`QUICK`): the next start waits for the process itself before it connects.
    assert!(slot.wait_for_previous(Duration::from_secs(5)));
    let killed_at = lock(&first.killed_at).expect("closing the document ended its process");
    assert!(
        killed_at.elapsed() >= first.dies_after,
        "the service was free only after the first process was gone"
    );
    assert_eq!(first.kills.load(Ordering::SeqCst), 1);
    closer.join().unwrap();
    drop(second);
    assert!(
        slot.take(Duration::ZERO).is_some(),
        "the instrument can fail: a free service is taken at once"
    );
}

/// (d) One row per fact: a service the kernel or its signature does not vouch for is ended, the caller gets no
/// pipes, and the service is free for the next start. The full set is accepted.
#[test]
fn a_service_that_is_not_vouched_for_is_ended_before_any_grant() {
    let full = vouched();
    assert_eq!(judge_service(&full), Ok(()));
    let with = |state, profile_version| ServiceFacts {
        facts: Facts {
            status: Some(Status { state, profile_version }),
            ..full.facts
        },
        ..full
    };
    let rows: [(ServiceFacts, &str); 13] = [
        (
            with(STATE_REFUSED, PROFILE_VERSION),
            "the service reports no sandbox of its own",
        ),
        (with(9, PROFILE_VERSION), "an unknown handshake"),
        (
            with(STATE_APP_SANDBOX, PROFILE_VERSION + 1),
            "another profile than this app's",
        ),
        (
            ServiceFacts {
                facts: Facts {
                    sandboxed: false,
                    ..full.facts
                },
                ..full
            },
            "the kernel reports no sandbox",
        ),
        (
            ServiceFacts {
                signature_valid: false,
                ..full
            },
            "the service's code is not what its signature covers",
        ),
        (
            ServiceFacts {
                entitlements: None,
                ..full
            },
            "the service's signature carries other entitlements than the App Sandbox alone",
        ),
        (
            // The sandbox and one more (a network entitlement, say).
            ServiceFacts {
                entitlements: Some((2, true)),
                ..full
            },
            "the service's signature carries other entitlements than the App Sandbox alone",
        ),
        (
            // One entitlement that is not the sandbox.
            ServiceFacts {
                entitlements: Some((1, false)),
                ..full
            },
            "the service's signature carries other entitlements than the App Sandbox alone",
        ),
        (
            ServiceFacts {
                facts: Facts {
                    allowed: 0,
                    ..full.facts
                },
                ..full
            },
            "the kernel's answers are not a confined helper's",
        ),
        (
            ServiceFacts {
                app_denied: full.app_asked - 1,
                ..full
            },
            "the kernel allows what the App Sandbox denies",
        ),
        (
            // The user's home could not be named, so nothing was asked about it.
            ServiceFacts {
                app_denied: 0,
                app_asked: 0,
                ..full
            },
            "the kernel allows what the App Sandbox denies",
        ),
        (
            // It says the deny-default profile took, and the kernel denies only what an App Sandbox denies.
            with(STATE_CONFINED, PROFILE_VERSION),
            "the kernel allows what the profile denies",
        ),
        (
            ServiceFacts {
                facts: Facts {
                    status: None,
                    ..full.facts
                },
                ..full
            },
            "no handshake",
        ),
    ];
    let mut refused = 0;
    for (facts, why) in rows {
        assert_eq!(judge_service(&facts), Err(SandboxError::NotConfined(why)));
        let slot = slot();
        let script = Arc::new(Script {
            // The handshake of the row; the last row is a service that never answered.
            answer: facts.facts.status.map(|status| (status, 4242)),
            ..Arc::into_inner(script(facts)).unwrap()
        });
        assert_eq!(started(&script, slot).err(), Some(SandboxError::NotConfined(why)));
        assert_eq!(script.kills.load(Ordering::SeqCst), 1, "{why}: ended");
        assert!(lock(&script.grants).is_empty());
        assert!(slot.take(Duration::ZERO).is_some(), "{why}: the service is free again");
        refused += 1;
    }
    assert_eq!(refused, 13, "the instrument ran every row");

    // A service under the deny-default profile is held to that profile's whole list, and accepted with it.
    let profiled = ServiceFacts {
        facts: Facts {
            status: Some(Status {
                state: STATE_CONFINED,
                profile_version: PROFILE_VERSION,
            }),
            denied: MUST_BE_DENIED.len(),
            ..full.facts
        },
        ..full
    };
    assert_eq!(judge_service(&profiled), Ok(()));
}

/// (e) The app cannot read a service's memory, so what it has is its kill: the caller's own timer ends a service
/// that does not answer, and that end is told apart from one the service came to by itself (its own memory watch).
#[test]
fn the_callers_deadline_ends_a_service_and_its_own_end_is_told_apart() {
    let hung = script(vouched());
    let (child, _pipes) = started(&hung, slot()).unwrap();
    let child = ChildInner::Service(child);
    assert_eq!(
        child.wait(Duration::from_millis(20)),
        Ok(None),
        "it runs until it is ended"
    );
    child.kill().unwrap();
    let status = child
        .wait(Duration::from_secs(5))
        .unwrap()
        .expect("gone after the kill");
    assert!(status.was_killed());
    assert_eq!(hung.kills.load(Ordering::SeqCst), 1);
    assert!(
        !child.killed_for_memory(),
        "the app's memory watch does not exist for a service"
    );
    assert_eq!(
        child.handle_count(),
        Err(SandboxError::Os {
            step: "handle count",
            code: 1
        })
    );
    drop(child);
    assert_eq!(
        hung.kills.load(Ordering::SeqCst),
        1,
        "a helper that is gone is not ended twice"
    );

    let over = script(vouched());
    let (child, _pipes) = started(&over, slot()).unwrap();
    over.ended_itself.store(true, Ordering::SeqCst);
    let status = child.wait(Duration::from_secs(5)).unwrap().expect("gone by itself");
    assert!(!status.was_killed());
    assert_eq!(
        status.code(),
        UNKNOWN_EXIT_CODE,
        "the system does not report how a service ended"
    );
    assert_eq!(over.kills.load(Ordering::SeqCst), 0);
}

/// A read grant to a service carries the view that can never be written; a read-write one the section's own.
#[test]
fn a_read_grant_to_a_service_carries_the_sealed_view() {
    let script = script(vouched());
    let (child, _pipes) = started(&script, slot()).unwrap();
    let len = 3 * 16384 + 5;
    let section = SectionInner::new(len).unwrap();
    let read = child.grant(&section, Access::Read).unwrap();
    let write = child.grant(&section, Access::ReadWrite).unwrap();
    assert_eq!((read.wire, read.len, write.wire), (1, len as u64, 2));
    let grants = lock(&script.grants).clone();
    let sealed = section.sealed_view().unwrap() as usize;
    assert_eq!(
        grants,
        [
            (1, len as u64, false, sealed, span(len)),
            (2, len as u64, true, section.view as usize, span(len))
        ]
    );
    assert_ne!(sealed, section.view as usize);
}

fn reprotect(view: *mut u8, len: usize) -> i32 {
    // SAFETY: a mapping of the calling test, for its length; the call changes no memory.
    if unsafe { mprotect(view.cast(), len, sys::PROT_READ | sys::PROT_WRITE) } == 0 {
        0
    } else {
        errno()
    }
}

/// The seal, with the system's own objects: the sealed view shows what the app writes, the kernel refuses to make
/// it writable (system code 13), and so does a mapping of the shared-memory object made from it, which is what a
/// service maps. The control: the object made from the section's own view maps writable.
#[test]
fn the_sealed_view_and_what_a_service_maps_of_it_cannot_be_made_writable() {
    let len = 2 * 16384 + 9;
    let mut section = SectionInner::new(len).unwrap();
    section.as_mut_slice().fill(0xA5);
    let sealed = section.sealed_view().unwrap();
    // SAFETY: the sealed view is mapped readable for the section's whole pages.
    assert_eq!(unsafe { *sealed.add(len - 1) }, 0xA5, "the same memory, not a copy");
    assert_eq!(reprotect(sealed, span(len)), 13);

    let map = |region: *mut u8| {
        let memory = shared_object(region, span(len));
        let mut view: *mut c_void = null_mut();
        // SAFETY: a shared-memory object; `view` is a valid place for the address. Released once.
        let mapped = unsafe { xpc_shmem_map(memory, &raw mut view) };
        // SAFETY: the reference `shared_object` returned.
        unsafe { xpc_release(memory) };
        assert_eq!(mapped, span(len));
        view.cast::<u8>()
    };
    let through_sealed = map(sealed);
    // SAFETY: mapped readable for `span(len)` bytes just above.
    assert_eq!(unsafe { *through_sealed.add(len - 1) }, 0xA5);
    assert_eq!(
        reprotect(through_sealed, span(len)),
        13,
        "what a service maps of a read grant"
    );
    let through_own = map(section.view);
    assert_eq!(
        reprotect(through_own, span(len)),
        0,
        "the instrument can fail: a read-write grant maps writable"
    );
    // SAFETY: mapped read-write just above; the section's own view shows the write.
    unsafe { *through_own = 0x5A };
    assert_eq!(section.as_slice()[0], 0x5A);
    // SAFETY: the two views mapped above, unmapped once.
    unsafe {
        sys::munmap(through_sealed.cast(), span(len));
        sys::munmap(through_own.cast(), span(len));
    }
}

/// The service's side of a grant, with the system's own objects: it maps once, a read-write mapping of a read grant
/// is refused with code 1, a length past the grant's with code 22, and what is mapped counts for its memory watch
/// until it is unmapped.
#[test]
fn a_service_maps_a_grant_once_and_never_writable_when_it_was_sent_read_only() {
    let len = 16384 + 100;
    let mut section = SectionInner::new(len).unwrap();
    section.as_mut_slice().fill(7);
    let sealed = section.sealed_view().unwrap();
    let wait = Duration::from_millis(40);
    let wire = 0xD82_0000u64;
    let refused = |code| Some(SandboxError::Os { step: "map", code });

    service::arrive(wire, false, shared_object(sealed, span(len)));
    let before = service::mapped_bytes();
    let mapped = service::map_for_test(wire, len, Access::Read, wait).unwrap();
    assert_eq!(mapped.as_slice().iter().filter(|&&byte| byte == 7).count(), len);
    assert_eq!(service::mapped_bytes() - before, span(len) as u64);
    assert_eq!(
        service::map_for_test(wire, len, Access::Read, wait).err(),
        refused(2),
        "a grant maps once"
    );
    drop(mapped);
    assert_eq!(service::mapped_bytes(), before);

    service::arrive(wire + 1, false, shared_object(sealed, span(len)));
    assert_eq!(
        service::map_for_test(wire + 1, len, Access::ReadWrite, wait).err(),
        refused(1)
    );
    assert_eq!(
        service::map_for_test(wire + 1, len, Access::Read, wait).err(),
        refused(2),
        "used up by the refusal"
    );

    service::arrive(wire + 2, true, shared_object(section.view, span(len)));
    assert_eq!(
        service::map_for_test(wire + 2, span(len) + 1, Access::Read, wait).err(),
        refused(22)
    );

    service::arrive(wire + 3, true, shared_object(section.view, span(len)));
    let mut writable = service::map_for_test(wire + 3, len, Access::ReadWrite, wait).unwrap();
    writable.as_mut_slice().expect("a read-write grant")[len - 1] = 9;
    drop(writable);
    assert_eq!(
        section.as_slice()[len - 1],
        9,
        "the helper's write is in the app's section"
    );

    // A read-write grant mapped for reading only gives no writable bytes and cannot be made writable by asking.
    service::arrive(wire + 4, true, shared_object(section.view, span(len)));
    let mut read_only = service::map_for_test(wire + 4, len, Access::Read, wait).unwrap();
    assert!(read_only.as_mut_slice().is_none());
    assert_eq!(service::mapped_bytes(), before + span(len) as u64);
    drop(read_only);
}

/// The reader of a signature reads real values: this test binary runs, its code is what its signature covers, and
/// it does not carry the App Sandbox entitlement. With a handshake that claims an App Sandbox it is refused.
#[test]
fn the_signature_and_the_kernel_are_read_for_a_process_that_is_no_confined_service() {
    // SAFETY: takes no pointer.
    let me = unsafe { sys::getpid() };
    let own = signature(me).expect("the system names the code of a running process");
    // The linker signs a program for Apple silicon by itself. One for Intel has no signature until somebody signs it.
    #[cfg(target_arch = "aarch64")]
    assert!(own.valid);
    assert_ne!(own.entitlements, Some((1, true)));
    assert!(
        signature(1_000_000).is_none(),
        "a process that does not exist has no code"
    );

    let facts = read_service_facts(me, Some(app_sandbox()));
    assert_eq!(facts.app_asked, APP_SANDBOX_DENIES.len() + HOME_CHECKS.len());
    assert_eq!(facts.app_denied, 0, "nothing is denied to a process without a sandbox");
    assert_eq!(
        judge_service(&facts),
        Err(SandboxError::NotConfined("the kernel reports no sandbox"))
    );
    let home = home().expect("the user database names a home");
    assert!(home.starts_with(b"/") && std::path::Path::new(std::ffi::OsStr::from_bytes(&home)).is_dir());
}

/// The two lists are the deny-default profile's list, split by what an App Sandbox denies: nothing of it is left
/// out, so the difference between the two confinements is exactly [`APP_SANDBOX_ALLOWS`].
#[test]
fn the_app_sandbox_lists_split_the_profiles_list() {
    let text = |checks: &[Check]| checks.iter().map(|check| format!("{check:?}")).collect::<Vec<_>>();
    let (denies, allows, all) = (text(APP_SANDBOX_DENIES), text(APP_SANDBOX_ALLOWS), text(MUST_BE_DENIED));
    assert_eq!((denies.len(), allows.len(), all.len()), (13, 9, 22));
    assert!(all.iter().all(|check| denies.contains(check) != allows.contains(check)));
    for kept in ["network-outbound", "network-inbound", "network-bind", "\"/Users\""] {
        assert!(denies.iter().any(|check| check.contains(kept)), "{kept}");
    }
}

/// Only the executable of an XPC service's bundle names a service; every other path is a helper the app starts.
#[test]
fn only_a_path_inside_a_service_bundle_names_a_service() {
    let name = |path: &str| service_name(Path::new(path)).map(|name| name.into_string().unwrap());
    assert_eq!(
        name(
            "/Applications/Beebeeb.app/Contents/XPCServices/io.beebeeb.app.office-render.xpc/Contents/MacOS/beebeeb-office-render"
        ),
        Some("io.beebeeb.app.office-render".into())
    );
    assert_eq!(
        name("/Applications/Beebeeb.app/Contents/MacOS/beebeeb-office-render"),
        None
    );
    assert_eq!(name("/x/a.xpc/Contents/Resources/helper"), None);
    assert_eq!(name("/x/a.xpc/MacOS/helper"), None);
    assert_eq!(name("/x/.xpc/Contents/MacOS/helper"), None);
    assert_eq!(name("/x/a.app/Contents/MacOS/helper"), None);
    assert_eq!(name("helper"), None);
    assert!(!own_service(), "a test binary is no service");
    assert!(!app_is_sandboxed(), "the tests run outside a sandbox");
}

/// A helper in a mode has an argument, and a service takes none: refused before anything is connected.
#[test]
fn a_mode_with_an_argument_has_no_service_start() {
    let refused = spawn_service(
        c"io.beebeeb.test.none",
        Limits::default(),
        Mode::Image,
        crate::launch_lock(),
    );
    assert!(matches!(refused, Err(SandboxError::NotConfined(_))));
}

/// The app's log line names the confinement and what was checked, and a refusal says why; never a path.
#[test]
fn the_confinement_line_names_the_confinement_and_the_checks() {
    let accepted = confinement_line(4242, &vouched(), Ok(()));
    assert!(accepted.starts_with("office helper: XPC service pid 4242 accepted, confined by the App Sandbox alone"));
    assert!(accepted.contains("entitlements: 1 (app-sandbox: true)"), "{accepted}");
    let why = SandboxError::NotConfined("the kernel reports no sandbox");
    let refused = confinement_line(7, &vouched(), Err(why));
    assert!(
        refused.contains("pid 7 refused") && refused.contains("no sandbox"),
        "{refused}"
    );
    assert!(
        !refused.contains("/Users") && !refused.contains(".xpc"),
        "no path in the line"
    );
}

/// Dm-84 (RC15): the first start was refused exactly 10 s after the service was asked, the app's old bound. A system
/// that takes 12 s to start the service (a cold launch, launchd holding back a restart) now gets its answer in, and
/// the answer is checked as before; under the old bound the same start is refused for want of a handshake.
#[test]
fn a_slow_cold_start_of_twelve_seconds_is_accepted_and_still_checked() {
    let slow = Arc::new(Script {
        answer_after: Duration::from_secs(12),
        ..Arc::into_inner(script(vouched())).unwrap()
    });
    let (child, _pipes) = started(&slow, slot()).expect("a 12 s start is in time");
    assert_eq!(child.id(), 4242);
    assert_eq!(*lock(&slow.bound), Some(SERVICE_HANDSHAKE_BOUND));
    assert!(
        slow.looks.load(Ordering::SeqCst) >= 1,
        "the kernel and the signature were read"
    );
    drop(child);

    let old = Arc::new(Script {
        answer_after: Duration::from_secs(12),
        ..Arc::into_inner(script(vouched())).unwrap()
    });
    let guard = slot().take(Duration::ZERO).unwrap();
    let rc15 = Bounds {
        handshake: Duration::from_secs(10),
        ..QUICK
    };
    let refused = start_service(
        Box::new(Fake(Arc::clone(&old))),
        guard,
        Limits { memory_bytes: 3 << 20 },
        rc15,
    );
    assert_eq!(
        refused.err(),
        Some(SandboxError::NotConfined("no handshake")),
        "RC15's 10 s"
    );
    assert_eq!(old.kills.load(Ordering::SeqCst), 1, "a start with no answer is ended");
}

/// Dm-84: the second document while the first one's process is still exiting. The close waits its own short while;
/// the next start then waits for that process before it connects, so its connection reaches a new process.
#[test]
fn a_second_document_while_the_first_process_still_exits_waits_for_it_then_connects() {
    let slot = slot();
    let first = Arc::new(Script {
        dies_after: Duration::from_millis(300),
        ..Arc::into_inner(script(vouched())).unwrap()
    });
    let (child, _pipes) = started(&first, slot).unwrap();
    let closed = Instant::now();
    drop(child);
    assert!(
        closed.elapsed() < Duration::from_millis(250),
        "the close itself did not wait for the whole exit"
    );
    let guard = slot
        .take(Duration::ZERO)
        .expect("the slot is free once the document is closed");
    assert!(
        slot.wait_for_previous(Duration::from_secs(5)),
        "the first process ended"
    );
    let killed_at = lock(&first.killed_at).expect("closing ended the first process");
    assert!(
        killed_at.elapsed() >= first.dies_after,
        "the new connection comes only after the first process is gone"
    );
    let second = script(vouched());
    let started_second = start_service(
        Box::new(Fake(Arc::clone(&second))),
        guard,
        Limits { memory_bytes: 3 << 20 },
        QUICK,
    );
    assert!(started_second.is_ok(), "then it connects");
    assert!(slot.wait_for_previous(Duration::ZERO), "nothing is left to wait for");
}

/// Dm-84: a service that says it is confined while the kernel does not yet show it is looked at once more, with
/// every check; the second look accepts it. One that stays unconfined is refused after the second look.
#[test]
fn a_kernel_that_lags_the_self_report_is_asked_once_more_with_every_check() {
    let lagging = script(vouched());
    *lock(&lagging.first_facts) = Some(ServiceFacts {
        facts: Facts {
            sandboxed: false,
            ..vouched().facts
        },
        ..vouched()
    });
    assert!(started(&lagging, slot()).is_ok());
    assert_eq!(lagging.looks.load(Ordering::SeqCst), 2);

    let unconfined = script(ServiceFacts {
        facts: Facts {
            sandboxed: false,
            ..vouched().facts
        },
        ..vouched()
    });
    assert_eq!(
        started(&unconfined, slot()).err(),
        Some(SandboxError::NotConfined("the kernel reports no sandbox"))
    );
    assert_eq!(
        unconfined.looks.load(Ordering::SeqCst),
        2,
        "looked at twice, never skipped"
    );
    assert_eq!(unconfined.kills.load(Ordering::SeqCst), 1);
}

/// Dm-84: the log names the check that failed, and says a confined service in the words it is searched for.
#[test]
fn the_log_names_the_failed_check_and_the_confinement() {
    let full = vouched();
    assert_eq!(
        confined_line(&full),
        "office helper: confined (app sandbox, 19/19 checks)"
    );
    let home_library = APP_SANDBOX_DENIES.len() + 1;
    assert_eq!(app_check_name(home_library), "file-read-data ~/Library");
    assert_eq!(app_check_name(0), "file-read-data /Users");
    assert_eq!(app_check_name(10), "network-outbound");
    let leaky = ServiceFacts {
        app_denied: full.app_asked - 1,
        first_allowed: Some(home_library),
        ..full
    };
    let why = judge_service(&leaky).unwrap_err();
    assert_eq!(failed_check(&leaky, why), "app-sandbox file-read-data ~/Library");
    let line = confinement_line(9, &leaky, Err(why));
    assert!(
        line.contains("failed check: app-sandbox file-read-data ~/Library"),
        "{line}"
    );
    assert!(line.contains("18/19 App Sandbox checks denied"), "{line}");
    assert_eq!(
        failed_check(&full, SandboxError::NotConfined("no handshake")),
        "handshake (no answer)"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Dm-153: an open before a picture, and a spare service process ahead of the next open.
// ---------------------------------------------------------------------------------------------------------------

const LIMITS: Limits = Limits { memory_bytes: 3 << 20 };

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn respawn_with(script: &Arc<Script>) -> Respawn {
    let script = Arc::clone(script);
    Respawn {
        make: Arc::new(move || Ok(Box::new(Fake(Arc::clone(&script))) as Box<dyn Link>)),
        limits: LIMITS,
        bounds: QUICK,
    }
}

#[test]
fn an_open_asked_while_a_picture_holds_the_slot_gets_it_within_100_ms() {
    let slot = slot();
    let picture = script(vouched());
    let guard = slot.take_as(true, Duration::ZERO).expect("the service is free");
    let (child, pipes) =
        start_service(Box::new(Fake(Arc::clone(&picture))), guard, LIMITS, QUICK).expect("the picture's start");
    // The picture's host drops its helper when it sees the end.
    let seen = Arc::clone(&picture);
    let host = std::thread::spawn(move || {
        while seen.kills.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(child);
        drop(pipes);
    });
    let asked = Instant::now();
    let got = slot.acquire(false, LIMITS.memory_bytes, SERVICE_WAIT, Duration::ZERO);
    let waited = asked.elapsed();
    assert!(matches!(got, Some(Got::Slot(_))), "the open gets the free slot");
    assert!(waited < Duration::from_millis(100), "took {waited:?}");
    assert!(
        picture.kills.load(Ordering::SeqCst) >= 1,
        "the picture's service was ended"
    );
    assert_eq!(slot.preemptions.load(Ordering::SeqCst), 1);
    host.join().unwrap();
}

#[test]
fn a_picture_never_makes_an_open_wait() {
    let slot = slot();
    let open = Wanting::new(slot);
    // The slot is free, an open waits: the picture stands back, the open's own take is not held up.
    assert!(slot.take_as(true, Duration::from_millis(30)).is_none());
    assert!(slot.take_as(false, Duration::from_millis(30)).is_some());
    drop(open);
    assert!(slot.take_as(true, Duration::from_millis(30)).is_some());
}

#[test]
fn a_spare_is_started_after_an_end_and_the_next_open_finds_it() {
    let slot = slot();
    slot.spares_allowed.store(true, Ordering::SeqCst);
    let first = script(vouched());
    let spare = script(vouched());
    let (mut child, _pipes) = started(&first, slot).expect("start");
    child.respawn = Some(respawn_with(&spare));
    drop(child);
    wait_until("the spare is started and ready", || {
        matches!(*lock(&slot.spare), SpareState::Ready(_))
    });
    assert_eq!(
        spare.memory_bytes.load(Ordering::SeqCst),
        LIMITS.memory_bytes,
        "it was started"
    );
    assert!(spare.looks.load(Ordering::SeqCst) >= 1, "and judged");
    assert_eq!(spare.kills.load(Ordering::SeqCst), 0);
    let asked = Instant::now();
    let got = slot.acquire(false, LIMITS.memory_bytes, SERVICE_WAIT, Duration::ZERO);
    assert!(
        matches!(got, Some(Got::Spare { .. })),
        "the open takes the started, judged process"
    );
    assert!(asked.elapsed() < Duration::from_millis(100));
    assert!(matches!(*lock(&slot.spare), SpareState::Idle));
}

/// Dm-210: a spare is made when the session becomes Ready, before any open: the first open finds it at once.
#[test]
fn prepare_starts_a_spare_before_any_open_and_the_first_open_takes_it_within_50_ms() {
    let slot = slot();
    assert!(!slot.spares_allowed.load(Ordering::SeqCst), "no open yet");
    let spare = script(vouched());
    slot.prepare(respawn_with(&spare));
    wait_until("the spare is ready", || {
        matches!(*lock(&slot.spare), SpareState::Ready(_))
    });
    assert!(spare.looks.load(Ordering::SeqCst) >= 1, "judged");
    let asked = Instant::now();
    let got = slot.acquire(false, LIMITS.memory_bytes, SERVICE_WAIT, Duration::ZERO);
    let waited = asked.elapsed();
    assert!(matches!(got, Some(Got::Spare { .. })), "the first open takes the spare");
    assert!(waited < Duration::from_millis(50), "took {waited:?}");
    assert_eq!(spare.kills.load(Ordering::SeqCst), 0);
}

/// Dm-210: a spare that ended before the open is dropped; the open gets the free slot and starts exactly one process
/// of its own, and does not fail.
#[test]
fn an_open_after_the_spare_was_killed_starts_exactly_one_process_and_does_not_fail() {
    let slot = slot();
    let spare = script(vouched());
    slot.prepare(respawn_with(&spare));
    wait_until("the spare is ready", || {
        matches!(*lock(&slot.spare), SpareState::Ready(_))
    });
    // The process ends by itself (not by the app's kill).
    spare.ended_itself.store(true, Ordering::SeqCst);
    let got = slot.acquire(false, LIMITS.memory_bytes, SERVICE_WAIT, Duration::ZERO);
    let Some(Got::Slot(guard)) = got else {
        panic!("the dead spare must not be handed out");
    };
    assert!(matches!(*lock(&slot.spare), SpareState::Idle));
    // The open's own start: one.
    let own = script(vouched());
    let (child, _pipes) =
        start_service(Box::new(Fake(Arc::clone(&own))), guard, LIMITS, QUICK).expect("the open starts");
    assert_eq!(own.looks.load(Ordering::SeqCst), 1, "exactly one start by the open");
    assert_eq!(
        spare.looks.load(Ordering::SeqCst),
        1,
        "the dead spare was not started again"
    );
    drop(child);
}

#[test]
fn the_spare_is_dropped_on_lock_and_none_starts_after() {
    let slot = slot();
    slot.spares_allowed.store(true, Ordering::SeqCst);
    let first = script(vouched());
    let spare = script(vouched());
    let (mut child, _pipes) = started(&first, slot).expect("start");
    child.respawn = Some(respawn_with(&spare));
    drop(child);
    wait_until("the spare is ready", || {
        matches!(*lock(&slot.spare), SpareState::Ready(_))
    });
    slot.drop_spare();
    assert!(matches!(*lock(&slot.spare), SpareState::Idle));
    assert_eq!(spare.kills.load(Ordering::SeqCst), 1, "its process was ended");
    // The slot is free again, and a document that ends now starts no spare.
    let again = script(vouched());
    let other = script(vouched());
    let (mut child, _pipes) = started(&again, slot).expect("start");
    child.respawn = Some(respawn_with(&other));
    drop(child);
    std::thread::sleep(Duration::from_millis(100));
    assert!(matches!(*lock(&slot.spare), SpareState::Idle));
    assert_eq!(other.memory_bytes.load(Ordering::SeqCst), 0, "no process was started");
}

#[test]
fn the_open_phase_line_names_every_phase_in_ms_and_nothing_else() {
    let cold = open_phases_line(
        Duration::from_millis(12),
        Duration::from_millis(1400),
        Duration::from_millis(30),
        None,
    );
    assert_eq!(
        cold,
        "office open phases: slot_wait_ms=12 service_start_ms=1400 judged_ms=30 spare=false"
    );
    let warm = open_phases_line(
        Duration::from_millis(1),
        Duration::ZERO,
        Duration::ZERO,
        Some(Duration::from_millis(5000)),
    );
    assert!(warm.ends_with("spare=true spare_age_ms=5000"));
    // A real start measures both phases.
    let script = script(vouched());
    let (child, _pipes) = started(&script, slot()).expect("start");
    assert!(child.phases.start <= Duration::from_secs(1));
}

#[test]
fn the_stop_line_names_the_time_reason_pid_and_exit_in_fixed_words() {
    // 2026-12-06T10:20:30Z
    let at = std::time::UNIX_EPOCH + Duration::from_secs(1_796_552_430);
    assert_eq!(
        stop_line("unrequested", 44052, "signal 9", at),
        "2026-12-06T10:20:30Z helper_stopped reason=unrequested pid=44052 exit=signal_9"
    );
    assert_eq!(
        stop_line("app_closed", 7, "exit code 0", std::time::UNIX_EPOCH),
        "1970-01-01T00:00:00Z helper_stopped reason=app_closed pid=7 exit=exit_code_0"
    );
    assert_eq!(exit_kind(9), "signal 9");
    assert_eq!(exit_kind(3 << 8), "exit code 3");
    assert_eq!(exit_kind(0), "unknown");
}
