//! The test program says where it was when Windows ends it for an access violation: the thread, which has the name of
//! its test, and the calls that led there. Only in the tests. Nothing of what the memory held is printed.

use std::sync::atomic::{AtomicBool, Ordering};

const ACCESS_VIOLATION: u32 = 0xC000_0005;
const CONTINUE_SEARCH: i32 = 0;

#[repr(C)]
struct Record {
    code: u32,
    flags: u32,
    next: *const Record,
    address: *const std::ffi::c_void,
}

#[repr(C)]
struct Pointers {
    record: *const Record,
    context: *const std::ffi::c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*const Pointers) -> i32)
    -> *const std::ffi::c_void;
}

unsafe extern "system" fn say_where(pointers: *const Pointers) -> i32 {
    static SAID: AtomicBool = AtomicBool::new(false);
    // SAFETY: Windows gives a live record for the duration of the call.
    let code = unsafe { (*(*pointers).record).code };
    if code == ACCESS_VIOLATION && !SAID.swap(true, Ordering::SeqCst) {
        let thread = std::thread::current();
        // Standard error past the test harness, which keeps what `eprintln!` prints for a test that ends.
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "\nan access violation in the thread {}:\n{}",
            thread.name().unwrap_or("without a name"),
            std::backtrace::Backtrace::force_capture()
        );
    }
    CONTINUE_SEARCH
}

extern "C" fn watch() {
    // SAFETY: a static function, for as long as the process is there.
    unsafe { AddVectoredExceptionHandler(0, say_where) };
}

/// Called by the C runtime before the tests begin.
#[used]
// SAFETY: the list of functions the C runtime calls at the start; `watch` takes nothing and returns.
#[unsafe(link_section = ".CRT$XCU")]
static AT_THE_START: extern "C" fn() = watch;

/// Ends the test program on purpose: run it alone, by hand, to see what is said.
#[test]
#[ignore = "ends the test program on purpose: run alone with --ignored"]
fn an_access_violation_names_its_test() {
    // SAFETY: none: this is the fault that the handler is there for.
    unsafe { std::ptr::read_volatile(std::hint::black_box(8 as *const u8)) };
}
