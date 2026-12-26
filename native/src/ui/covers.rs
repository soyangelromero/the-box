//! Background cover art loader for `the-box-native`.
//!
//! Worker threads download, validate and decode poster art off the GTK thread,
//! cache it on disk under an FNV-1a 64-bit key, and report every outcome back so
//! the UI can always clear its in-flight state.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use gtk4::{gdk, glib};

const COVER_WORKERS: usize = 4;
const COVER_QUEUE_CAP: usize = 256;
const COVER_MAX_BYTES: usize = 6 * 1024 * 1024;
const COVER_CACHE_MAX_BYTES: u64 = 160 * 1024 * 1024;
const COVER_PRUNE_INTERVAL: u64 = 32;
const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
const STOP_WAIT: Duration = Duration::from_millis(500);
const RETRY_BACKOFF: Duration = Duration::from_millis(250);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static DISK_WRITES: AtomicU64 = AtomicU64::new(0);

/// A request to load (or serve from disk cache) a cover image.
#[derive(Debug, Clone)]
pub struct CoverRequest {
    pub generation: u64,
    pub url: String,
    pub fallback: Option<String>,
    pub priority: u8,
}

/// Outcome of a cover request, always delivered to the UI thread unless the
/// request was cancelled.
#[derive(Debug)]
pub struct CoverResult {
    pub generation: u64,
    pub url: String,
    pub result: Result<gdk::Texture, String>,
}

struct QueueState {
    pending: VecDeque<CoverRequest>,
    in_flight: HashSet<(u64, String)>,
    min_generation: u64,
    stopping: bool,
}

impl QueueState {
    fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            in_flight: HashSet::new(),
            min_generation: 0,
            stopping: false,
        }
    }

    /// Queues a request and returns the entry evicted to make room, if any.
    fn enqueue(&mut self, request: CoverRequest) -> Option<CoverRequest> {
        if self.stopping || request.generation < self.min_generation {
            return None;
        }
        let key = (request.generation, request.url.clone());
        if self.in_flight.contains(&key) {
            if let Some(queued) = self
                .pending
                .iter_mut()
                .find(|queued| queued.generation == request.generation && queued.url == request.url)
            {
                queued.priority = queued.priority.max(request.priority);
            }
            return None;
        }
        let mut evicted = None;
        if self.pending.len() >= COVER_QUEUE_CAP {
            if let Some(index) = self.eviction_index() {
                evicted = self.pending.remove(index);
                if let Some(entry) = &evicted {
                    self.in_flight
                        .remove(&(entry.generation, entry.url.clone()));
                }
            }
        }
        self.in_flight.insert(key);
        self.pending.push_back(request);
        evicted
    }

    /// Drops a request nobody has started on. Returns `false` when there is none
    /// or something more pressing than `priority` also wants it.
    fn withdraw(&mut self, url: &str, priority: u8) -> bool {
        let index = self
            .pending
            .iter()
            .position(|queued| queued.url == url && queued.priority <= priority);
        let Some(request) = index.and_then(|index| self.pending.remove(index)) else {
            return false;
        };
        self.in_flight.remove(&(request.generation, request.url));
        true
    }

    /// Lowest priority wins eviction; ties go to the oldest entry.
    fn eviction_index(&self) -> Option<usize> {
        let mut candidate: Option<(usize, u8)> = None;
        for (index, request) in self.pending.iter().enumerate() {
            match candidate {
                Some((_, priority)) if request.priority >= priority => {}
                _ => candidate = Some((index, request.priority)),
            }
        }
        candidate.map(|(index, _)| index)
    }

    /// Highest priority is dequeued first; ties go to the oldest entry.
    fn next_index(&self) -> Option<usize> {
        let mut candidate: Option<(usize, u8)> = None;
        for (index, request) in self.pending.iter().enumerate() {
            match candidate {
                Some((_, priority)) if request.priority <= priority => {}
                _ => candidate = Some((index, request.priority)),
            }
        }
        candidate.map(|(index, _)| index)
    }

    fn pop_next(&mut self) -> Option<CoverRequest> {
        let index = self.next_index()?;
        self.pending.remove(index)
    }

    fn cancel_before(&mut self, generation: u64) {
        if generation > self.min_generation {
            self.min_generation = generation;
        }
        let threshold = self.min_generation;
        self.in_flight.retain(|(gen, _)| *gen >= threshold);
        self.pending
            .retain(|request| request.generation >= threshold);
    }
}

/// Thread-safe cover art loader with bounded priority queue and disk cache.
pub struct CoverLoader {
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    handles: Mutex<Vec<JoinHandle<()>>>,
    tx: Sender<CoverResult>,
    /// Called from any thread once a result is waiting in the channel.
    wake: fn(),
}

impl CoverLoader {
    pub fn new(tx: Sender<CoverResult>, wake: fn()) -> Self {
        let queue = Arc::new((Mutex::new(QueueState::new()), Condvar::new()));
        let cache_dir = cover_cache_dir();
        // Clones share connections and the parsed certificate store.
        let agent = build_cover_agent();
        let mut handles = Vec::with_capacity(COVER_WORKERS);
        for worker_idx in 0..COVER_WORKERS {
            let worker_queue = Arc::clone(&queue);
            let worker_tx = tx.clone();
            let worker_dir = cache_dir.clone();
            let worker_agent = agent.clone();
            let handle = thread::Builder::new()
                .name(format!("cover-loader-{worker_idx}"))
                .spawn(move || {
                    worker_loop(worker_queue, worker_agent, worker_tx, wake, worker_dir)
                });
            if let Ok(handle) = handle {
                handles.push(handle);
            }
        }
        Self {
            queue,
            handles: Mutex::new(handles),
            tx,
            wake,
        }
    }

    pub fn enqueue(&self, request: CoverRequest) {
        let (lock, cvar) = &*self.queue;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let evicted = state.enqueue(request);
        cvar.notify_one();
        drop(state);
        if let Some(evicted) = evicted {
            let _ = self.tx.send(CoverResult {
                generation: evicted.generation,
                url: evicted.url,
                result: Err("evicted".into()),
            });
            (self.wake)();
        }
    }

    pub fn withdraw(&self, url: &str, priority: u8) -> bool {
        let (lock, _) = &*self.queue;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.withdraw(url, priority)
    }

    pub fn cancel_before(&self, generation: u64) {
        let (lock, _) = &*self.queue;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.cancel_before(generation);
    }

    pub fn stop(&self) {
        {
            let (lock, cvar) = &*self.queue;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.stopping = true;
            state.pending.clear();
            state.in_flight.clear();
            cvar.notify_all();
        }
        let handles = {
            let mut guard = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        // Workers may sit in a slow download; detach rather than freeze closing.
        let deadline = std::time::Instant::now() + STOP_WAIT;
        for handle in handles {
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for CoverLoader {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    agent: ureq::Agent,
    tx: Sender<CoverResult>,
    wake: fn(),
    cache_dir: PathBuf,
) {
    loop {
        let request = {
            let (lock, cvar) = &*queue;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if state.stopping {
                    return;
                }
                if let Some(request) = state.pop_next() {
                    if request.generation < state.min_generation {
                        state.in_flight.remove(&(request.generation, request.url));
                        continue;
                    }
                    break request;
                }
                state = cvar.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };

        let key = (request.generation, request.url.clone());
        let result = load_cover(&agent, &cache_dir, &request);
        let cancelled = {
            let (lock, _) = &*queue;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.in_flight.remove(&key);
            state.stopping || request.generation < state.min_generation
        };
        if cancelled {
            continue;
        }
        let _ = tx.send(CoverResult {
            generation: request.generation,
            url: request.url,
            result,
        });
        wake();
    }
}

fn build_cover_agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .build();
    ureq::config::Config::builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .http_status_as_error(false)
        .tls_config(tls)
        .build()
        .new_agent()
}

/// Returns true when `bytes` has a recognized image signature and a size in
/// `1..=6 MiB`.
pub fn is_valid_image_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > COVER_MAX_BYTES {
        return false;
    }
    let is_jpeg = bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
    let is_png = bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    let is_webp =
        bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]);
    let is_gif = bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a");
    is_jpeg || is_png || is_webp || is_gif
}

fn cover_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("the-box-native")
        .join("covers")
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn cover_cache_path(cache_dir: &Path, url: &str) -> PathBuf {
    cache_dir.join(format!("{:016x}.img", fnv1a_64(url)))
}

fn read_cached_cover(cache_dir: &Path, url: &str) -> Option<Vec<u8>> {
    let path = cover_cache_path(cache_dir, url);
    let bytes = std::fs::read(&path).ok()?;
    if is_valid_image_bytes(&bytes) {
        Some(bytes)
    } else {
        let _ = std::fs::remove_file(&path);
        None
    }
}

fn write_cached_cover(cache_dir: &Path, url: &str, bytes: &[u8]) {
    if !is_valid_image_bytes(bytes) {
        return;
    }
    if std::fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let final_path = cover_cache_path(cache_dir, url);
    let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cache_dir.join(format!(
        ".{:016x}.{}.{}.tmp",
        fnv1a_64(url),
        std::process::id(),
        sequence
    ));
    if std::fs::write(&tmp_path, bytes).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    }
    if std::fs::rename(&tmp_path, &final_path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    }
    if DISK_WRITES
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(COVER_PRUNE_INTERVAL)
    {
        prune_cover_cache(cache_dir);
    }
}

fn prune_cover_cache(cache_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("img") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let len = metadata.len();
        total = total.saturating_add(len);
        files.push((modified, len, path));
    }
    if total <= COVER_CACHE_MAX_BYTES {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    for (_, len, path) in files {
        if total <= COVER_CACHE_MAX_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

fn fetch_cover_once(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let mut response = agent
        .get(url)
        .header("Accept", "image/jpeg,image/png")
        .call()
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP status {status}"));
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(COVER_MAX_BYTES as u64)
        .read_to_vec()
        .map_err(|err| format!("failed to read body: {err}"))?;
    if !is_valid_image_bytes(&bytes) {
        return Err("response was not a valid image".to_string());
    }
    Ok(bytes)
}

fn fetch_cover_with_retry(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    match fetch_cover_once(agent, url) {
        Ok(bytes) => Ok(bytes),
        Err(first_error) => {
            thread::sleep(RETRY_BACKOFF);
            fetch_cover_once(agent, url)
                .map_err(|retry_error| format!("{retry_error} (first attempt: {first_error})"))
        }
    }
}

fn decode_cover(data: &glib::Bytes) -> Result<gdk::Texture, String> {
    gdk::Texture::from_bytes(data).map_err(|err| format!("failed to decode image: {err}"))
}

/// Serves a decodable cached cover, otherwise downloads one. Bytes reach the
/// disk cache only after they decode, and a corrupt cache file is replaced.
fn load_cover_from_source(
    agent: &ureq::Agent,
    cache_dir: &Path,
    url: &str,
) -> Result<gdk::Texture, String> {
    if let Some(bytes) = read_cached_cover(cache_dir, url) {
        match decode_cover(&glib::Bytes::from_owned(bytes)) {
            Ok(texture) => return Ok(texture),
            Err(_) => {
                let _ = std::fs::remove_file(cover_cache_path(cache_dir, url));
            }
        }
    }
    let data = glib::Bytes::from_owned(fetch_cover_with_retry(agent, url)?);
    let texture = decode_cover(&data)?;
    write_cached_cover(cache_dir, url, &data);
    Ok(texture)
}

fn load_cover(
    agent: &ureq::Agent,
    cache_dir: &Path,
    request: &CoverRequest,
) -> Result<gdk::Texture, String> {
    let primary_error = match load_cover_from_source(agent, cache_dir, &request.url) {
        Ok(texture) => return Ok(texture),
        Err(err) => err,
    };
    if let Some(fallback) = request
        .fallback
        .as_deref()
        .filter(|fallback| !fallback.is_empty() && *fallback != request.url)
    {
        return load_cover_from_source(agent, cache_dir, fallback).map_err(|fallback_error| {
            format!("primary: {primary_error}; fallback: {fallback_error}")
        });
    }
    Err(primary_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn request(generation: u64, url: &str, priority: u8) -> CoverRequest {
        CoverRequest {
            generation,
            url: url.to_string(),
            fallback: None,
            priority,
        }
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "the-box-native-{label}-{}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn validates_image_signatures_and_rejects_non_images() {
        assert!(is_valid_image_bytes(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(is_valid_image_bytes(&[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00
        ]));
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0, 0, 0, 0]);
        webp.extend_from_slice(b"WEBP");
        assert!(is_valid_image_bytes(&webp));
        assert!(is_valid_image_bytes(b"GIF87a\x00"));
        assert!(is_valid_image_bytes(b"GIF89a\x00"));

        assert!(!is_valid_image_bytes(b""));
        assert!(!is_valid_image_bytes(b"<html><body>nope</body></html>"));
        assert!(!is_valid_image_bytes(b"{\"error\":\"not found\"}"));
        assert!(!is_valid_image_bytes(b"not an image at all"));
        let mut oversized = vec![0xFF, 0xD8, 0xFF];
        oversized.resize(COVER_MAX_BYTES + 1, 0);
        assert!(!is_valid_image_bytes(&oversized));
    }

    #[test]
    fn covers_off_screen_are_withdrawn_unless_wanted_elsewhere() {
        let mut state = QueueState::new();
        let _ = state.enqueue(request(0, "library", 1));
        let _ = state.enqueue(request(0, "home", 2));
        assert!(state.withdraw("library", 1));
        assert!(!state.withdraw("library", 1));
        assert!(!state.withdraw("home", 1));
        // It can be asked for again, but not taken back once under way.
        let _ = state.enqueue(request(0, "library", 1));
        assert_eq!(state.pop_next().unwrap().url, "home");
        assert_eq!(state.pop_next().unwrap().url, "library");
        assert!(!state.withdraw("library", 1));
    }

    #[test]
    fn corrupt_cached_file_is_rejected_and_deleted() {
        let cache_dir = unique_temp_dir("corrupt-cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let url = "https://example.test/corrupt-cover.jpg";
        let path = cover_cache_path(&cache_dir, url);
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".img"));
        std::fs::write(&path, b"<html>corrupt cache</html>").unwrap();

        assert!(read_cached_cover(&cache_dir, url).is_none());
        assert!(!path.exists());

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn cancel_before_drops_stale_queued_requests() {
        let mut state = QueueState::new();
        state.enqueue(request(1, "https://example.test/one.jpg", 5));
        state.enqueue(request(2, "https://example.test/two.jpg", 5));
        state.enqueue(request(1, "https://example.test/three.jpg", 5));
        state.enqueue(request(3, "https://example.test/four.jpg", 5));

        state.cancel_before(2);

        assert_eq!(state.min_generation, 2);
        let remaining: Vec<u64> = state.pending.iter().map(|r| r.generation).collect();
        assert_eq!(remaining, vec![2, 3]);
        assert!(state.in_flight.iter().all(|(gen, _)| *gen >= 2));

        state.enqueue(request(1, "https://example.test/stale.jpg", 9));
        assert_eq!(state.pending.len(), 2);
    }

    #[test]
    fn highest_priority_is_dequeued_first() {
        let mut state = QueueState::new();
        state.enqueue(request(1, "low", 1));
        state.enqueue(request(1, "high-old", 9));
        state.enqueue(request(1, "mid", 5));
        state.enqueue(request(1, "high-new", 9));

        assert_eq!(state.pop_next().unwrap().url, "high-old");
        assert_eq!(state.pop_next().unwrap().url, "high-new");
        assert_eq!(state.pop_next().unwrap().url, "mid");
        assert_eq!(state.pop_next().unwrap().url, "low");
        assert!(state.pop_next().is_none());
    }

    #[test]
    fn duplicate_requests_are_deduplicated() {
        let mut state = QueueState::new();
        state.enqueue(request(4, "https://example.test/cover.png", 5));
        state.enqueue(request(4, "https://example.test/cover.png", 8));
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.in_flight.len(), 1);
        assert_eq!(state.pending.front().unwrap().priority, 8);
    }

    #[test]
    fn bounded_queue_evicts_lowest_priority_oldest_entry() {
        let mut state = QueueState::new();
        state.enqueue(request(1, "low-old", 1));
        for idx in 0..(COVER_QUEUE_CAP - 1) {
            state.enqueue(request(1, &format!("normal-{idx}"), 5));
        }
        assert_eq!(state.pending.len(), COVER_QUEUE_CAP);
        state.enqueue(request(1, "incoming", 7));

        assert_eq!(state.pending.len(), COVER_QUEUE_CAP);
        assert!(!state.pending.iter().any(|req| req.url == "low-old"));
        assert!(state.pending.iter().any(|req| req.url == "incoming"));
        assert!(!state.in_flight.contains(&(1, "low-old".to_string())));
    }

    #[test]
    fn stop_exits_cleanly_when_workers_are_idle() {
        let (tx, rx) = mpsc::channel();
        let loader = CoverLoader::new(tx, || {});
        thread::sleep(Duration::from_millis(20));
        let started = std::time::Instant::now();
        loader.stop();
        assert!(started.elapsed() < Duration::from_secs(5));
        loader.stop();
        assert!(rx.try_recv().is_err());
        assert!(loader.handles.lock().unwrap().is_empty());
        assert!(cover_cache_dir().ends_with("covers"));
    }

    #[test]
    fn evicted_request_is_reported() {
        let mut state = QueueState::new();
        assert!(state.enqueue(request(1, "low-old", 1)).is_none());
        for idx in 0..(COVER_QUEUE_CAP - 1) {
            assert!(state
                .enqueue(request(1, &format!("normal-{idx}"), 5))
                .is_none());
        }
        let evicted = state.enqueue(request(1, "incoming", 7)).unwrap();
        assert_eq!(evicted.url, "low-old");
        assert_eq!(evicted.generation, 1);
    }

    #[test]
    fn duplicate_request_raises_priority() {
        let mut state = QueueState::new();
        state.enqueue(request(1, "cover", 1));
        state.enqueue(request(1, "cover", 2));
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.pending.front().unwrap().priority, 2);
        state.enqueue(request(1, "cover", 0));
        assert_eq!(state.pending.front().unwrap().priority, 2);
    }
}
