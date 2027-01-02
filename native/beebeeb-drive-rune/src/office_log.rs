//! The Office viewer's helper, in the app's log: why it stopped or did not start. The host (`engine_host/office_host`)
//! calls only these, so the office page tool (which compiles the host in but links no `tracing`) gives its own.
//!
//! Never a file name, a path of the person's or a word of the document: a fixed reason, the session mode, the place in
//! the host's source that stopped it, and the helper's exit code (its standard error is not connected, by design).

/// The helper was stopped, or ended on its own. `exit`: its exit code when it had ended (hex: Windows status codes read
/// that way); `at`/`line`: the host's check that stopped it.
pub fn helper_stopped(why: &str, mode: &str, exit: Option<u32>, at: &str, line: u32) {
    let exit = exit.map_or_else(|| String::from("running"), |code| format!("{code:#010x}"));
    let at = at.rsplit(['/', '\\']).next().unwrap_or(at);
    tracing::warn!(why, mode, exit = %exit, at = %format_args!("{at}:{line}"), "office helper stopped");
}

/// The helper was not started: `reason` is a fixed word, `detail` the sandbox's fixed text when there is one.
pub fn helper_not_started(reason: &str, detail: &str) {
    tracing::warn!(reason, detail, "office helper not started");
}

/// One key of typing was on screen: `ms` from the key to the last tile it redrew (a number, nothing of the text).
pub fn typing_key(ms: u64, edited_ms: u64) {
    tracing::debug!(
        ms,
        edited_ms,
        render_ms = ms.saturating_sub(edited_ms),
        "office typing: key to pixels"
    );
}

/// The p50/p95 (nearest rank, rounded up) and the largest of `samples` (sorted by the call). Not empty.
fn spread(samples: &mut [u64]) -> (u64, u64, u64) {
    samples.sort_unstable();
    let at = |per_cent: usize| samples[((samples.len() - 1) * per_cent).div_ceil(100)];
    (at(50), at(95), samples[samples.len() - 1])
}

/// The document closed: the p50 and p95 of the keys it logged (ms). Nothing is written for a document nobody typed in.
pub fn typing_closed(samples: &mut [u64]) {
    if samples.is_empty() {
        return;
    }
    let (p50_ms, p95_ms, _) = spread(samples);
    tracing::info!(presses = samples.len(), p50_ms, p95_ms, "office typing: key to pixels");
}

/// What the keys of a typing line cost beyond their total, as numbers (fa2-typing): where in the way from the key to
/// the pixels the time went, and how much work the keys asked of the helper.
pub struct TypingWork<'a> {
    /// Each key's time from the key to the helper's `Edited` taken by the view (the edit's round trip and the window's
    /// wake), in ms.
    pub edit: &'a mut [u64],
    /// Each key's time from that to the last of the pictures it redrew being held (the redraw's round trip), in ms.
    pub pix: &'a mut [u64],
    /// The pictures the keys asked of the helper, and the pixels of them.
    pub asks: u64,
    pub px: u64,
}

/// mac-264: the typing line on stderr, numbers only, for the keys since the last one: `presses` on screen, `lost` that were
/// not within a second of their edit. Nothing is written when there was neither.
///
/// After the total (`p50_ms`, `p95_ms`, which stay as they were): `edit_*` is the part up to the helper's answer to the
/// key, `pix_*` the part after it up to the pixels; `asks_per_key` and `kpx_per_key` are the work asked of the helper
/// per key (pictures, thousands of pixels), so a line says whether a key redraws a few rows or whole tiles and pages.
pub fn typing_stderr(samples: &mut [u64], lost: u64, work: TypingWork<'_>) {
    if samples.is_empty() && lost == 0 {
        return;
    }
    let presses = samples.len();
    let two = |samples: &mut [u64]| {
        if samples.is_empty() {
            (0, 0)
        } else {
            let (p50, p95, _) = spread(samples);
            (p50, p95)
        }
    };
    let (p50_ms, p95_ms) = two(samples);
    let (edit_p50_ms, edit_p95_ms) = two(work.edit);
    let (pix_p50_ms, pix_p95_ms) = two(work.pix);
    let keys = presses.max(1) as u64;
    let (asks_per_key, kpx_per_key) = (work.asks as f64 / keys as f64, work.px / keys / 1000);
    let line = format!(
        "office typing: key to pixels presses={presses} lost={lost} p50_ms={p50_ms} p95_ms={p95_ms} edit_p50_ms={edit_p50_ms} edit_p95_ms={edit_p95_ms} pix_p50_ms={pix_p50_ms} pix_p95_ms={pix_p95_ms} asks_per_key={asks_per_key:.1} kpx_per_key={kpx_per_key}"
    );
    eprintln!("{line}");
    #[cfg(test)]
    LAST_LINE.with(|last| *last.borrow_mut() = Some(line));
}

#[cfg(test)]
thread_local! {
    static LAST_LINE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Test: the last stderr typing line of this thread, taken.
#[cfg(test)]
pub fn last_typing_line() -> Option<String> {
    LAST_LINE.with(|last| last.borrow_mut().take())
}

#[cfg(test)]
thread_local! {
    static SAID: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// One stderr line of the editor's drafts and saves, kept for the tests of this thread too.
fn said(line: String) {
    eprintln!("{line}");
    #[cfg(test)]
    SAID.with(|said| said.borrow_mut().push(line));
}

/// Test: the draft and save lines this thread said since the last call, taken.
#[cfg(test)]
pub fn take_said() -> Vec<String> {
    SAID.with(|said| std::mem::take(&mut *said.borrow_mut()))
}

/// A save landed and the window says its version: this document's `n`th save of the opening, the version the server
/// gave it (`version`), and the one the status line names now (`shown`): the same number when the window is right.
pub fn save_landed(n: u32, version: u32, shown: u32) {
    said(format!(
        "office save: save {n} landed as version {version}, shown {shown}"
    ));
    tracing::info!(n, version, shown, "office save: landed in the window");
}

/// Dm-176: the bytes of an Office file are in hand, from the press: `ms` to read them (the copy on this Mac, or download
/// and decrypt), `kb` their size; `here`: they were the copy on this Mac.
pub fn open_bytes(here: bool, ms: u64, kb: u64) {
    tracing::info!(here, ms, kb, "office open: bytes in hand");
}

/// Dm-176: the helper's service started: `wait_ms` from the press (the slot and the service's start) to its start.
pub fn open_service(wait_ms: u64) {
    tracing::info!(wait_ms, "office open: service started");
}

/// Dm-176: Open answered (the helper's parse and layout): `sent_ms` from Open sent, `begun_ms` from the press.
pub fn open_answered(sent_ms: u64, begun_ms: u64) {
    tracing::info!(sent_ms, begun_ms, "office open: open answered");
}

/// Dm-176: the first page's pixels are in hand (render and upload): `answered_ms` from Open answered, `begun_ms` from the
/// press.
pub fn open_first_page(answered_ms: u64, begun_ms: u64) {
    tracing::info!(answered_ms, begun_ms, "office open: first page");
}

/// Dm-176: at the pause in typing, the helper's share of the keys sent since the last line (op sent -> Edited), and how
/// many of their answers came with pages changed. Nothing is written when no key was sent.
pub fn typing_helper(samples: &mut [u64], pages_changed: u64) {
    if samples.is_empty() {
        return;
    }
    let (p50_ms, p95_ms, max_ms) = spread(samples);
    tracing::info!(
        presses = samples.len(),
        p50_ms,
        p95_ms,
        max_ms,
        pages_changed,
        "office typing: helper"
    );
}

/// mac-268: the person chose to drop what they typed and to leave (`how`: "prompt", "quit prompt", "reopen", "banner",
/// "closed"), and its kept draft was dropped with it: `before` a draft was on this PC, `after` one still is (it must not
/// be: a "1" there is the banner the next open shows). Fixed words and 0/1, never a name or a path.
pub fn draft_discarded(how: &str, before: bool, after: bool) {
    let (before, after) = (u8::from(before), u8::from(after));
    said(format!(
        "office draft: draft discarded ({how}) before={before} after={after}"
    ));
    tracing::info!(how, before, after, "office draft: discarded");
}

#[cfg(test)]
mod tests {
    use crate::log_file::{AppLog, FILE_NAME, MAX_FILE_BYTES};

    /// The typing line on stderr (fa2-typing): the total as it always was, then where the time went (up to the helper's
    /// answer, after it) and the work the keys asked of the helper, per key. Nothing is written when nothing was typed.
    #[test]
    fn the_typing_line_names_the_parts_and_the_work_per_key() {
        super::last_typing_line();
        let (mut total, mut edit, mut pix) = ([10, 20, 30, 40], [3, 4, 5, 6], [7, 16, 25, 34]);
        let work = super::TypingWork {
            edit: &mut edit,
            pix: &mut pix,
            asks: 8,
            px: 4_000_000,
        };
        super::typing_stderr(&mut total, 1, work);
        let line = super::last_typing_line().expect("a line");
        assert!(
            line.starts_with("office typing: key to pixels presses=4 lost=1 p50_ms=30 p95_ms=40 "),
            "the total keeps its place and its names: {line}"
        );
        for field in [
            "edit_p50_ms=5",
            "edit_p95_ms=6",
            "pix_p50_ms=25",
            "pix_p95_ms=34",
            "asks_per_key=2.0",
            "kpx_per_key=1000",
        ] {
            assert!(line.contains(field), "{field} in {line}");
        }
        // No keys, none lost: no line.
        let work = super::TypingWork {
            edit: &mut [],
            pix: &mut [],
            asks: 3,
            px: 9,
        };
        super::typing_stderr(&mut [], 0, work);
        assert_eq!(super::last_typing_line(), None);
    }

    /// The open and typing lines through the REAL log writer: every field's number is in the written line, none masked.
    #[test]
    fn open_and_typing_lines_keep_every_number() {
        let dir = tempfile::tempdir().unwrap();
        let log = AppLog::open(dir.path(), MAX_FILE_BYTES).expect("the log opens");
        tracing::subscriber::with_default(log, || {
            super::open_bytes(false, 1234, 567);
            super::open_service(321);
            super::open_answered(701, 1055);
            super::open_first_page(1888, 2999);
            super::typing_helper(&mut [4, 9, 6, 120, 7, 5, 8, 3, 2, 11], 3);
            super::typing_closed(&mut [10, 20, 30]);
        });
        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        let line = |what: &str| {
            text.lines()
                .find(|l| l.contains(what))
                .unwrap_or_else(|| panic!("no {what}: {text}"))
                .to_string()
        };
        let cases: [(&str, &[&str]); 5] = [
            ("bytes in hand", &["here=false", "ms=1234", "kb=567"]),
            ("service started", &["wait_ms=321"]),
            ("open answered", &["sent_ms=701", "begun_ms=1055"]),
            ("first page", &["answered_ms=1888", "begun_ms=2999"]),
            (
                "office typing: helper",
                &["presses=10", "p50_ms=7", "p95_ms=120", "max_ms=120", "pages_changed=3"],
            ),
        ];
        for (what, fields) in cases {
            let l = line(what);
            for f in fields {
                assert!(l.contains(f), "{what}: {f} in {l}");
            }
        }
        assert!(!text.contains("\u{2026}"), "nothing is masked: {text}");
    }
}
