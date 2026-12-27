//! A recording or a video that plays on a Mac while its bytes still come in: an `AVURLAsset` with a scheme of our own,
//! whose bytes AVFoundation asks of this file (`AVAssetResourceLoader`) and which are read a range at a time from a
//! [`StreamBytes`]. `macos_preview::embed_stream` puts a player on it.
//!
//! Threads: AVFoundation asks on a serial queue of the stream's own ([`Shared::take`], [`Shared::leave`]: they note the
//! request and return). One worker per stream reads and answers ([`serve`]). [`Stream::playable`] waits, so it is a
//! worker's; the rest may be called anywhere, the window's thread included.
//!
//! Must not: log a name, an id or a byte; write a byte to the disk; block the loader's queue or the main thread.

use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{AllocAnyThread, DefinedClass, MainThreadMarker, Message, define_class, msg_send};
use objc2_foundation::{NSArray, NSData, NSError, NSInteger, NSString, NSURL};
use zeroize::Zeroizing;

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut AnyObject;
}

/// The longest one read of the stream's bytes (the engine takes 4 MiB at most).
const BLOCK: u32 = 1 << 20;
/// How long Beebeeb may be out of reach before the stream is given up, and how often it is asked meanwhile.
const AWAY_LIMIT: Duration = Duration::from_secs(60);
const AWAY_AGAIN: Duration = Duration::from_secs(2);
/// How long AVFoundation may take to say whether it plays the stream.
const PLAYABLE_LIMIT: Duration = Duration::from_secs(20);
/// How often [`Stream::playable`] looks whether it is still wanted.
const PLAYABLE_LOOK: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamStop {
    /// The read was cancelled: nothing is wrong.
    Cancelled,
    /// Beebeeb could not be reached.
    Unreachable,
    /// The stream is over: the session, the version, the limit of what one playback fetches, or bytes that did not open.
    Ended,
}

/// A file's bytes, read a range at a time. The worker's alone.
pub(crate) trait StreamBytes: Send {
    fn len(&self) -> u64;
    fn read_at(&mut self, offset: u64, len: u32, cancel: &AtomicBool) -> Result<Zeroizing<Vec<u8>>, StreamStop>;
}

/// What is left to answer of one request: the bytes `at .. end` of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    at: u64,
    end: u64,
    to_the_end: bool,
}

/// The range of one request inside a file of `len` bytes.
fn range_of(offset: i64, length: i64, to_the_end: bool, len: u64) -> Range {
    let at = u64::try_from(offset).unwrap_or(0).min(len);
    let end = if to_the_end {
        len
    } else {
        at.saturating_add(u64::try_from(length).unwrap_or(0)).min(len)
    };
    Range { at, end, to_the_end }
}

/// Which request gets the next block: the newest one with an end of its own (the header, the table at the file's end),
/// else the newest one that wants everything (a seek's comes before the one it left).
fn next_of(ranges: &[Range]) -> Option<usize> {
    ranges
        .iter()
        .rposition(|range| !range.to_the_end)
        .or_else(|| ranges.len().checked_sub(1))
}

/// The bytes of its next block.
fn block_of(range: &Range) -> u32 {
    u32::try_from((range.end - range.at).min(u64::from(BLOCK))).unwrap_or(BLOCK)
}

/// An Objective-C object that goes from one thread to another.
struct Sent<T>(T);
// SAFETY: only an AVURLAsset, its loading requests, our delegate and a dispatch queue are held so. AVFoundation lets each
// be messaged from any thread; none of them is AppKit's.
unsafe impl<T> Send for Sent<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for Sent<T> {}

impl<T> Sent<T> {
    fn get(&self) -> &T {
        &self.0
    }
}

/// One request of AVFoundation's that is not answered whole yet.
#[derive(Clone)]
struct Ask {
    request: Arc<Sent<Retained<AnyObject>>>,
    cancel: Arc<AtomicBool>,
    range: Range,
}

impl Ask {
    fn is_for(&self, request: *const AnyObject) -> bool {
        Retained::as_ptr(self.request.get()) == request
    }

    fn left(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Work {
    /// In the order they came.
    asks: Vec<Ask>,
    /// The stream was let go of.
    closed: bool,
    /// Why the worker gave up.
    stopped: Option<StreamStop>,
}

/// What the loader's queue, the worker and the stream's owner share. No Objective-C message is sent under the lock.
struct Shared {
    work: Mutex<Work>,
    changed: Condvar,
    len: u64,
    /// The file's type identifier.
    kind: String,
}

/// The worker's next step.
enum Next {
    /// The stream was let go of: these were still waiting.
    Close(Vec<Ask>),
    Serve(Ask),
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes what AVFoundation asks for. On the loader's queue: it never waits. `false`: not answered.
    fn take(&self, request: &AnyObject) -> bool {
        let over = |work: &Work| work.closed || work.stopped.is_some();
        if over(&self.lock()) {
            return false;
        }
        // SAFETY: plain reads of the AVAssetResourceLoadingRequest AVFoundation lends for this call.
        let (info, data): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) = unsafe {
            (
                msg_send![request, contentInformationRequest],
                msg_send![request, dataRequest],
            )
        };
        if let Some(info) = info {
            // SAFETY: the content information request's own properties. A type outside `allowedContentTypes` would raise.
            unsafe {
                let allowed: Option<Retained<NSArray<NSString>>> = msg_send![&*info, allowedContentTypes];
                if allowed
                    .is_some_and(|types| !types.is_empty() && !types.iter().any(|kind| kind.to_string() == self.kind))
                {
                    return false;
                }
                let _: () = msg_send![&*info, setContentType: &*NSString::from_str(&self.kind)];
                let _: () = msg_send![&*info, setContentLength: i64::try_from(self.len).unwrap_or(i64::MAX)];
                let _: () = msg_send![&*info, setByteRangeAccessSupported: true];
            }
        }
        let range = match data {
            Some(data) => {
                // SAFETY: plain reads of the AVAssetResourceLoadingDataRequest: a long long, an NSInteger and a BOOL.
                let (offset, length, to_the_end): (i64, NSInteger, bool) = unsafe {
                    (
                        msg_send![&*data, requestedOffset],
                        msg_send![&*data, requestedLength],
                        msg_send![&*data, requestsAllDataToEndOfResource],
                    )
                };
                range_of(offset, i64::try_from(length).unwrap_or(i64::MAX), to_the_end, self.len)
            }
            None => Range {
                at: 0,
                end: 0,
                to_the_end: false,
            },
        };
        let ask = Ask {
            request: Arc::new(Sent(request.retain())),
            cancel: Arc::new(AtomicBool::new(false)),
            range,
        };
        {
            let mut work = self.lock();
            // It may have ended since the first look: nobody would answer this one.
            if over(&work) {
                return false;
            }
            work.asks.push(ask);
        }
        self.changed.notify_all();
        true
    }

    /// AVFoundation let go of a request: a read for it ends now. On the loader's queue.
    fn leave(&self, request: &AnyObject) {
        if let Some(ask) = self.lock().asks.iter().find(|ask| ask.is_for(request)) {
            ask.cancel.store(true, Ordering::SeqCst);
        }
        self.changed.notify_all();
    }

    /// Waits for the worker's next step. The requests AVFoundation let go of are dropped on the way, without an answer.
    fn next(&self) -> Next {
        let mut work = self.lock();
        loop {
            if work.closed {
                return Next::Close(std::mem::take(&mut work.asks));
            }
            let (left, live): (Vec<Ask>, Vec<Ask>) = std::mem::take(&mut work.asks).into_iter().partition(Ask::left);
            work.asks = live;
            if !left.is_empty() {
                drop(work);
                drop(left);
                work = self.lock();
                continue;
            }
            let ranges: Vec<Range> = work.asks.iter().map(|ask| ask.range).collect();
            if let Some(at) = next_of(&ranges) {
                return Next::Serve(work.asks[at].clone());
            }
            work = self.changed.wait(work).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The next `read` bytes of this ask were handed over.
    fn moved(&self, ask: &Ask, read: usize) {
        let request = Retained::as_ptr(ask.request.get());
        if let Some(ask) = self.lock().asks.iter_mut().find(|ask| ask.is_for(request)) {
            let read = u64::try_from(read).unwrap_or(u64::MAX);
            ask.range.at = ask.range.at.saturating_add(read).min(ask.range.end);
        }
    }

    /// Takes this ask off the list.
    fn remove(&self, ask: &Ask) {
        let request = Retained::as_ptr(ask.request.get());
        // The caller's `ask` holds the request too, so nothing of AVFoundation's is freed under the lock.
        self.lock().asks.retain(|ask| !ask.is_for(request));
    }

    /// Waits before Beebeeb is asked again; a close, a new request or one let go of ends the wait.
    fn rest(&self) {
        let work = self.lock();
        if !work.closed {
            drop(
                self.changed
                    .wait_timeout(work, AWAY_AGAIN)
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }

    /// The worker gives up: what waits is answered with an error, and nothing more is taken.
    fn stop(&self, why: StreamStop) {
        let asks = {
            let mut work = self.lock();
            work.stopped = Some(why);
            std::mem::take(&mut work.asks)
        };
        self.changed.notify_all();
        for ask in &asks {
            fail(ask.request.get());
        }
    }
}

/// Whether a request was answered whole, or let go of, already: it takes no other end then.
fn is_over(request: &AnyObject) -> bool {
    // SAFETY: `-[AVAssetResourceLoadingRequest isFinished]` and `-isCancelled` return a BOOL.
    unsafe {
        let finished: bool = msg_send![request, isFinished];
        let cancelled: bool = msg_send![request, isCancelled];
        finished || cancelled
    }
}

/// Ends a request that has all its bytes.
fn finish(request: &AnyObject) {
    if !is_over(request) {
        // SAFETY: `-[AVAssetResourceLoadingRequest finishLoading]` takes nothing.
        let _: () = unsafe { msg_send![request, finishLoading] };
    }
}

/// Ends a request without its bytes.
fn fail(request: &AnyObject) {
    if !is_over(request) {
        let error = NSError::new(1, &NSString::from_str("BeebeebMedia"));
        // SAFETY: `-[AVAssetResourceLoadingRequest finishLoadingWithError:]` takes a nullable NSError.
        let _: () = unsafe { msg_send![request, finishLoadingWithError: &*error] };
    }
}

/// Hands a request its next bytes.
fn respond(request: &AnyObject, bytes: &[u8]) {
    let bytes = NSData::with_bytes(bytes);
    // SAFETY: a plain read of the loading request's data request; `-respondWithData:` takes an NSData.
    unsafe {
        let data: Option<Retained<AnyObject>> = msg_send![request, dataRequest];
        if let Some(data) = data {
            let _: () = msg_send![&*data, respondWithData: &*bytes];
        }
    }
}

/// The worker: reads a block for one request at a time and hands it over, until the stream is let go of or ends.
fn serve(shared: &Shared, bytes: &mut dyn StreamBytes, on_stop: &dyn Fn()) {
    // Since when Beebeeb is out of reach.
    let mut away: Option<Instant> = None;
    while autoreleasepool(|_| turn(shared, bytes, &mut away, on_stop)) {}
}

/// One step of [`serve`]. `false`: it was the last one.
fn turn(shared: &Shared, bytes: &mut dyn StreamBytes, away: &mut Option<Instant>, on_stop: &dyn Fn()) -> bool {
    let ask = match shared.next() {
        Next::Close(asks) => {
            for ask in &asks {
                fail(ask.request.get());
            }
            return false;
        }
        Next::Serve(ask) => ask,
    };
    let range = ask.range;
    if range.at == range.end {
        finish(ask.request.get());
        shared.remove(&ask);
        return true;
    }
    let why = match bytes.read_at(range.at, block_of(&range), &ask.cancel) {
        // No bytes where there are some: the same block would be asked for ever.
        Ok(read) if read.is_empty() => StreamStop::Ended,
        Ok(read) => {
            *away = None;
            if !ask.left() {
                respond(ask.request.get(), &read);
                shared.moved(&ask, read.len());
            }
            return true;
        }
        Err(StreamStop::Cancelled) => {
            shared.remove(&ask);
            return true;
        }
        Err(StreamStop::Unreachable) => {
            if away.get_or_insert_with(Instant::now).elapsed() < AWAY_LIMIT {
                shared.rest();
                return true;
            }
            StreamStop::Unreachable
        }
        Err(StreamStop::Ended) => StreamStop::Ended,
    };
    shared.stop(why);
    on_stop();
    false
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class has no `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "BeebeebMediaLoader"]
    #[ivars = Arc<Shared>]
    struct Loader;

    /// `AVAssetResourceLoaderDelegate`'s two methods, called on the stream's own queue.
    impl Loader {
        #[unsafe(method(resourceLoader:shouldWaitForLoadingOfRequestedResource:))]
        fn wants(&self, _loader: &AnyObject, request: &AnyObject) -> bool {
            self.ivars().take(request)
        }

        #[unsafe(method(resourceLoader:didCancelLoadingRequest:))]
        fn left(&self, _loader: &AnyObject, request: &AnyObject) {
            self.ivars().leave(request)
        }
    }
);

impl Loader {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }
}

/// A file AVFoundation plays from a [`StreamBytes`]. Dropped: every read for it ends, and its bytes are let go of.
pub(crate) struct Stream {
    asset: Sent<Retained<AnyObject>>,
    /// The loader holds its delegate weakly: it lives as long as the stream.
    _loader: Sent<Retained<Loader>>,
    _queue: Sent<Retained<AnyObject>>,
    shared: Arc<Shared>,
    key: PathBuf,
}

impl Stream {
    /// A stream of `bytes`, of the type `name`'s extension says. `on_stop` is called once, on the stream's own thread,
    /// when it stops by itself ([`Stream::stopped`] says why by then). `None`: an empty file, a type the system does
    /// not know, or no loader.
    pub(crate) fn open(name: &str, mut bytes: Box<dyn StreamBytes>, on_stop: Box<dyn Fn() + Send>) -> Option<Stream> {
        static NUMBER: AtomicU64 = AtomicU64::new(1);

        let len = bytes.len();
        if len == 0 {
            return None;
        }
        let kind = super::type_of(name)?;
        // SAFETY: `-[UTType identifier]` returns an NSString.
        let kind: Option<Retained<NSString>> = unsafe { msg_send![&*kind, identifier] };
        let shared = Arc::new(Shared {
            work: Mutex::default(),
            changed: Condvar::new(),
            len,
            kind: kind?.to_string(),
        });
        let class = AnyClass::get(c"AVURLAsset")?;
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let url = NSURL::URLWithString(&NSString::from_str(&format!("beebeeb-media://stream/{number}")))?;
        // SAFETY: a label that lives for ever and no attributes: a serial queue, which is ours to release (or null).
        let queue = unsafe {
            Retained::from_raw(dispatch_queue_create(
                c"io.beebeeb.media-stream".as_ptr(),
                std::ptr::null(),
            ))
        }?;
        let loader = Loader::new(Arc::clone(&shared));
        // SAFETY: `+[AVURLAsset URLAssetWithURL:options:]` takes an NSURL and a nullable NSDictionary.
        let asset: Option<Retained<AnyObject>> =
            unsafe { msg_send![class, URLAssetWithURL: &*url, options: Option::<&AnyObject>::None] };
        let asset = asset?;
        // SAFETY: `-[AVURLAsset resourceLoader]` returns its AVAssetResourceLoader, whose `-setDelegate:queue:` takes an
        // object with the delegate's methods (held weakly, kept in the stream) and a serial dispatch queue.
        unsafe {
            let resources: Option<Retained<AnyObject>> = msg_send![&*asset, resourceLoader];
            let _: () = msg_send![&*resources?, setDelegate: &*loader, queue: &*queue];
        }
        let stream = Stream {
            asset: Sent(asset),
            _loader: Sent(loader),
            _queue: Sent(queue),
            shared: Arc::clone(&shared),
            key: PathBuf::from(format!("beebeeb-media:{number}")),
        };
        std::thread::Builder::new()
            .name("media-stream".to_owned())
            .spawn(move || serve(&shared, &mut *bytes, &*on_stop))
            .ok()?;
        Some(stream)
    }

    /// What `macos_preview::place`, `showing` and `close` know it by. Not a file.
    pub(crate) fn key(&self) -> &Path {
        &self.key
    }

    /// Why the stream stopped by itself; `None` while it goes on.
    pub(crate) fn stopped(&self) -> Option<StreamStop> {
        self.shared.lock().stopped
    }

    pub(super) fn asset(&self) -> &AnyObject {
        self.asset.get()
    }

    /// Whether AVFoundation plays it, asked with the file's first bytes. It waits for them, so a worker asks: `false`
    /// off hand on the main thread, and when `cancel` is set, the stream stopped or it took too long.
    pub(crate) fn playable(&self, cancel: &AtomicBool) -> bool {
        if MainThreadMarker::new().is_some() {
            return false;
        }
        let key = NSString::from_str("playable");
        let (told, answer) = mpsc::channel::<()>();
        let block = RcBlock::new(move || {
            // Nobody waits any more: the answer is not needed.
            let _ = told.send(());
        });
        // SAFETY: `-[AVAsset loadValuesAsynchronouslyForKeys:completionHandler:]` takes an NSArray of NSString and a
        // block without arguments, which it copies and calls once, on a thread of its choice (a Sender is Send).
        let _: () = unsafe {
            msg_send![
                self.asset(),
                loadValuesAsynchronouslyForKeys: &*NSArray::from_retained_slice(std::slice::from_ref(&key)),
                completionHandler: &*block
            ]
        };
        let since = Instant::now();
        loop {
            match answer.recv_timeout(PLAYABLE_LOOK) {
                Ok(()) => break,
                Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if cancel.load(Ordering::SeqCst) || self.stopped().is_some() || since.elapsed() >= PLAYABLE_LIMIT {
                return false;
            }
        }
        /// `AVKeyValueStatusLoaded`.
        const LOADED: NSInteger = 2;
        // SAFETY: `-[AVAsset statusOfValueForKey:error:]` takes an NSString and a nullable place for an error and returns
        // an NSInteger; `-isPlayable` returns a BOOL, without waiting once the value is loaded.
        unsafe {
            let status: NSInteger =
                msg_send![self.asset(), statusOfValueForKey: &*key, error: std::ptr::null_mut::<*mut NSError>()];
            status == LOADED && msg_send![self.asset(), isPlayable]
        }
    }
}

impl Drop for Stream {
    /// It never waits for the worker: this may be the window's thread.
    fn drop(&mut self) {
        {
            let mut work = self.shared.lock();
            work.closed = true;
            for ask in &work.asks {
                ask.cancel.store(true, Ordering::SeqCst);
            }
        }
        self.shared.changed.notify_all();
        // SAFETY: `-[AVAsset cancelLoading]` takes nothing.
        let _: () = unsafe { msg_send![self.asset(), cancelLoading] };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn range(at: u64, end: u64, to_the_end: bool) -> Range {
        Range { at, end, to_the_end }
    }

    #[test]
    fn a_requests_range_stays_inside_the_file() {
        assert_eq!(range_of(10, 20, false, 100), range(10, 30, false));
        assert_eq!(range_of(90, 20, false, 100), range(90, 100, false));
        assert_eq!(range_of(150, 20, false, 100), range(100, 100, false));
        assert_eq!(range_of(40, 2, true, 100), range(40, 100, true));
        assert_eq!(range_of(-5, 20, false, 100), range(0, 20, false));
        assert_eq!(range_of(5, -20, false, 100), range(5, 5, false));
    }

    #[test]
    fn a_small_request_goes_first_and_then_the_newest() {
        assert_eq!(next_of(&[]), None);
        assert_eq!(next_of(&[range(90, 100, false), range(0, 100, true)]), Some(0));
        assert_eq!(next_of(&[range(0, 9, false), range(90, 100, false)]), Some(1));
        assert_eq!(next_of(&[range(0, 100, true), range(50, 100, true)]), Some(1));
    }

    #[test]
    fn the_last_block_ends_where_the_file_does() {
        let block = u64::from(BLOCK);
        assert_eq!(block_of(&range(0, 3 * block, true)), BLOCK);
        assert_eq!(block_of(&range(2 * block, 2 * block + 7, true)), 7);
        assert_eq!(block_of(&range(7, 7, false)), 0);
    }

    /// A file held in memory; `ends`: every read says the stream is over.
    struct Held {
        bytes: Vec<u8>,
        ends: bool,
    }

    impl StreamBytes for Held {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }

        fn read_at(&mut self, offset: u64, len: u32, _cancel: &AtomicBool) -> Result<Zeroizing<Vec<u8>>, StreamStop> {
            if self.ends {
                return Err(StreamStop::Ended);
            }
            let at = usize::try_from(offset).unwrap();
            Ok(Zeroizing::new(self.bytes[at..at + len as usize].to_vec()))
        }
    }

    /// The .mov fixture as a stream, and how often it said that it stopped.
    fn clip(ends: bool) -> (Stream, Arc<AtomicUsize>) {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../beebeeb-media-helper/tests/fixtures/hevc-main10.mov");
        let bytes = std::fs::read(file).unwrap();
        let stops = Arc::new(AtomicUsize::new(0));
        let told = Arc::clone(&stops);
        let on_stop = Box::new(move || {
            told.fetch_add(1, Ordering::SeqCst);
        });
        let stream = Stream::open("clip.mov", Box::new(Held { bytes, ends }), on_stop).expect("a stream");
        (stream, stops)
    }

    #[test]
    fn avfoundation_plays_a_mov_from_the_streams_bytes() {
        let (stream, stops) = clip(false);
        assert!(stream.playable(&AtomicBool::new(false)));
        assert_eq!(stream.stopped(), None);
        assert_eq!(stops.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_stream_whose_bytes_ended_does_not_play_and_says_so_once() {
        let (stream, stops) = clip(true);
        assert!(!stream.playable(&AtomicBool::new(false)));
        assert_eq!(stream.stopped(), Some(StreamStop::Ended));
        let since = Instant::now();
        while stops.load(Ordering::SeqCst) == 0 && since.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_empty_file_and_an_unknown_type_are_no_stream() {
        let held = |bytes: &[u8]| {
            Box::new(Held {
                bytes: bytes.to_vec(),
                ends: false,
            })
        };
        assert!(Stream::open("clip.mov", held(b""), Box::new(|| {})).is_none());
        assert!(Stream::open("thing.xyz", held(b"invented"), Box::new(|| {})).is_none());
    }
}
