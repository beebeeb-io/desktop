//! The printed key sheet: one page that fits A4 and US Letter, laid out as web's master key kit
//! (`recovery-kit-pdf.ts`), black on white whatever the theme. The layout is plain data (tested on every platform);
//! on a Mac it is drawn by our own `NSView` and printed by `NSPrintOperation` with its own panel, as a sheet.
//!
//! The words. The layout holds none: a [`Item::Word`] names a place, and the draw borrows the word from the
//! [`PrintJob`](super::PrintJob), which is wiped when the panel closes. The `NSString` of a word borrows our buffer
//! (no copy of ours is made); what AppKit and the print system keep while they render is theirs.

#![cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))] // Windows will draw this layout too

/// The page's drawing area in points. A4 is 595 x 842, US Letter 612 x 792: with [`MARGIN`] on every side both
/// hold it.
pub const WIDTH: f64 = 487.0;
pub const HEIGHT: f64 = 640.0;
pub const MARGIN: f64 = 54.0;
/// The print job's name (and the PDF menu's file name): no word, no email.
pub const JOB_TITLE: &str = "Beebeeb master key";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Regular,
    Bold,
    Mono,
    MonoBold,
}

/// One thing on the page. Colours are `0xRRGGBB`; `y` runs down from the top.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        fill: u32,
        stroke: Option<u32>,
    },
    Text {
        x: f64,
        y: f64,
        size: f64,
        face: Face,
        color: u32,
        text: String,
    },
    /// Word `index` (0 to 11) of the sheet, in [`Face::MonoBold`].
    Word {
        x: f64,
        y: f64,
        size: f64,
        color: u32,
        index: usize,
    },
}

/// The page for this account and day. It is given no word.
pub fn layout(email: &str, date: &str) -> Vec<Item> {
    let mut page = Vec::new();
    let rect = |page: &mut Vec<Item>, x, y, w, h, fill, stroke| {
        page.push(Item::Rect {
            x,
            y,
            w,
            h,
            fill,
            stroke,
        });
    };
    let text = |page: &mut Vec<Item>, x, y, size, face, color, words: &str| {
        page.push(Item::Text {
            x,
            y,
            size,
            face,
            color,
            text: words.to_string(),
        });
    };
    rect(&mut page, 0.0, 0.0, WIDTH, 5.0, 0xF5B800, None);
    text(&mut page, 0.0, 24.0, 19.0, Face::Bold, 0x0A0A0A, "beebeeb.io");
    text(
        &mut page,
        0.0,
        52.0,
        13.0,
        Face::Bold,
        0x1A1A1A,
        "Your Beebeeb master key",
    );

    rect(&mut page, 0.0, 86.0, WIDTH, 46.0, 0xFAFAF8, Some(0xE5E3DB));
    for (x, label) in [(14.0, "ACCOUNT"), (290.0, "GENERATED"), (430.0, "WORDS")] {
        text(&mut page, x, 94.0, 7.5, Face::Bold, 0x777777, label);
    }
    // A long address is set smaller, so it stays inside its column.
    let size = (260.0 / (email.chars().count().max(1) as f64 * 0.58)).min(10.5);
    text(&mut page, 14.0, 110.0, size, Face::Regular, 0x1A1A1A, email);
    text(&mut page, 290.0, 110.0, 10.5, Face::Regular, 0x1A1A1A, date);
    text(&mut page, 430.0, 110.0, 10.5, Face::Regular, 0x1A1A1A, "12");

    text(&mut page, 0.0, 158.0, 10.0, Face::Bold, 0x444444, "MASTER KEY");
    rect(&mut page, 80.0, 164.0, WIDTH - 80.0, 1.0, 0xE5E3DB, None);
    let cell = (WIDTH - 12.0) / 3.0;
    for index in 0..12 {
        let x = (index % 3) as f64 * (cell + 6.0);
        let y = 182.0 + (index / 3) as f64 * 40.0;
        rect(&mut page, x, y, cell, 34.0, 0xFAFAF8, Some(0xE5E3DB));
        text(
            &mut page,
            x + 10.0,
            y + 12.0,
            8.0,
            Face::Mono,
            0x777777,
            &format!("{:02}", index + 1),
        );
        page.push(Item::Word {
            x: x + 30.0,
            y: y + 9.0,
            size: 12.0,
            color: 0x1A1A1A,
            index,
        });
    }

    rect(&mut page, 0.0, 366.0, WIDTH, 142.0, 0xFFFBEB, Some(0xF5B800));
    text(
        &mut page,
        16.0,
        380.0,
        9.0,
        Face::Bold,
        0x92400E,
        "KEEP THIS SAFE \u{2014} WE CANNOT RECOVER IT FOR YOU",
    );
    for (y, line) in [
        (
            402.0,
            "These 12 words are your master key. Your password only unlocks it on a device.",
        ),
        (
            417.0,
            "Anyone with these words can open your vault; without them, a forgotten password",
        ),
        (432.0, "means the data is gone."),
        (
            456.0,
            "Store it offline \u{2014} printed, in a safe, with your important documents.",
        ),
        (471.0, "Never share it. Never photograph it."),
        (486.0, "Never type it into any website other than beebeeb.io."),
    ] {
        text(&mut page, 16.0, y, 9.5, Face::Regular, 0x451A03, line);
    }

    rect(&mut page, 0.0, 600.0, WIDTH, 1.0, 0xE5E3DB, None);
    text(
        &mut page,
        0.0,
        612.0,
        8.0,
        Face::Regular,
        0x777777,
        "beebeeb.io \u{b7} End-to-end encrypted \u{b7} EU servers \u{b7} Zero-knowledge",
    );
    text(
        &mut page,
        368.0,
        612.0,
        8.0,
        Face::Regular,
        0x777777,
        "Initlabs B.V. \u{b7} Netherlands",
    );
    page
}

#[cfg(target_os = "macos")]
pub(super) use native::print;

/// The Objective-C runtime, called directly as in `macos_panels.rs`.
#[cfg(target_os = "macos")]
mod native {
    use std::ffi::{CString, c_char, c_int, c_long, c_ulong, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, Once, PoisonError};
    use std::time::{Duration, Instant};

    use super::super::{PrintAnswer, PrintJob};
    use super::{Face, HEIGHT, Item, JOB_TITLE, MARGIN, WIDTH, layout};

    type Id = *mut c_void;
    type Sel = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Point,
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect {
            origin: Point { x, y },
            size: Point { x: w, y: h },
        }
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
        fn class_addMethod(class: Id, name: Sel, imp: *const c_void, types: *const c_char) -> bool;
        fn objc_registerClassPair(class: Id);
    }
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        fn NSRectFill(rect: Rect);
        fn NSFrameRect(rect: Rect);
    }
    unsafe extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_sync_f(queue: *const c_void, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
        fn pthread_main_np() -> c_int;
    }

    fn sel(name: &str) -> Sel {
        let c = CString::new(name).expect("selector");
        unsafe { sel_registerName(c.as_ptr()) }
    }
    fn class(name: &str) -> Id {
        let c = CString::new(name).expect("class");
        unsafe { objc_getClass(c.as_ptr()) }
    }

    macro_rules! send {
        ($ret:ty; $obj:expr, $name:expr $(, $arg:expr => $t:ty)*) => {{
            let f: unsafe extern "C" fn(Id, Sel $(, $t)*) -> $ret =
                unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
            unsafe { f($obj, sel($name) $(, $arg)*) }
        }};
    }

    fn nsstring(s: &str) -> Id {
        let c = CString::new(s.replace('\0', "")).expect("nul removed");
        let p = c.as_ptr();
        send!(Id; class("NSString"), "stringWithUTF8String:", p => *const c_char)
    }

    /// Runs `f` on the main thread and returns its result (as `macos_panels::on_main`).
    fn on_main<T: Send>(f: impl FnOnce() -> T + Send) -> T {
        if unsafe { pthread_main_np() } == 1 {
            return f();
        }
        extern "C" fn run(ctx: *mut c_void) {
            let job = unsafe { &mut *(ctx as *mut Option<Box<dyn FnOnce() + '_>>) };
            if let Some(f) = job.take() {
                f();
            }
        }
        let mut out: Option<T> = None;
        {
            let slot = &mut out;
            let mut job: Option<Box<dyn FnOnce() + '_>> = Some(Box::new(move || *slot = Some(f())));
            // dispatch_sync_f returns only after `run` ended, so the borrows above outlive the call.
            unsafe { dispatch_sync_f(&raw const _dispatch_main_q, &mut job as *mut _ as *mut c_void, run) };
        }
        out.expect("main queue ran the job")
    }

    /// The job the view draws. One panel at a time.
    static CURRENT: Mutex<Option<Arc<PrintJob>>> = Mutex::new(None);
    /// AppKit said the whole operation (panel and printing) is over.
    static RAN: AtomicBool = AtomicBool::new(false);

    fn current() -> Option<Arc<PrintJob>> {
        CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn color(rgb: u32) -> Id {
        let part = |shift: u32| f64::from((rgb >> shift) & 0xFF) / 255.0;
        send!(Id; class("NSColor"), "colorWithSRGBRed:green:blue:alpha:",
            part(16) => f64, part(8) => f64, part(0) => f64, 1.0 => f64)
    }

    fn font(face: Face, size: f64) -> Id {
        // NSFontWeightRegular and NSFontWeightBold.
        match face {
            Face::Regular => send!(Id; class("NSFont"), "systemFontOfSize:", size => f64),
            Face::Bold => send!(Id; class("NSFont"), "boldSystemFontOfSize:", size => f64),
            Face::Mono => send!(Id; class("NSFont"), "monospacedSystemFontOfSize:weight:", size => f64, 0.0 => f64),
            Face::MonoBold => send!(Id; class("NSFont"), "monospacedSystemFontOfSize:weight:", size => f64, 0.4 => f64),
        }
    }

    fn draw_string(string: Id, x: f64, y: f64, size: f64, face: Face, rgb: u32) {
        let keys = [nsstring("NSFont"), nsstring("NSColor")];
        let values = [font(face, size), color(rgb)];
        let attributes = send!(Id; class("NSDictionary"), "dictionaryWithObjects:forKeys:count:",
            values.as_ptr() => *const Id, keys.as_ptr() => *const Id, 2 => c_ulong);
        send!((); string, "drawAtPoint:withAttributes:", Point { x, y } => Point, attributes => Id);
    }

    /// The word as an `NSString` over our own bytes, drawn and released inside the borrow.
    fn draw_word(word: &str, x: f64, y: f64, size: f64, rgb: u32) {
        const UTF8: c_ulong = 4;
        let alloc = send!(Id; class("NSString"), "alloc");
        let string = send!(Id; alloc, "initWithBytesNoCopy:length:encoding:freeWhenDone:",
            word.as_ptr() => *const u8, word.len() as c_ulong => c_ulong, UTF8 => c_ulong, 0u8 => u8);
        if string.is_null() {
            return;
        }
        draw_string(string, x, y, size, Face::MonoBold, rgb);
        send!((); string, "release");
    }

    extern "C" fn draw_rect(_view: Id, _sel: Sel, _dirty: Rect) {
        let Some(job) = current() else { return };
        // Wiped (a lock, an ended attempt): nothing is drawn.
        job.with_sheet(|sheet| {
            send!((); color(0xFFFFFF), "set");
            unsafe { NSRectFill(rect(0.0, 0.0, WIDTH, HEIGHT)) };
            let words: Vec<&str> = sheet.words().collect();
            for item in layout(&sheet.email, &sheet.date) {
                match item {
                    Item::Rect {
                        x,
                        y,
                        w,
                        h,
                        fill,
                        stroke,
                    } => {
                        send!((); color(fill), "set");
                        unsafe { NSRectFill(rect(x, y, w, h)) };
                        if let Some(stroke) = stroke {
                            send!((); color(stroke), "set");
                            unsafe { NSFrameRect(rect(x, y, w, h)) };
                        }
                    }
                    Item::Text {
                        x,
                        y,
                        size,
                        face,
                        color,
                        text,
                    } => {
                        draw_string(nsstring(&text), x, y, size, face, color);
                    }
                    Item::Word {
                        x,
                        y,
                        size,
                        color,
                        index,
                    } => {
                        if let Some(word) = words.get(index) {
                            draw_word(word, x, y, size, color);
                        }
                    }
                }
            }
        });
    }

    extern "C" fn is_flipped(_view: Id, _sel: Sel) -> u8 {
        1
    }

    extern "C" fn did_run(_view: Id, _sel: Sel, _operation: Id, _success: u8, _context: *mut c_void) {
        RAN.store(true, Ordering::SeqCst);
    }

    const DID_RUN: &str = "printOperationDidRun:success:contextInfo:";

    /// Our view's class, registered once: it draws the page and hears when the operation is over.
    fn view_class() -> Id {
        static REGISTER: Once = Once::new();
        const NAME: &str = "BBKeySheetView";
        REGISTER.call_once(|| {
            let name = CString::new(NAME).expect("class name");
            let made = unsafe { objc_allocateClassPair(class("NSView"), name.as_ptr(), 0) };
            if made.is_null() {
                return;
            }
            let add = |method: &str, imp: *const c_void, types: &str| {
                let types = CString::new(types).expect("type encoding");
                unsafe { class_addMethod(made, sel(method), imp, types.as_ptr()) };
            };
            add(
                "drawRect:",
                draw_rect as *const c_void,
                "v@:{CGRect={CGPoint=dd}{CGSize=dd}}",
            );
            add("isFlipped", is_flipped as *const c_void, "c@:");
            add(DID_RUN, did_run as *const c_void, "v@:@c^v");
            unsafe { objc_registerClassPair(made) };
        });
        class(NAME)
    }

    fn ns_window(window: &rune::WindowHandle) -> Option<Id> {
        let view = window
            .with_raw_handle(|handle| match handle.as_raw() {
                raw_window_handle::RawWindowHandle::AppKit(appkit) => Some(appkit.ns_view.as_ptr() as Id),
                _ => None,
            })
            .ok()
            .flatten()?;
        let window = send!(Id; view, "window");
        (!window.is_null()).then_some(window)
    }

    /// The window, the view and the operation, as addresses (they cross threads between the main queue's jobs).
    struct Panel {
        window: usize,
        view: usize,
        operation: usize,
    }

    /// Main thread. Opens the panel as a sheet of `window`; returns at once.
    fn open(window: &rune::WindowHandle) -> Option<Panel> {
        let window = ns_window(window)?;
        if !send!(Id; window, "attachedSheet").is_null() {
            return None;
        }
        let shared = send!(Id; class("NSPrintInfo"), "sharedPrintInfo");
        let info = send!(Id; shared, "copy");
        let alloc = send!(Id; view_class(), "alloc");
        let view = send!(Id; alloc, "initWithFrame:", rect(0.0, 0.0, WIDTH, HEIGHT) => Rect);
        if info.is_null() || view.is_null() {
            return None;
        }
        for margin in ["setTopMargin:", "setBottomMargin:", "setLeftMargin:", "setRightMargin:"] {
            send!((); info, margin, MARGIN => f64);
        }
        // NSPrintingPaginationModeFit: one page on whatever paper is chosen.
        send!((); info, "setHorizontalPagination:", 1 => c_ulong);
        send!((); info, "setVerticalPagination:", 1 => c_ulong);
        send!((); info, "setHorizontallyCentered:", 1u8 => u8);
        send!((); info, "setVerticallyCentered:", 0u8 => u8);
        let operation = send!(Id; class("NSPrintOperation"), "printOperationWithView:printInfo:",
            view => Id, info => Id);
        send!((); info, "release");
        if operation.is_null() {
            send!((); view, "release");
            return None;
        }
        send!(Id; operation, "retain");
        send!((); operation, "setJobTitle:", nsstring(JOB_TITLE) => Id);
        send!((); operation, "setShowsPrintPanel:", 1u8 => u8);
        send!((); operation, "setShowsProgressPanel:", 1u8 => u8);
        send!((); operation, "runOperationModalForWindow:delegate:didRunSelector:contextInfo:",
            window => Id, view => Id, sel(DID_RUN) => Sel, std::ptr::null_mut() => *mut c_void);
        Some(Panel {
            window: window as usize,
            view: view as usize,
            operation: operation as usize,
        })
    }

    /// Main thread. The sheet over our window, if one is up: kept out of screen captures (its preview shows the
    /// words), and closed when `close`. True when there was one.
    fn tend(window: usize, close: bool) -> bool {
        let window = window as Id;
        let sheet = send!(Id; window, "attachedSheet");
        if sheet.is_null() {
            return false;
        }
        // NSWindowSharingNone.
        send!((); sheet, "setSharingType:", 0 => c_ulong);
        if close {
            // NSModalResponseCancel.
            send!((); window, "endSheet:returnCode:", sheet => Id, 0 => c_long);
        }
        true
    }

    /// The print panel for the sheet `job` lends. BLOCKS until it closed: a worker's call.
    pub fn print(window: Option<rune::WindowHandle>, job: &Arc<PrintJob>) -> PrintAnswer {
        // On the main thread there would be nobody left to run the panel.
        let Some(window) = window.filter(|_| unsafe { pthread_main_np() } != 1) else {
            return PrintAnswer::Failed;
        };
        {
            let mut current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
            if current.is_some() {
                return PrintAnswer::Failed;
            }
            *current = Some(job.clone());
        }
        RAN.store(false, Ordering::SeqCst);
        let answer = run(&window, job);
        *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = None;
        answer
    }

    fn run(window: &rune::WindowHandle, job: &Arc<PrintJob>) -> PrintAnswer {
        if job.stopped() {
            return PrintAnswer::Closed;
        }
        let Some(panel) = on_main(|| open(window)) else {
            return PrintAnswer::Failed;
        };
        let started = Instant::now();
        let mut seen = false;
        let mut gone_since: Option<Instant> = None;
        while !RAN.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
            let stop = job.stopped();
            let window = panel.window;
            let up = on_main(move || tend(window, stop));
            seen |= up;
            if !seen && !stop && started.elapsed() > Duration::from_secs(10) {
                return PrintAnswer::Failed;
            }
            // Stopped, its sheets gone and no word from AppKit: give up. The words are already wiped; the view and
            // the operation are left alive, because AppKit may still hold them.
            gone_since = (stop && !up).then(|| gone_since.unwrap_or_else(Instant::now));
            if gone_since.is_some_and(|at| at.elapsed() > Duration::from_secs(3)) {
                return PrintAnswer::Closed;
            }
        }
        on_main(move || {
            send!((); panel.operation as Id, "release");
            send!((); panel.view as Id, "release");
        });
        PrintAnswer::Closed
    }
}

#[cfg(test)]
mod tests {
    use super::super::{KeySheet, PrintAnswer, PrintJob};
    use super::*;

    const WORDS: &str = "harbor maple quiet lantern orbit copper meadow ribbon atlas velvet thunder pebble";

    fn sheet() -> KeySheet {
        KeySheet::new(
            zeroize::Zeroizing::new(WORDS.to_string()),
            "anna@example.org".into(),
            "22 December 2026".into(),
        )
    }

    #[test]
    fn the_debug_text_of_a_sheet_and_its_job_holds_no_word() {
        let job = PrintJob::new(sheet());
        let said = format!("{:?} {job:?}", sheet());
        assert!(WORDS.split(' ').all(|w| !said.contains(w)), "{said}");
        assert!(!said.contains("anna@"));
        assert!(!JOB_TITLE.contains('@'));
    }

    #[test]
    fn a_job_holds_no_words_once_stopped_or_answered() {
        for answer in [PrintAnswer::Closed, PrintAnswer::Failed] {
            let job = PrintJob::new(sheet());
            assert_eq!(job.with_sheet(|s| s.words().count()), Some(12));
            job.finish(answer);
            assert!(job.with_sheet(|_| ()).is_none(), "{answer:?}");
        }
        let job = PrintJob::new(sheet());
        job.stop();
        assert!(job.with_sheet(|_| ()).is_none());
        assert_eq!(job.answer(), None, "the panel is still to close");
    }

    #[test]
    fn the_page_is_one_page_on_a4_and_us_letter_and_places_twelve_words() {
        for (paper_w, paper_h) in [(595.0, 842.0), (612.0, 792.0)] {
            assert!(WIDTH + 2.0 * MARGIN <= paper_w && HEIGHT + 2.0 * MARGIN <= paper_h);
        }
        let page = layout("anna@example.org", "22 December 2026");
        let mut words = Vec::new();
        for item in &page {
            let (x, y, w, h) = match item {
                Item::Rect { x, y, w, h, .. } => (*x, *y, *w, *h),
                // A generous width per character of the system fonts.
                Item::Text { x, y, size, text, .. } => (*x, *y, text.chars().count() as f64 * size * 0.55, size * 1.3),
                Item::Word { x, y, size, index, .. } => {
                    words.push(*index);
                    (*x, *y, 8.0 * size * 0.62, size * 1.3)
                }
            };
            assert!(x >= 0.0 && y >= 0.0 && x + w <= WIDTH && y + h <= HEIGHT, "{item:?}");
        }
        assert_eq!(words, (0..12).collect::<Vec<_>>());
        if let Ok(path) = std::env::var("BB_KEY_SHEET_SVG") {
            std::fs::write(path, svg(&page)).unwrap();
        }
    }

    /// A picture of the layout with the sample words, for the proof: not what AppKit draws.
    fn svg(page: &[Item]) -> String {
        let words: Vec<&str> = WORDS.split(' ').collect();
        let mut out = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='595' height='842'><rect width='595' height='842' \
             fill='white'/><g transform='translate({MARGIN},{MARGIN})'>"
        );
        let text = |x: f64, y: f64, size: f64, face: Face, color: u32, words: &str| {
            let family = match face {
                Face::Mono | Face::MonoBold => "monospace",
                _ => "Inter, sans-serif",
            };
            let weight = if matches!(face, Face::Bold | Face::MonoBold) {
                700
            } else {
                400
            };
            let base = y + size;
            format!(
                "<text x='{x}' y='{base}' font-size='{size}' font-family='{family}' font-weight='{weight}' \
                 fill='#{color:06x}'>{words}</text>"
            )
        };
        for item in page {
            out += &match item {
                Item::Rect {
                    x,
                    y,
                    w,
                    h,
                    fill,
                    stroke,
                } => {
                    let stroke = stroke.map_or(String::new(), |s| format!(" stroke='#{s:06x}'"));
                    format!("<rect x='{x}' y='{y}' width='{w}' height='{h}' fill='#{fill:06x}'{stroke}/>")
                }
                Item::Text {
                    x,
                    y,
                    size,
                    face,
                    color,
                    text: t,
                } => text(*x, *y, *size, *face, *color, t),
                Item::Word {
                    x,
                    y,
                    size,
                    color,
                    index,
                } => text(*x, *y, *size, Face::MonoBold, *color, words[*index]),
            };
        }
        out + "</g></svg>"
    }
}
