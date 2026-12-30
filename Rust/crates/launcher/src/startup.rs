//! StartupTrace from 558. Keep the work before first presentation in memory.
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::Threading::{GetCurrentProcess, GetProcessTimes},
};

pub struct StartupTrace {
    start: Instant,
    previous: u64,
    parts: Vec<String>,
    age: u64,
}

fn process_age() -> u64 {
    let [mut creation, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: Current-process pseudo handle and four disjoint FILETIME outputs.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return 0;
    }
    let ticks = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let age = now.saturating_sub((ticks / 10_000).saturating_sub(11_644_473_600_000));
    if age < 600_000 { age } else { 0 }
}

impl StartupTrace {
    pub fn begin() -> Self {
        let mut trace = Self {
            age: process_age(),
            start: Instant::now(),
            previous: 0,
            parts: vec![],
        };
        trace.mark("рантайм");
        trace
    }
    pub fn elapsed(&self) -> u64 {
        self.age + self.start.elapsed().as_millis() as u64
    }
    pub fn mark(&mut self, name: &str) {
        let at = self.elapsed();
        self.parts.push(format!("{name} {}", at - self.previous));
        self.previous = at;
    }
    pub fn describe(&self) -> String {
        format!("Старт: {} = {} мс", self.parts.join(", "), self.previous)
    }
}

#[cfg(test)]
#[test]
fn first_frame_timings_are_elapsed_deltas() {
    let mut trace = StartupTrace::begin();
    trace.mark("настройки");
    trace.mark("кадр");
    let line = trace.describe();
    let (parts, total) = line.split_once(" = ").unwrap();
    let sum: u64 = parts
        .split(", ")
        .map(|s| s.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap())
        .sum();
    assert!(parts.starts_with("Старт: рантайм "));
    assert_eq!(total, format!("{sum} мс"));
}
