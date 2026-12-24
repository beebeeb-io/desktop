//! The window of a start that first has work to do (`Platform::while_preparing`): Windows' own progress window, with
//! two lines of words, a bar without a measure and no Cancel. Rune's windows need the engine, and its event loop runs
//! once per process, so this one is Windows'. It draws on a thread of its own.
//!
//! The work runs on a worker; the calling thread (the main one, before any window of the app) keeps the window until
//! the work is done. Work that is done at once shows none.

use std::ptr;
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    CLSID_ProgressDialog, IProgressDialog, PROGDLG_MARQUEEPROGRESS, PROGDLG_NOCANCEL, PROGDLG_NOTIME,
};
use windows::core::{HSTRING, IUnknown};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowExW, GetWindowThreadProcessId, IsIconic, MSG, PM_REMOVE, PeekMessageW, SW_RESTORE,
    SetForegroundWindow, ShowWindow, TranslateMessage,
};

use super::windows::wide;
use super::windows_folder::Com;

/// Work shorter than this shows no window.
const SHOWN_AFTER: Duration = Duration::from_millis(500);

/// The title of the window that stands now, for [`bring_forward`].
static STANDS: Mutex<Option<Vec<u16>>> = Mutex::new(None);

fn stands() -> std::sync::MutexGuard<'static, Option<Vec<u16>>> {
    STANDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn run(title: &str, words: [&str; 2], work: Box<dyn FnOnce() + Send>) {
    // The event loop says this too, but Windows takes it only before the process has its first window: said later, every
    // window of the app would be blurry on a scaled screen.
    // SAFETY: a constant by value. A Windows that refuses it leaves it to the event loop.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // Nothing is ever sent: the channel ends when the work does, also when it panics.
    let (running, ended) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let _running = running;
        work();
    });
    if ended.recv_timeout(SHOWN_AFTER) == Err(RecvTimeoutError::Timeout) {
        // Without the window the start still waits for the work.
        let com = Com::enter().ok();
        let window = com.as_ref().and_then(|_| open(title, words).ok());
        *stands() = window.is_some().then(|| wide(title));
        bring_forward();
        while ended.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
            pump();
        }
        *stands() = None;
        if let Some(window) = window {
            // SAFETY: the window was started by `open` on this thread and is ended once.
            let _ = unsafe { window.StopProgressDialog() };
        }
    }
    let _ = worker.join();
}

fn open(title: &str, words: [&str; 2]) -> windows::core::Result<IProgressDialog> {
    // SAFETY: COM is set up on this thread (`Com`) for longer than the interface lives. Every string outlives its call,
    // which copies it. No parent window.
    unsafe {
        let window: IProgressDialog = CoCreateInstance(&CLSID_ProgressDialog, None, CLSCTX_INPROC_SERVER)?;
        window.SetTitle(&HSTRING::from(title))?;
        window.StartProgressDialog(
            HWND::default(),
            None::<&IUnknown>,
            PROGDLG_NOTIME | PROGDLG_MARQUEEPROGRESS | PROGDLG_NOCANCEL,
            None,
        )?;
        for (line, words) in (1..).zip(words) {
            let _ = window.SetLine(line, &HSTRING::from(words), BOOL(0), None);
        }
        Ok(window)
    }
}

/// The messages of this thread: COM keeps a hidden window on it, and Windows waits for every window it tells something.
fn pump() {
    // SAFETY: `message` is a stack local the calls fill and read; only this thread's own queue is read.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Brings the window forward, when it stands: a second start of the app asks for it. Any thread.
pub(super) fn bring_forward() {
    let Some(title) = stands().clone() else { return };
    let mut window = ptr::null_mut();
    loop {
        // SAFETY: `title` is NUL-terminated and outlives the call; no parent, no class.
        window = unsafe { FindWindowExW(ptr::null_mut(), window, ptr::null(), title.as_ptr()) };
        if window.is_null() {
            return;
        }
        let mut process = 0;
        // SAFETY: a window handle by value (one that is gone answers 0) and a stack local for the process id.
        unsafe { GetWindowThreadProcessId(window, &mut process) };
        // SAFETY: takes nothing.
        if process == unsafe { GetCurrentProcessId() } {
            // SAFETY: this process's own window, by value; neither call waits for this thread.
            unsafe {
                if IsIconic(window) != 0 {
                    ShowWindow(window, SW_RESTORE);
                }
                SetForegroundWindow(window);
            }
            return;
        }
    }
}
