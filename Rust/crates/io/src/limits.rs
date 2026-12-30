use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

#[derive(Clone, Copy, Debug)]
pub struct Capacity {
    pub cores: usize,
    pub available: u64,
}
impl Capacity {
    pub fn current() -> Self {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: dwLength matches the live output structure.
        let available = if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
            status.ullAvailPhys
        } else {
            256 << 20
        };
        Self {
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            available,
        }
    }
    fn network(self) -> usize {
        (self.cores * 8)
            .min((self.available / (32 << 20)) as usize)
            .clamp(2, 64)
    }
}

struct State {
    active: usize,
    limit: usize,
    idle: bool,
    since: Instant,
    bytes: u64,
    last: f64,
}
struct Budget {
    state: Mutex<State>,
    changed: Notify,
    cpu: Arc<Semaphore>,
    disks: Arc<Semaphore>,
}
#[derive(Clone)]
pub struct Limits(Arc<Budget>);
impl Default for Limits {
    fn default() -> Self {
        Self::new(Capacity::current())
    }
}
impl Limits {
    pub fn new(c: Capacity) -> Self {
        let cpu = c
            .cores
            .saturating_sub(1)
            .min((c.available / (64 << 20)) as usize)
            .clamp(1, 12);
        Self(Arc::new(Budget {
            state: Mutex::new(State {
                active: 0,
                limit: c.network().min(8),
                idle: false,
                since: Instant::now(),
                bytes: 0,
                last: 0.,
            }),
            changed: Notify::new(),
            cpu: Arc::new(Semaphore::new(cpu)),
            disks: Arc::new(Semaphore::new(cpu.min(4))),
        }))
    }
    pub fn set_playing(&self, playing: bool) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).idle = playing;
        self.0.changed.notify_waiters();
    }
    pub async fn cpu(&self) -> OwnedSemaphorePermit {
        self.0
            .cpu
            .clone()
            .acquire_owned()
            .await
            .expect("private pool")
    }
    pub async fn disk(&self) -> OwnedSemaphorePermit {
        self.0
            .disks
            .clone()
            .acquire_owned()
            .await
            .expect("private pool")
    }
    pub(crate) async fn network(&self) -> Slot {
        loop {
            let changed = self.0.changed.notified();
            {
                let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                if s.active < if s.idle { 2 } else { s.limit } {
                    s.active += 1;
                    return Slot {
                        limits: self.clone(),
                        bytes: 0,
                        congested: false,
                    };
                }
            }
            changed.await;
        }
    }
    pub fn width(&self) -> usize {
        let s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.idle { 2 } else { s.limit }
    }
}
pub(crate) struct Slot {
    pub limits: Limits,
    pub bytes: u64,
    pub congested: bool,
}
impl Drop for Slot {
    fn drop(&mut self) {
        let budget = &self.limits.0;
        let mut s = budget.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active -= 1;
        s.bytes = s.bytes.saturating_add(self.bytes);
        let elapsed = s.since.elapsed();
        if self.congested {
            s.limit = (s.limit / 2).max(2);
            s.since = Instant::now();
            s.bytes = 0;
        } else if !s.idle && elapsed >= Duration::from_millis(900) {
            let rate = s.bytes as f64 / elapsed.as_secs_f64();
            if rate > 1.03 * s.last && s.active + 1 >= s.limit {
                s.limit += 1;
            } else if s.last > 0. && rate < 0.65 * s.last {
                s.limit = (s.limit * 3 / 4).max(2);
            }
            s.limit = s.limit.min(Capacity::current().network());
            s.last = if s.last == 0. {
                rate
            } else {
                s.last * 0.6 + rate * 0.4
            };
            s.since = Instant::now();
            s.bytes = 0;
        }
        drop(s);
        budget.changed.notify_waiters();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn throttles_new_requests_without_cancelling_live_ones() {
        let limits = Limits::new(Capacity {
            cores: 8,
            available: 1 << 30,
        });
        let mut slot = limits.network().await;
        slot.congested = true;
        drop(slot);
        assert_eq!(limits.width(), 4);
        limits.set_playing(true);
        let (s, t) = (limits.network().await, limits.network().await);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), limits.network())
                .await
                .is_err()
        );
        drop(s);
        let _next = limits.network().await;
        drop(t);
        limits.set_playing(false);
        assert_eq!(limits.width(), 4);
    }
}
