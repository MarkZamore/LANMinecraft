//! The play button shares a unit between both sizes and scales speed
//! independently. Transfer and update lines use a different layout in 558.
use super::{Progress, Queue, progress};
use lm_io::{TransferRate, decimal_separator};
use lm_runtime::ProgressUnit;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

pub(super) enum Event {
    Pack(lm_packs::Progress),
    Preparing,
    Runtime(lm_runtime::Progress),
}

pub(super) struct Captions {
    tx: Queue,
    state: Mutex<State>,
}
impl Captions {
    pub(super) fn new(tx: Queue) -> Self {
        Self {
            tx,
            state: Mutex::default(),
        }
    }

    pub(super) fn send(&self, event: Event) {
        self.send_at(event, Instant::now);
    }

    fn send_at(&self, event: Event, now: impl FnOnce() -> Instant) {
        // Concurrent file downloads must queue snapshots in sample order.
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(play) = state.render(event, now()) {
            self.tx.post(move |app| {
                app.model.play = play;
                Ok(())
            });
        }
    }
}

#[derive(Default)]
struct State {
    rate: TransferRate,
    last: Option<(Instant, String, u64, u64)>,
}
impl State {
    fn render(&mut self, event: Event, now: Instant) -> Option<Progress> {
        let (label, fraction, done, total) = match &event {
            Event::Pack(p) => {
                let label = match p.message.as_str() {
                    "Восстановление сборки" => "Восстановление сборки",
                    _ if p.total > 0 => "Сборка",
                    "Загрузка сборки" => "Проверка",
                    label => label,
                };
                // Pack verification reserves 100% for a confirmed install.
                // Keep that distinction when the model narrows f64 to f32.
                let fraction = p.fraction.map(|f| {
                    if f < 1. {
                        f.min(f64::from(1.0_f32.next_down()))
                    } else {
                        f
                    }
                });
                (label, fraction, p.downloaded, p.total)
            }
            Event::Preparing => ("Готовится к запуску", None, 0, 0),
            Event::Runtime(p) => {
                let fraction = (p.total > 0).then(|| p.done as f64 / p.total as f64);
                let bytes = if p.unit == ProgressUnit::Bytes {
                    p.total
                } else {
                    0
                };
                (p.label.as_str(), fraction, p.done, bytes)
            }
        };
        // Bound work per HTTP chunk, but never lose a new step, a reset to
        // zero on fallback, or the last report of a short download.
        if let Some((time, previous, old_done, old_total)) = &self.last
            && label == previous
            && total == *old_total
            && !(done == 0 && *old_done > 0)
            && fraction.is_none_or(|f| f < 1.)
            && now.duration_since(*time) < Duration::from_millis(65)
        {
            return None;
        }
        // Additional Content-Length values can grow a library batch. A
        // larger denominator alone does not restart the byte stream.
        if total == 0 || (done == 0 && self.last.as_ref().is_some_and(|(_, _, n, _)| *n > 0)) {
            self.rate.reset();
        }
        self.last = Some((now, label.to_owned(), done, total));
        if total == 0 {
            return Some(progress(label, fraction));
        }
        let speed = self.rate.update(now, label, done.min(total));
        Some(progress(&with_bytes(label, done, total, speed), fraction))
    }
}

fn unit(value: u64) -> (&'static str, f64) {
    match value {
        1_073_741_824.. => ("ГБ", 1_073_741_824.),
        1_048_576.. => ("МБ", 1_048_576.),
        1024.. => ("КБ", 1024.),
        _ => ("Б", 1.),
    }
}

fn number(value: f64) -> String {
    // .NET custom formats "0" and "0.#" round positive midpoints upwards.
    if value >= 100. || value.fract() == 0. {
        return value.round().to_string();
    }
    ((value * 10.).round() / 10.)
        .to_string()
        .replace('.', decimal_separator())
}

fn with_bytes(label: &str, done: u64, total: u64, speed: f64) -> String {
    let (size_unit, scale) = unit(total);
    let (rate_unit, rate_scale) = unit(speed as u64);
    let done = number(done.min(total) as f64 / scale);
    let total = number(total as f64 / scale);
    let speed = number(speed / rate_scale);
    format!("{label}: {done} / {total} {size_unit} ({speed} {rate_unit}/с)")
}
