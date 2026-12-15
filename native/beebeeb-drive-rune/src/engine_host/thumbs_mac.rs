//! macOS: the thumbnails' source of a HEIC/HEIF photo or a camera's RAW (CR2, CR3, NEF, ARW, DNG, RAF, ORF, RW2).
//! The media helper's Rust decoders read neither, and this process, which holds the keys, never parses one
//! (drive-macos-92): the bytes go to the confined Office helper (on a Mac its XPC service,
//! `io.beebeeb.app.office-render`, in an App Sandbox of its own, checked before anything is granted), where ImageIO
//! decodes them (`beebeeb-office-render/src/picture.rs`), and the picture comes back as one page of RGBA.
//!
//! It goes through [`OfficeHost`] as a document does, so it keeps that path's rules: one document per process, the
//! service's memory watch, the open and request timers that kill a helper that does not answer, every answer checked,
//! and the kill on close, lock and sign-out. Pictures are decoded one at a time here ([`ONE`]); the service runs one
//! document at a time, so a picture asked while an Office file is open waits for it, and then gets no thumbnail.
//!
//! No service, a service that refuses or stops, an answer that fails a check: no thumbnail. Nothing is decoded
//! anywhere else instead.
//!
//! Plaintext: the bytes are copied into the host's `Zeroizing` buffer (and the section the sandbox zeroes); the
//! pixels come back in a page event and are moved into a wiped buffer. Nothing is written to a file or a log.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use beebeeb_office_protocol::office::PictureKind;

#[cfg(test)]
use super::super::office_host::DocKind;
use super::super::office_host::{self, CannotOpen, Event, NoPreview, OfficeHost, OfficeState, Wake};
use super::{Thumbs, SOURCE_PX};

/// The picture kind the helper is told the bytes are, for the kinds decoded there; `None`: not decoded there.
pub(super) fn kind_of(mime: &str) -> Option<PictureKind> {
    Some(match mime.to_ascii_lowercase().as_str() {
        "image/heic" | "image/heic-sequence" => PictureKind::Heic,
        "image/heif" | "image/heif-sequence" => PictureKind::Heif,
        "image/x-adobe-dng" | "image/dng" => PictureKind::Dng,
        "image/x-canon-cr2" => PictureKind::Cr2,
        "image/x-canon-cr3" => PictureKind::Cr3,
        "image/x-nikon-nef" => PictureKind::Nef,
        "image/x-sony-arw" => PictureKind::Arw,
        "image/x-fuji-raf" | "image/x-fujifilm-raf" => PictureKind::Raf,
        "image/x-olympus-orf" => PictureKind::Orf,
        "image/x-panasonic-rw2" | "image/x-panasonic-raw" => PictureKind::Rw2,
        _ => return None,
    })
}

/// One picture at a time goes to the service.
static ONE: Mutex<()> = Mutex::new(());

/// The longest this waits for one picture, past the host's own timers (the service's start, 30 s for the open, 15 s
/// for the page): then the host is dropped, which kills the helper.
const BACKSTOP: Duration = Duration::from_secs(90);

/// `bytes` (a `kind` photo) as an upright picture of at most [`SOURCE_PX`] a side, decoded by the confined helper.
/// `None`: no helper, or it did not decode. BLOCKS: the helper; a worker's.
pub(super) fn generate(bytes: &[u8], kind: PictureKind) -> Option<Thumbs> {
    decode_at(bytes, kind, SOURCE_PX)
}

/// [`generate`] at most `max_px` a side (dm-158; 1 to 3,840: a 4K stored preview, or an original made into one). Same
/// helper, same confinement and checks: the picture is never decoded in the app's process. `None` for a size the
/// protocol's check refuses. BLOCKS: the helper; a worker's.
pub(crate) fn decode_at(bytes: &[u8], kind: PictureKind, max_px: u32) -> Option<Thumbs> {
    decode_at_why(bytes, kind, max_px).ok()
}

/// Why a picture was not made of its bytes, in a word for the log and for the answer to the person: what the viewer's
/// Original says when the bytes are here and cannot be shown. Fixed kinds: none carries a name or a byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PictureWhy {
    /// No helper to decode with (the app runs outside its bundle, or the service is missing or doubled).
    NoService,
    /// An Office open had the service for as long as a picture waits.
    Busy,
    /// The system's decoder could not read it: the file is damaged, or this Mac has no decoder for what is in it (a HEIC
    /// needs HEVC).
    Unreadable,
    /// More than this decode makes: the size it declares, or the size asked.
    TooLarge,
    /// The helper stopped or did not answer in time.
    Stopped,
    /// A lock or a sign-out closed it.
    Closed,
}

impl PictureWhy {
    /// The word of the log line (and of the vocabulary).
    pub(crate) fn word(self) -> &'static str {
        match self {
            PictureWhy::NoService => "service",
            PictureWhy::Busy => "busy",
            PictureWhy::Unreadable => "unreadable",
            PictureWhy::TooLarge => "large",
            PictureWhy::Stopped => "stopped",
            PictureWhy::Closed => "closed",
        }
    }

    /// Asking again could end otherwise: the helper was busy or stopped, or a lock closed it. `Unreadable`, `TooLarge`
    /// and `NoService` are the same on every ask.
    pub(crate) fn may_pass(self) -> bool {
        matches!(self, PictureWhy::Busy | PictureWhy::Stopped | PictureWhy::Closed)
    }
}

/// [`decode_at`] with the reason it made no picture.
pub(crate) fn decode_at_why(bytes: &[u8], kind: PictureKind, max_px: u32) -> Result<Thumbs, PictureWhy> {
    if bytes.is_empty() {
        return Err(PictureWhy::Unreadable);
    }
    if !(1..=beebeeb_office_protocol::check::MAX_PICTURE_PX).contains(&max_px) {
        return Err(PictureWhy::TooLarge);
    }
    let helper = office_host::helper_exe().ok_or(PictureWhy::NoService)?;
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let bytes = Zeroizing::new(bytes.to_vec());
    // Dm-153: an Office open comes before a picture. A decode an open stopped is asked again once the open has the
    // service; a thumbnail never makes an open wait.
    let mut why = PictureWhy::Busy;
    for attempt in 0..RETRIES {
        if !wait_for_open_to_clear(attempt) {
            return Err(PictureWhy::Busy);
        }
        let before = slot::preemptions();
        let mut host = Waited::open(|wake| OfficeHost::open_picture(&helper, kind, max_px, bytes.clone(), wake));
        let thumbs = decode_with_px_why(&mut host, BACKSTOP, max_px);
        drop(host);
        match thumbs {
            Ok(thumbs) => return Ok(thumbs),
            Err(error) if slot::preemptions() == before => return Err(error),
            // An Office open stopped it: asked again.
            Err(_) => why = PictureWhy::Busy,
        }
    }
    Err(why)
}

/// How many times one picture is asked when an Office open keeps stopping it.
const RETRIES: usize = 3;

/// The longest a picture stands back for an Office open.
const STAND_BACK: Duration = Duration::from_secs(20);

/// Stands back while an Office open waits for the service (not on the first try: nothing stopped it yet, and the
/// slot's own rule makes it wait). `false` when the open still waits after [`STAND_BACK`].
fn wait_for_open_to_clear(attempt: usize) -> bool {
    if attempt == 0 && !slot::open_pending() {
        return true;
    }
    let until = Instant::now() + STAND_BACK;
    while slot::open_pending() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // A moment for the open that just took the service to be the one that holds it.
    std::thread::sleep(Duration::from_millis(250));
    true
}

/// The sandbox crate's view of its one service slot (`macos_xpc.rs`), exported by name.
mod slot {
    unsafe extern "C" {
        fn beebeeb_office_sandbox_open_pending() -> bool;
        fn beebeeb_office_sandbox_picture_preemptions() -> u64;
    }

    /// An Office open waits for the service.
    pub(super) fn open_pending() -> bool {
        // SAFETY: takes nothing, reads an atomic.
        unsafe { beebeeb_office_sandbox_open_pending() }
    }

    /// How many picture decodes an open has stopped.
    pub(super) fn preemptions() -> u64 {
        // SAFETY: takes nothing, reads an atomic.
        unsafe { beebeeb_office_sandbox_picture_preemptions() }
    }
}

/// What [`decode_with`] asks of a host: [`OfficeHost`], or a test's stand-in.
pub(super) trait PictureHost {
    fn state(&self) -> OfficeState;
    /// Takes what arrived: page 0, whole, `w` x `h` RGBA, if it is among it (the rest is dropped, and wiped by the
    /// host).
    fn take_page(&mut self) -> Option<(u32, u32, Zeroizing<Vec<u8>>)>;
    /// Page 0, whole, at scale 1: `false` when it cannot be asked.
    fn ask(&mut self) -> bool;
    /// Waits until the host wakes it, at most `for_at_most`.
    fn wait(&self, for_at_most: Duration);
}

/// An [`OfficeHost`] with the wake it was opened with.
pub(super) struct Waited {
    host: OfficeHost,
    woken: Arc<(Mutex<bool>, Condvar)>,
}

impl Waited {
    pub(super) fn open(open: impl FnOnce(Wake) -> OfficeHost) -> Waited {
        let woken = Arc::new((Mutex::new(false), Condvar::new()));
        let wake: Wake = {
            let woken = woken.clone();
            Arc::new(move || {
                *woken.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
                woken.1.notify_all();
            })
        };
        Waited {
            host: open(wake),
            woken,
        }
    }
}

impl PictureHost for Waited {
    fn state(&self) -> OfficeState {
        self.host.state()
    }

    fn take_page(&mut self) -> Option<(u32, u32, Zeroizing<Vec<u8>>)> {
        let mut page = None;
        for event in self.host.poll() {
            if let Event::Page {
                page: 0,
                region: None,
                w,
                h,
                rgba,
                ..
            } = event
            {
                page = Some((w, h, Zeroizing::new(rgba)));
            }
        }
        page
    }

    fn ask(&mut self) -> bool {
        self.host.request_page(0, 1.0, None).is_some()
    }

    fn wait(&self, for_at_most: Duration) {
        let (flag, wake) = &*self.woken;
        let woken = flag.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut woken, _) = wake
            .wait_timeout_while(woken, for_at_most, |woken| !*woken)
            .unwrap_or_else(PoisonError::into_inner);
        *woken = false;
    }
}

/// Opens, asks page 0 at scale 1 once the picture is open, and takes that page. Ends with `None` on any state but
/// "opening" or "open", and after `backstop`. The caller drops the host, which ends the helper.
#[cfg(test)]
pub(super) fn decode_with(host: &mut impl PictureHost, backstop: Duration) -> Option<Thumbs> {
    decode_with_px_why(host, backstop, SOURCE_PX).ok()
}

/// [`decode_with`] for a picture of at most `max_px` a side, with the reason there is none: what the host's state said
/// when it ended.
pub(super) fn decode_with_px_why(
    host: &mut impl PictureHost,
    backstop: Duration,
    max_px: u32,
) -> Result<Thumbs, PictureWhy> {
    let until = Instant::now() + backstop;
    let mut asked = false;
    loop {
        if let Some((w, h, rgba)) = host.take_page() {
            let fits = w > 0 && h > 0 && w.max(h) <= max_px;
            let whole = rgba.len() as u64 == u64::from(w) * u64::from(h) * 4;
            return if asked && fits && whole {
                Ok(Thumbs {
                    width: w,
                    height: h,
                    rgba,
                })
            } else {
                Err(PictureWhy::Unreadable)
            };
        }
        match host.state() {
            OfficeState::Opening => {}
            OfficeState::Pages { pages: 1, sizes } if !asked => {
                let fits = sizes.first().is_some_and(|size| {
                    size.w_pt >= 1.0 && size.h_pt >= 1.0 && size.w_pt.max(size.h_pt) <= max_px as f32
                });
                if !fits {
                    return Err(PictureWhy::TooLarge);
                }
                if !host.ask() {
                    return Err(PictureWhy::Stopped);
                }
                asked = true;
            }
            OfficeState::Pages { pages: 1, .. } => {}
            OfficeState::NoPreview(NoPreview::NotInstalled | NoPreview::NoSandbox) => {
                return Err(PictureWhy::NoService);
            }
            OfficeState::CannotOpen(CannotOpen::TooLarge) => return Err(PictureWhy::TooLarge),
            OfficeState::Closed(_) => return Err(PictureWhy::Closed),
            OfficeState::Stopped { .. } => return Err(PictureWhy::Stopped),
            // The helper could not read it (`CannotOpen::Damaged`: also what a denied HEVC decoder comes to), or answered
            // what a picture never is.
            _ => return Err(PictureWhy::Unreadable),
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(PictureWhy::Stopped);
        }
        host.wait(left.min(Duration::from_millis(250)));
    }
}

#[cfg(test)]
#[path = "thumbs_mac_tests.rs"]
mod tests;
