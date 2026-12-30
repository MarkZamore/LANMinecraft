use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

/// Ask the volume that contains the game. This also handles mount points
/// where the root drive letter describes a different physical disk.
fn seek_penalty(path: &std::path::Path) -> Option<bool> {
    use std::os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::AsRawHandle,
    };
    use windows_sys::Win32::{
        Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW},
        System::{IO::DeviceIoControl, Ioctl::*},
    };
    let name: Vec<_> = std::path::absolute(path)
        .ok()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut mount = vec![0u16; 32768];
    let mut volume = [0u16; 64];
    // SAFETY: Both Win32 calls take a terminated string and a counted output buffer.
    if unsafe { GetVolumePathNameW(name.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } == 0
        || unsafe {
            GetVolumeNameForVolumeMountPointW(
                mount.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            )
        } == 0
    {
        return None;
    }
    let n = volume.iter().position(|&v| v == 0)?;
    let dev = std::ffi::OsString::from_wide(volume[..n].strip_suffix(&[92])?);
    // Zero desired access. No raw reads or elevation, including on removable drives.
    let h = std::fs::OpenOptions::new().access_mode(0).open(dev).ok()?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut descriptor = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let len = size_of_val(&descriptor) as u32;
    let mut written = 0;
    // SAFETY: The handle lives through the synchronous request. Input and
    // output point to distinct buffers matching the documented structures.
    let success = unsafe {
        DeviceIoControl(
            h.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            std::ptr::from_ref(&query).cast(),
            size_of_val(&query) as u32,
            std::ptr::from_mut(&mut descriptor).cast(),
            len,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    (success != 0 && written >= len && descriptor.Size >= len)
        .then_some(descriptor.IncursSeekPenalty)
}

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
    paused: Option<Instant>,
    bytes: u64,
    last: f64,
}
struct Budget {
    adaptive: bool,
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
        Self::adaptive(c, None)
    }
    pub fn for_path(path: &std::path::Path) -> Self {
        Self::adaptive(Capacity::current(), seek_penalty(path))
    }
    fn adaptive(c: Capacity, seek: Option<bool>) -> Self {
        let cpu = c
            .cores
            .saturating_sub(1)
            .min((c.available / (64 << 20)) as usize)
            .clamp(1, 12);
        let disk = match seek {
            Some(true) => 1,
            Some(false) => 4,
            None => 2,
        };
        Self::create(c.network().min(8), cpu, cpu.min(disk), true)
    }
    /// Fixed budgets for reproducible A/B preparation tests.
    pub fn fixed(network: usize, cpu: usize, disk: usize) -> Self {
        Self::create(
            network.clamp(1, 64),
            cpu.clamp(1, 64),
            disk.clamp(1, 16),
            false,
        )
    }
    fn create(network: usize, cpu: usize, disk: usize, adaptive: bool) -> Self {
        let now = Instant::now();
        Self(Arc::new(Budget {
            adaptive,
            state: Mutex::new(State {
                active: 0,
                limit: network,
                idle: false,
                since: now,
                paused: Some(now),
                bytes: 0,
                last: 0.,
            }),
            changed: Notify::new(),
            cpu: Arc::new(Semaphore::new(cpu)),
            disks: Arc::new(Semaphore::new(disk)),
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
    pub(crate) async fn network<'a>(&self, cancel: &'a AtomicBool) -> Slot<'a> {
        loop {
            let changed = self.0.changed.notified();
            {
                let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                if s.active < if s.idle { s.limit.min(2) } else { s.limit } {
                    // Time spent choosing a pack or unpacking between requests
                    // is not network congestion. Keep partial busy intervals.
                    if let Some(pause) = s.paused.take() {
                        s.since += pause.elapsed();
                    }
                    s.active += 1;
                    return Slot {
                        limits: self.clone(),
                        cancel,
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
        if s.idle { s.limit.min(2) } else { s.limit }
    }
}
pub(crate) struct Slot<'a> {
    pub limits: Limits,
    cancel: &'a AtomicBool,
    pub bytes: u64,
    pub congested: bool,
}
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let budget = &self.limits.0;
        let mut s = budget.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active -= 1;
        let elapsed = s.since.elapsed();
        if !budget.adaptive {
            drop(s);
            budget.changed.notify_waiters();
            return;
        }
        // User intent is not evidence of server congestion. Ignore cancelled
        // bodies, including a long wait before the first response header.
        let cancelled = self.cancel.load(Ordering::Acquire);
        if !cancelled {
            s.bytes = s.bytes.saturating_add(self.bytes);
        }
        if cancelled {
            if s.active == 0 {
                s.since = Instant::now();
                s.bytes = 0;
            }
        } else if self.congested {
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
        if s.active == 0 {
            s.paused = Some(Instant::now());
        }
        drop(s);
        budget.changed.notify_waiters();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    static RUNNING: AtomicBool = AtomicBool::new(false);
    #[test]
    fn disk_pool_is_bounded_by_device_cpu_and_memory() {
        let mut c = Capacity {
            cores: 12,
            available: 2 << 30,
        };
        for (seek, expected) in [(Some(true), 1), (Some(false), 4), (None, 2)] {
            assert_eq!(
                Limits::adaptive(c, seek).0.disks.available_permits(),
                expected
            );
        }
        c.available = 64 << 20;
        assert_eq!(
            Limits::adaptive(c, Some(false)).0.disks.available_permits(),
            1
        );
        c.cores = 1;
        c.available = 2 << 30;
        assert_eq!(
            Limits::adaptive(c, Some(false)).0.disks.available_permits(),
            1
        );
        let root = std::env::current_dir().unwrap();
        eprintln!("current volume seek penalty: {:?}", seek_penalty(&root));
        assert!((1..=4).contains(&Limits::for_path(&root).0.disks.available_permits()));
    }
    #[tokio::test]
    async fn sequential_budget_stays_sequential() {
        let limits = Limits::fixed(1, 1, 1);
        let mut one = limits.network(&RUNNING).await;
        one.congested = true;
        limits.set_playing(true);
        assert_eq!(limits.width(), 1);
        drop(one);
        limits.set_playing(false);
        assert_eq!(limits.width(), 1);
    }
    #[tokio::test]
    async fn idle_time_is_not_a_throughput_sample() {
        let limits = Limits::new(Capacity {
            cores: 8,
            available: 1 << 30,
        });
        let mut busy = limits.network(&RUNNING).await;
        busy.bytes = 1 << 20;
        limits.0.state.lock().unwrap().since -= Duration::from_secs(1);
        drop(busy);
        let before = limits.width();
        // No requests were issued while the player selected a pack.
        {
            let mut state = limits.0.state.lock().unwrap();
            state.since -= Duration::from_secs(1);
            *state.paused.as_mut().unwrap() -= Duration::from_secs(1);
        }
        let mut next = limits.network(&RUNNING).await;
        next.bytes = 512;
        drop(next);
        assert_eq!(limits.width(), before);
    }
    #[tokio::test]
    async fn throttles_new_requests_without_cancelling_live_ones() {
        let limits = Limits::new(Capacity {
            cores: 8,
            available: 1 << 30,
        });
        let mut slot = limits.network(&RUNNING).await;
        slot.congested = true;
        drop(slot);
        assert_eq!(limits.width(), 4);
        limits.set_playing(true);
        let (s, t) = (
            limits.network(&RUNNING).await,
            limits.network(&RUNNING).await,
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(10), limits.network(&RUNNING))
                .await
                .is_err()
        );
        drop(s);
        let _next = limits.network(&RUNNING).await;
        drop(t);
        limits.set_playing(false);
        assert_eq!(limits.width(), 4);
    }
}
