//! mac-262: the macOS quit end must not run thread-local destructors. The test binary runs itself as a child: it sets
//! up thread-locals whose destructor reads another (as Rune's and the shell's do), then ends the process from inside a
//! borrow, the way `end_process` does (flush, then `_exit`). `std::process::exit` there aborts.
#![cfg(target_os = "macos")]

use std::cell::RefCell;
use std::io::Write;
use std::process::Command;

struct Reads;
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
impl Drop for Reads {
    fn drop(&mut self) {}
}

extern "C" {
    fn _exit(code: i32) -> !;
}

fn child(mode: &str) -> ! {
    SECOND.with(|_| ());
    FIRST.with(|f| {
        let _held = f.borrow_mut();
        eprintln!("beebeeb shell: quit phases event_to_hook_ms=-1 hook_ms=1 loop_end_ms=0 teardown_ms=0 total_ms=1");
        let _ = std::io::stderr().flush();
        if mode == "immediate" {
            unsafe { _exit(0) }
        } else {
            std::process::exit(0)
        }
    })
}

#[test]
fn quit_end_is_clean() {
    if let Ok(mode) = std::env::var("BB_QUIT_CHILD") {
        child(&mode);
    }
    let exe = std::env::current_exe().unwrap();
    for _ in 0..3 {
        let out = Command::new(&exe)
            .args(["quit_end_is_clean", "--exact", "--nocapture"])
            .env("BB_QUIT_CHILD", "immediate")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "status {:?}: {err}", out.status);
        assert!(!err.contains("panicked"), "{err}");
        assert!(err.contains("quit phases"), "{err}");
    }
}
