//! mac-262/mac-270: the macOS quit end must not run thread-local destructors. The test binary runs itself as a child
//! that sets up thread-locals whose destructor reads another (as Rune's and the shell's do), then calls the real
//! `end_process` from inside a borrow. With `std::process::exit` there the child aborts; with the POSIX immediate
//! exit it ends with status 0.
#![cfg(target_os = "macos")]

use std::cell::RefCell;
use std::process::Command;

thread_local! {
    static FIRST: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static SECOND: Reads2 = const { Reads2 };
}
struct Reads2;
impl Drop for Reads2 {
    fn drop(&mut self) {
        // Reads another thread-local during destruction: panics when that one is already gone.
        FIRST.with(|f| f.borrow_mut().push(1));
    }
}

#[test]
fn quit_end_is_clean() {
    if std::env::var_os("BB_QUIT_CHILD").is_some() {
        SECOND.with(|_| ());
        FIRST.with(|f| {
            let _held = f.borrow_mut();
            eprintln!(
                "beebeeb shell: quit phases event_to_hook_ms=-1 hook_ms=1 loop_end_ms=0 teardown_ms=0 total_ms=1"
            );
            super::end_process(0)
        })
    }
    let exe = std::env::current_exe().unwrap();
    for _ in 0..3 {
        let out = Command::new(&exe)
            .args(["shell::host::quit_end_tests::quit_end_is_clean", "--exact", "--nocapture"])
            .env("BB_QUIT_CHILD", "1")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "status {:?}: {err}", out.status);
        assert!(!err.contains("panicked"), "{err}");
        assert!(err.contains("quit phases"), "{err}");
    }
}
