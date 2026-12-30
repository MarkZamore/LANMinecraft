use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use windows_sys::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SDECIMAL};

/// Match the user's decimal separator (CultureInfo.CurrentCulture in 558).
pub fn decimal_separator() -> &'static str {
    static SEPARATOR: LazyLock<String> = LazyLock::new(|| {
        let mut data = [0u16; 16];
        // SAFETY: null selects the current user. The writable buffer has
        // exactly the number of UTF-16 code units passed to Windows.
        let n = unsafe {
            GetLocaleInfoEx(
                std::ptr::null(),
                LOCALE_SDECIMAL,
                data.as_mut_ptr(),
                data.len() as i32,
            )
        };
        if n > 1 {
            String::from_utf16_lossy(&data[..n as usize - 1])
        } else {
            ",".into()
        }
    });
    &SEPARATOR
}

/// Six-second moving average from 558's TransferRateTracker. Each operation
/// keeps its own history. The caller passes cumulative bytes for one stage.
#[derive(Default)]
pub struct TransferRate {
    stage: String,
    samples: VecDeque<(Instant, u64)>,
    speed: f64,
}

impl TransferRate {
    pub fn reset(&mut self) {
        self.stage.clear();
        self.samples.clear();
        self.speed = 0.;
    }

    pub fn update(&mut self, now: Instant, stage: &str, bytes: u64) -> f64 {
        // A decrease past the oldest sample means the same step restarted
        // (for example, Java switched mirrors). Smaller drops are queue jitter.
        if self.stage != stage
            || self
                .samples
                .front()
                .is_some_and(|&(_, initial)| bytes < initial)
        {
            self.reset();
            stage.clone_into(&mut self.stage);
        }
        let bytes = self
            .samples
            .back()
            .map_or(bytes, |&(_, prior)| prior.max(bytes));
        self.samples.push_back((now, bytes));
        while self.samples.len() > 2
            && now.duration_since(self.samples[0].0) > Duration::from_secs(6)
        {
            self.samples.pop_front();
        }
        let (first, base) = self.samples[0];
        let elapsed = now.duration_since(first).as_secs_f64();
        if elapsed >= 1. {
            self.speed = (bytes - base) as f64 / elapsed;
        }
        self.speed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_expire_after_six_seconds_and_reset_discards_the_previous_speed() {
        let mut rate = TransferRate::default();
        let start = Instant::now();
        let sample = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(rate.update(start, "stage", 0), 0.);
        assert_eq!(rate.update(sample(1), "stage", 600), 600.);
        assert_eq!(rate.update(sample(6), "stage", 600), 100.);
        assert_eq!(rate.update(sample(7), "stage", 630), 5.);
        rate.reset();
        assert_eq!(rate.update(sample(8), "stage", 700), 0.);
        assert_eq!(rate.update(sample(9), "stage", 790), 90.);
    }
}
