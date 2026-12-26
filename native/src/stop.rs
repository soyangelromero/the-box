//! Cancellation flag that sleeping threads can wait on without polling.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Slice used only when the kernel refuses to create an eventfd.
const FALLBACK_SLICE: Duration = Duration::from_millis(25);

/// One-way stop signal. Setting it wakes every waiter at once, because the
/// eventfd is written once and never drained.
pub struct StopFlag {
    set: AtomicBool,
    wake: Option<OwnedFd>,
}

impl StopFlag {
    pub fn new() -> Self {
        // SAFETY: eventfd returns either -1 or a new descriptor we now own.
        let wake = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
        };
        Self {
            set: AtomicBool::new(false),
            wake,
        }
    }

    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.set.store(true, Ordering::SeqCst);
        if let Some(wake) = &self.wake {
            let one = 1u64.to_ne_bytes();
            // SAFETY: the descriptor is open and the buffer is 8 bytes long.
            unsafe {
                let _ = libc::write(wake.as_raw_fd(), one.as_ptr().cast(), one.len());
            }
        }
    }

    /// Descriptor that becomes readable once the flag is set.
    pub fn wake_fd(&self) -> Option<RawFd> {
        self.wake.as_ref().map(AsRawFd::as_raw_fd)
    }

    /// Sleeps for up to `duration`; returns `true` as soon as the flag is set.
    pub fn wait(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        while !self.is_set() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            match self.wake_fd() {
                Some(fd) => {
                    let mut fds = [readable(fd)];
                    poll(&mut fds, remaining);
                }
                None => thread::sleep(remaining.min(FALLBACK_SLICE)),
            }
        }
        true
    }
}

pub fn readable(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// `poll(2)` with a rounded-up timeout; interruptions count as a wake-up.
pub fn poll(fds: &mut [libc::pollfd], timeout: Duration) {
    let millis = timeout.as_micros().div_ceil(1000);
    let millis = i32::try_from(millis).unwrap_or(i32::MAX);
    // SAFETY: `fds` is a valid, exclusively borrowed slice.
    unsafe {
        libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn wait_expires_when_nobody_stops() {
        let flag = StopFlag::new();
        let started = Instant::now();
        assert!(!flag.wait(Duration::from_millis(30)));
        assert!(started.elapsed() >= Duration::from_millis(30));
        assert!(!flag.is_set());
    }

    #[test]
    fn stop_wakes_every_waiter_at_once() {
        let flag = Arc::new(StopFlag::new());
        let started = Instant::now();
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let flag = Arc::clone(&flag);
                thread::spawn(move || flag.wait(Duration::from_secs(20)))
            })
            .collect();
        thread::sleep(Duration::from_millis(20));
        flag.stop();
        for waiter in waiters {
            assert!(waiter.join().unwrap());
        }
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(flag.wait(Duration::from_secs(20)));
    }
}
