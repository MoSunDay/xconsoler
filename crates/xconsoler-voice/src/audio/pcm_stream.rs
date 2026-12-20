//! In-process PCM audio stream for native host capture or deterministic tests.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const WAIT_TICK: Duration = Duration::from_millis(50);

struct Queue {
    chunks: VecDeque<Vec<u8>>,
    closed: bool,
    error: Option<String>,
}

/// Producer handle held by the host runtime (thread-safe, cloneable).
#[derive(Clone)]
pub struct PcmFeed {
    inner: Arc<(Mutex<Queue>, Condvar)>,
}

/// Consumer handle moved into the capture worker thread.
pub struct PcmReader {
    inner: Arc<(Mutex<Queue>, Condvar)>,
}

/// Creates a connected `(feed, reader)` pair for one voice session.
pub fn channel() -> (PcmFeed, PcmReader) {
    let inner = Arc::new((
        Mutex::new(Queue {
            chunks: VecDeque::new(),
            closed: false,
            error: None,
        }),
        Condvar::new(),
    ));
    (
        PcmFeed {
            inner: Arc::clone(&inner),
        },
        PcmReader { inner },
    )
}

/// Appends raw PCM bytes from the host callback. Returns `false` once closed.
pub fn push(feed: &PcmFeed, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let (lock, cvar) = &*feed.inner;
    let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    if queue.closed {
        return false;
    }
    queue.chunks.push_back(bytes.to_vec());
    cvar.notify_one();
    true
}

/// Signals normal end-of-stream.
pub fn close(feed: &PcmFeed) {
    let (lock, cvar) = &*feed.inner;
    let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    queue.closed = true;
    cvar.notify_all();
}

/// Signals a host capture failure.
pub fn fail(feed: &PcmFeed, message: String) {
    let (lock, cvar) = &*feed.inner;
    let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    if queue.error.is_none() {
        queue.error = Some(message);
    }
    queue.closed = true;
    cvar.notify_all();
}

/// Reads a single pushed chunk with `timeout`, returning `Ok(Some(chunk))`
/// (empty vec on timeout), `Ok(None)` on clean close / `should_stop`, or `Err`.
pub fn read_chunk(
    reader: &mut PcmReader,
    timeout: Duration,
    should_stop: Option<&dyn Fn() -> bool>,
) -> Result<Option<Vec<u8>>, String> {
    let (lock, cvar) = &*reader.inner;
    if should_stop.is_some_and(|check| check()) {
        close_from_reader(lock, cvar);
        return Ok(None);
    }
    let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    if queue.chunks.is_empty() && !queue.closed {
        let (guard, _) = cvar
            .wait_timeout(queue, timeout.min(WAIT_TICK))
            .unwrap_or_else(|e| e.into_inner());
        queue = guard;
    }
    if let Some(chunk) = queue.chunks.pop_front() {
        return Ok(Some(chunk));
    }
    if let Some(err) = queue.error.take() {
        return Err(err);
    }
    if queue.closed || should_stop.is_some_and(|check| check()) {
        queue.closed = true;
        cvar.notify_all();
        return Ok(None);
    }
    Ok(Some(Vec::new()))
}

fn close_from_reader(lock: &Mutex<Queue>, cvar: &Condvar) {
    let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    queue.closed = true;
    cvar.notify_all();
}
