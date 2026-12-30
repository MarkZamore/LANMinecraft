//! Measured phase weights are shared with 558 via Personal/transfer-pacing.json.
use super::{Arc, Duration, Instant, Mutex, Progress};
use crate::{Path, checked_join, json, read_json};
use std::collections::BTreeMap;

type Pipeline = &'static [(&'static str, f64)];
const SEND: Pipeline = &[
    ("Копирование мира", 0.08),
    ("Подготовка профилей", 0.01),
    ("Сжатие мира", 0.13),
    ("Отправка мира", 0.55),
    ("Перенос исходного мира", 0.01),
    ("Распаковка у получателя", 0.12),
    ("Проверка у получателя", 0.07),
    ("Установка у получателя", 0.03),
];
const RECEIVE: Pipeline = &[
    ("Копирование у отправителя", 0.08),
    ("Профили у отправителя", 0.01),
    ("Сжатие у отправителя", 0.13),
    ("Получение мира", 0.55),
    ("Распаковка мира", 0.12),
    ("Проверка мира", 0.07),
    ("Подготовка профилей", 0.01),
    ("Завершение у отправителя", 0.01),
    ("Установка мира", 0.02),
];
const FILE: &str = "Personal/transfer-pacing.json";
type Weights = BTreeMap<String, f64>;

fn load(root: &Path) -> Weights {
    let stored = checked_join(root, FILE)
        .and_then(|path| read_json::<Weights>(&path))
        .ok();
    if let Some(mut weights) = stored.filter(|w| !w.is_empty()) {
        weights.retain(|_, v| v.is_finite() && *v > 0.);
        return weights;
    }
    SEND.iter()
        .chain(RECEIVE)
        .map(|&(key, value)| (key.into(), value))
        .collect()
}
fn pipeline(stage: &str) -> Option<Pipeline> {
    [SEND, RECEIVE]
        .into_iter()
        .find(|steps| steps.iter().any(|&(key, _)| key == stage))
}
struct Run {
    weights: Weights,
    start: Option<Instant>,
    entered: Instant,
    phase: String,
    seconds: Weights,
    fraction: f64,
}
impl Run {
    fn new(weights: Weights, now: Instant) -> Self {
        Self {
            weights,
            start: None,
            entered: now,
            phase: String::new(),
            seconds: Weights::default(),
            fraction: 0.,
        }
    }
    fn weight(&self, key: &str) -> f64 {
        self.weights.get(key).copied().unwrap_or(0.01)
    }
    fn share(&self, steps: Pipeline) -> f64 {
        steps.iter().map(|(k, _)| self.weight(k)).sum()
    }
    fn close_phase(&mut self, now: Instant) {
        if !self.phase.is_empty() {
            *self.seconds.entry(self.phase.clone()).or_default() +=
                now.duration_since(self.entered).as_secs_f64();
        }
    }
    fn advance(&mut self, now: Instant, stage: &str, current: u64, total: u64) -> Option<Duration> {
        if self.phase != stage {
            self.close_phase(now);
            self.entered = now;
            stage.clone_into(&mut self.phase);
        }
        let steps = pipeline(stage)?;
        let elapsed = now
            .duration_since(*self.start.get_or_insert(now))
            .as_secs_f64();
        let done: f64 = steps
            .iter()
            .filter(|(key, _)| self.seconds.contains_key(*key))
            .map(|(k, _)| self.weight(k))
            .sum();
        let progress = if total > 0 {
            current.min(total) as f64 / total as f64
        } else {
            0.
        };
        self.fraction = self
            .fraction
            .max((done + self.weight(stage) * progress) / self.share(steps))
            .min(1.);
        if self.fraction < 0.02 || elapsed < 4. {
            return None;
        }
        let remaining = elapsed * (1. - self.fraction) / self.fraction;
        (remaining <= 86400.).then(|| Duration::from_secs_f64(remaining))
    }
    fn finish(mut self, now: Instant) -> Option<Weights> {
        let steps = pipeline(&self.phase)?;
        if steps.last()?.0 != self.phase {
            return None;
        }
        self.close_phase(now);
        let total: f64 = self.seconds.values().sum();
        if total <= 0. {
            return None;
        }
        let share = self.share(steps);
        for &(key, _) in steps {
            let measured = self.seconds.get(key).copied().unwrap_or_default() / total * share;
            self.weights
                .insert(key.into(), ((self.weight(key) + measured) * 0.5).max(0.01));
        }
        Some(self.weights)
    }
}

/// Convert the transfer event stream to events with a whole-handover ETA.
/// An empty label closes the run. The timing cache is never critical to a save.
pub fn paced_progress(
    root: &Path,
    post: impl Fn(&str, u64, u64, Option<Duration>) + Send + Sync + 'static,
) -> Progress {
    let root = root.to_owned();
    let active = Mutex::new(None::<Run>);
    Arc::new(move |stage, current, total| {
        let time = Instant::now();
        let remaining = {
            let mut active = active.lock().unwrap_or_else(|p| p.into_inner());
            if stage.is_empty() {
                if let Some(weights) = active.take().and_then(|run| run.finish(time))
                    && let Ok(path) = checked_join(&root, FILE)
                {
                    let _ = json(&path, &weights);
                }
                None
            } else {
                active
                    .get_or_insert_with(|| Run::new(load(&root), time))
                    .advance(time, stage, current, total)
            }
        };
        post(stage, current, total, remaining)
    })
}
pub fn remaining_text(wait: Duration) -> String {
    let secs = wait.as_secs_f64();
    if secs > 86400. {
        return String::new();
    }
    let step = if secs < 60. {
        5.
    } else if secs < 600. {
        10.
    } else if secs < 3600. {
        60.
    } else {
        300.
    };
    let rounded = ((secs / step).round().max(1.) * step) as u64;
    let (h, m, s) = (rounded / 3600, (rounded / 60) % 60, rounded % 60);
    match (h, m, s) {
        (0, 0, _) => format!("ещё ≈ {s} с"),
        (0, _, 0) => format!("ещё ≈ {m} мин"),
        (0, _, _) => format!("ещё ≈ {m} мин {s} с"),
        (_, 0, _) => format!("ещё ≈ {h} ч"),
        _ => format!("ещё ≈ {h} ч {m} мин"),
    }
}
fn bytes(v: u64) -> String {
    for (scale, unit) in [(1 << 30, "ГБ"), (1 << 20, "МБ"), (1 << 10, "КБ")] {
        if v >= scale {
            let s = format!("{:.2}", v as f64 / scale as f64);
            return format!(
                "{} {unit}",
                s.trim_end_matches('0')
                    .trim_end_matches('.')
                    .replace('.', ",")
            );
        }
    }
    format!("{v} Б")
}
pub fn progress_text(
    stage: &str,
    current: u64,
    total: u64,
    bytes_per_second: f64,
    remaining: Option<Duration>,
) -> String {
    let eta = remaining.map(remaining_text).filter(|s| !s.is_empty());
    if total == 0 {
        let label = if stage.is_empty() {
            "Передача"
        } else {
            stage
        };
        return match eta {
            Some(t) => format!("{label}... {t}"),
            None => format!("{label}..."),
        };
    }
    let (done, whole) = (bytes(current.min(total)), bytes(total));
    let unit = whole.rsplit_once(' ').map(|(_, u)| u).unwrap_or_default();
    let done = done.strip_suffix(unit).unwrap_or(&done).trim_end();
    let speed = bytes(bytes_per_second as u64);
    let prefix = if stage.is_empty() {
        String::new()
    } else {
        format!("{stage}: ")
    };
    let body = format!("{prefix}{done} / {whole}");
    if let Some(eta) = eta {
        let full = format!("{body} ({speed}/с, {eta})");
        if full.encode_utf16().count() <= 68 {
            return full;
        }
        return format!("{body} ({eta})");
    }
    format!("{body} ({speed}/с)")
}

#[derive(Default)]
struct Rate {
    stage: String,
    samples: std::collections::VecDeque<(Instant, u64)>,
    speed: f64,
}
impl Rate {
    fn update(&mut self, now: Instant, stage: &str, bytes: u64) -> f64 {
        if self.stage != stage
            || self
                .samples
                .front()
                .is_some_and(|&(_, initial)| bytes < initial)
        {
            self.samples.clear();
            self.speed = 0.;
            stage.clone_into(&mut self.stage)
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
/// Present a progress line over the current step, with a six-second moving
/// rate and the remaining time for the complete handover.
pub fn progress_lines(
    root: &Path,
    post: impl Fn(&str, u64, u64) + Send + Sync + 'static,
) -> Progress {
    let rate = Mutex::new(Rate::default());
    paced_progress(root, move |stage, current, total, remaining| {
        let speed =
            rate.lock()
                .unwrap_or_else(|p| p.into_inner())
                .update(Instant::now(), stage, current);
        if stage.is_empty() {
            post("", 0, 0)
        } else {
            post(
                &progress_text(stage, current, total, speed, remaining),
                current,
                total,
            )
        }
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Sandbox;
    #[test]
    fn transfer_rate_resets_on_restart_and_absorbs_queue_wobble() {
        let mut rate = Rate::default();
        let start = Instant::now();
        let at = |t| start + Duration::from_secs(t);
        assert_eq!(rate.update(start, "bulk", 100), 0.);
        assert_eq!(rate.update(at(1), "bulk", 300), 200.);
        assert_eq!(rate.update(at(2), "bulk", 299), 100.);
        assert_eq!(rate.update(at(3), "bulk", 0), 0.);
        assert_eq!(rate.update(at(5), "bulk", 500), 250.);
        assert_eq!(rate.update(at(6), "verify", 500), 0.);
    }
    #[test]
    fn estimates_exclude_confirmation_wait_and_never_regress() {
        let dir = Sandbox::new();
        let start = Instant::now();
        let at = |t| start + Duration::from_secs(t);
        let mut run = Run::new(load(&dir), start);
        assert_eq!(run.advance(start, "Ожидание ответа получателя", 0, 0), None);
        assert_eq!(run.advance(at(60), SEND[0].0, 0, 100), None);
        assert_eq!(run.advance(at(63), SEND[0].0, 75, 100), None);
        assert_eq!(
            run.advance(at(68), SEND[0].0, 100, 100).unwrap().as_secs(),
            92
        );
        assert_eq!(run.advance(at(68), SEND[0].0, 0, 0).unwrap().as_secs(), 92);
        assert!(run.finish(at(69)).is_none());
    }
    #[test]
    fn complete_pipeline_learns_weights_and_preserves_other_side() {
        for steps in [SEND, RECEIVE] {
            let dir = Sandbox::new();
            let start = Instant::now();
            let mut run = Run::new(load(&dir), start);
            for (index, (key, _)) in steps.iter().enumerate() {
                run.advance(start + Duration::from_secs(index as u64 * 5), key, 1, 1);
            }
            assert!((1. - run.fraction).abs() < 0.00001);
            let weights = run.finish(start + Duration::from_secs(50)).unwrap();
            assert_ne!(weights[steps[0].0], steps[0].1);
            let other = if steps == SEND { RECEIVE } else { SEND };
            assert_eq!(weights[other[0].0], other[0].1);
            assert!(weights.values().all(|v| *v >= 0.01))
        }
    }
    #[test]
    fn eta_rounding_and_labels_match_558() {
        for (seconds, text) in [
            (0, "ещё ≈ 5 с"),
            (59, "ещё ≈ 1 мин"),
            (201, "ещё ≈ 3 мин 20 с"),
            (3890, "ещё ≈ 1 ч 5 мин"),
            (90000, ""),
        ] {
            assert_eq!(remaining_text(Duration::from_secs(seconds)), text)
        }
        assert_eq!(
            progress_text("Отправка мира", 1536, 2048, 512., None),
            "Отправка мира: 1,5 / 2 КБ (512 Б/с)"
        );
        assert_eq!(progress_text("", 0, 0, 0., None), "Передача...");
        assert_eq!(
            progress_text("", 512, 1024, 0., None),
            "512 Б / 1 КБ (0 Б/с)"
        );
    }
}
