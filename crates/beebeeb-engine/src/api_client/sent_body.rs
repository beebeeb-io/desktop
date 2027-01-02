//! The body of a piece that is sent, told as it leaves, and the watch that says when the line stopped taking it.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;

/// Who wants to know what left. Every byte that was told with `left` and did not arrive is told back with `back`.
pub(crate) trait Sending: Send + Sync {
    fn left(&self, bytes: u64);
    fn back(&self, bytes: u64);
}

/// How much is handed to the connection at a time.
const SLICE: usize = 64 * 1024;
/// How long the line may take nothing before the request is given up: a slow line takes a slice every few seconds.
const STALL: Duration = if cfg!(any(test, feature = "test-support")) {
    Duration::from_secs(15)
} else {
    Duration::from_secs(60)
};
const LOOK: Duration = if cfg!(any(test, feature = "test-support")) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(1)
};

/// The line took nothing of the file for a while.
#[derive(Debug)]
pub(crate) struct LineStalled;

impl std::fmt::Display for LineStalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the connection stopped taking the file")
    }
}

impl std::error::Error for LineStalled {}

/// Whether `error` is a request given up because its line stood still.
pub(crate) fn line_stalled(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
            .is_some_and(|inner| inner.is::<LineStalled>())
    })
}

/// What left of one request.
pub(super) struct Moved {
    to: Option<Arc<dyn Sending>>,
    counted: AtomicU64,
    /// The last time the connection took a slice; `None` until it took the first.
    last: Mutex<Option<Instant>>,
    is_all_out: AtomicBool,
}

impl Moved {
    pub(super) fn new(to: Option<Arc<dyn Sending>>) -> Arc<Self> {
        Arc::new(Self {
            to,
            counted: AtomicU64::new(0),
            last: Mutex::new(None),
            is_all_out: AtomicBool::new(false),
        })
    }

    /// The body of an attempt. What an attempt before it counted is told back first.
    pub(super) fn body(self: &Arc<Self>, data: Bytes) -> reqwest::Body {
        self.over();
        self.is_all_out.store(data.is_empty(), Ordering::Relaxed);
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
        reqwest::Body::wrap(SentBody {
            data,
            moved: self.clone(),
        })
    }

    fn took(&self, bytes: usize, is_last: bool) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        if is_last {
            self.is_all_out.store(true, Ordering::Relaxed);
        }
        self.counted.fetch_add(bytes as u64, Ordering::Relaxed);
        if let Some(to) = &self.to {
            to.left(bytes as u64);
        }
    }

    /// The attempt is over, however it ended: what it counted is told back. The caller counts a piece that arrived.
    pub(super) fn over(&self) {
        let counted = self.counted.swap(0, Ordering::Relaxed);
        if counted > 0
            && let Some(to) = &self.to
        {
            to.back(counted);
        }
    }

    /// Ends when the line took nothing for [`STALL`] while there was something left to take.
    pub(super) async fn stalls(&self) {
        loop {
            tokio::time::sleep(LOOK).await;
            let last = *self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if !self.is_all_out.load(Ordering::Relaxed) && last.is_some_and(|at| at.elapsed() >= STALL) {
                return;
            }
        }
    }
}

/// A request that is dropped in the middle (the lanes stop, the app quits) tells back what it counted.
pub(super) struct OverAtEnd(pub(super) Arc<Moved>);

impl Drop for OverAtEnd {
    fn drop(&mut self) {
        self.0.over();
    }
}

struct SentBody {
    data: Bytes,
    moved: Arc<Moved>,
}

impl http_body::Body for SentBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        if self.data.is_empty() {
            return Poll::Ready(None);
        }
        let take = self.data.len().min(SLICE);
        let slice = self.data.split_to(take);
        self.moved.took(take, self.data.is_empty());
        Poll::Ready(Some(Ok(http_body::Frame::data(slice))))
    }

    fn is_end_stream(&self) -> bool {
        self.data.is_empty()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.data.len() as u64)
    }
}
