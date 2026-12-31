//! Peer arrival rules and the fullscreen Java renderer handoff. A rejected
//! handoff leaves the notice with the desktop, without opening or focusing UI.
use crate::{Peer, SteamId, identity::ordinary_dir, protocol::invalid};
use chrono::Utc;
use lm_io::{safe_join, write_atomic};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

mod windows;
const SESSIONS: &str = "Launcher/NoticeOverlay/Sessions";
const LIFETIME: i64 = 7000;
const COOLDOWN: Duration = Duration::from_secs(300);
// Corresponds to the launcher's Brush.Popup, Brush.Border, Brush.Text,
// Brush.TextMuted and the metrics passed to the Java renderer in 558.
const STYLE: &str = concat!(
    "bgArgb=ED101010\nborderArgb=12FFFFFF\ntextArgb=FFFFFFFF\nmutedArgb=C5FFFFFF\n",
    "fontSize=14\nwidth=320\ngap=24\npadding=16\nradius=8\nlifeMs=7000\nriseMs=200\nfadeMs=350\n",
    "fontFamily=Roboto\nfontMode=roboto-v1\n"
);
const FONTS: [(&str, &[u8], &str); 2] = [
    (
        "Roboto-Regular.ttf",
        lm_fonts::REGULAR,
        "dece7c71bbe61710787f0839c722c65e87355dd2eb4a823e6b5488121ff81e4b",
    ),
    (
        "Roboto-SemiBold.ttf",
        lm_fonts::SEMIBOLD,
        "f478ba88b0292e685e487901dfbb1401457d32d6ebee4030cdfd5698235bffa8",
    ),
];

fn path(dir: &Path, file: &str) -> io::Result<PathBuf> {
    safe_join(dir, Path::new(file)).map_err(io::Error::other)
}
fn publish(dir: &Path, file: &str, data: &[u8]) -> io::Result<()> {
    ordinary_dir(dir)?;
    write_atomic(&path(dir, file)?, data).map_err(io::Error::other)
}

fn valid_dir(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        && dir.parent().is_some_and(|s| s.ends_with(SESSIONS))
}
/// Called once by the Java launch builder on a fresh, empty session directory.
pub fn prepare(dir: &Path) -> io::Result<()> {
    if !valid_dir(dir) {
        return Err(invalid("Неверный каталог игровых уведомлений"));
    }
    for parent in dir
        .ancestors()
        .filter(|s| s.parent().is_some() && !s.as_os_str().is_empty())
    {
        ordinary_dir(parent)?;
    }
    if fs::read_dir(dir)?.next().is_some() {
        return Err(invalid("Каталог уведомлений уже используется"));
    }
    let mut completed = Vec::new();
    let result = (|| {
        for (name, data, hash) in FONTS {
            if format!("{:x}", Sha256::digest(data)) != hash {
                return Err(invalid("Проверка Roboto не пройдена"));
            }
            publish(dir, name, data)?;
            completed.push(name);
        }
        publish(dir, "style.properties", STYLE.as_bytes())?;
        completed.push("style.properties");
        Queue::default().write(dir)
    })();
    if result.is_err() {
        for name in completed {
            if let Ok(file) = path(dir, name) {
                let _ = fs::remove_file(file);
            }
        }
    }
    result
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
}

#[derive(Default)]
struct Seen {
    present: bool,
    announced: Option<Instant>,
    pack: String,
}
#[derive(Default)]
struct Arrivals {
    looked: bool,
    seen: HashMap<SteamId, Seen>,
}
impl Arrivals {
    fn observe(
        &mut self,
        peers: &[Peer],
        now: Instant,
        name: impl Fn(&str) -> String,
    ) -> Vec<Notice> {
        let mut out = Vec::new();
        let mut present = HashSet::new();
        for peer in peers {
            present.insert(peer.id);
            let in_launcher = !peer.outside && peer.presence.protocol_version > 0;
            let pack = if peer.in_game() {
                peer.presence.pack_name.trim()
            } else {
                ""
            };
            let quiet = !self.looked || !pack.is_empty() && !self.seen.contains_key(&peer.id);
            let seen = self.seen.entry(peer.id).or_default();
            let arrival = !quiet
                && in_launcher
                && !seen.present
                && seen
                    .announced
                    .is_none_or(|stamp| now.saturating_duration_since(stamp) >= COOLDOWN);
            let start =
                !quiet && !pack.is_empty() && pack.to_lowercase() != seen.pack.to_lowercase();
            if arrival {
                seen.announced = Some(now);
            }
            if arrival || start {
                let body = if start {
                    format!("Зашёл в {}", name(pack).trim())
                } else {
                    "Зашёл в LANMinecraft".into()
                };
                out.push(Notice {
                    title: peer.name(),
                    body,
                });
            }
            seen.present = in_launcher;
            seen.pack = pack.into();
        }
        for (id, seen) in &mut self.seen {
            if !present.contains(id) {
                seen.present = false;
            }
        }
        self.looked = true;
        out
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
struct Session {
    process_id: u32,
    started_utc_ticks: i64,
}
#[derive(Clone, Copy)]
struct Display {
    session: Session,
    scale: f64,
}

fn bounded_file(dir: &Path, file: &str) -> Option<String> {
    use io::Read;
    let mut text = String::new();
    fs::File::open(path(dir, file).ok()?)
        .ok()?
        .take(4097)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= 4096).then_some(text)
}
pub fn network_session_file(name: &str) -> bool {
    let numbered = |prefix: &str, suffix: &str| {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .is_some_and(|id| {
                !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
            })
    };
    matches!(name, "network.request" | "network.tsv")
        || numbered("direct-", ".tsv")
        || numbered("network-", ".tmp")
}

pub fn live_sessions(mc: &Path) -> Vec<PathBuf> {
    path(mc, SESSIONS)
        .and_then(fs::read_dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|d| {
            valid_dir(d)
                && ordinary_dir(d).is_ok()
                && session(d)
                    .is_some_and(|s| windows::started(s.process_id) == Some(s.started_utc_ticks))
        })
        .take(8)
        .collect()
}
fn session(dir: &Path) -> Option<Session> {
    let metadata = bounded_file(dir, "session.json")?;
    let value: Session = serde_json::from_str(metadata.trim_start_matches('\u{feff}')).ok()?;
    (value.process_id > 0 && value.started_utc_ticks > 0).then_some(value)
}
fn ready(text: &str, pid: u32, now: i64) -> bool {
    let mut fields = HashMap::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        if !line.starts_with(['#', '!'])
            && let Some((key, value)) = line.split_once('=')
            && fields.insert(key.trim(), value.trim()).is_some()
        {
            return false;
        }
    }
    let get = |key: &str| fields.get(key).copied().unwrap_or_default();
    let decimal = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    get("error").is_empty()
        && get("fontMode") == "roboto-v1"
        && matches!(get("backend"), "lwjgl2" | "lwjgl3" | "sdl3")
        && decimal(get("pid"))
        && get("pid").parse() == Ok(pid)
        && decimal(get("timestampUnixMs"))
        && get("timestampUnixMs")
            .parse::<i64>()
            .is_ok_and(|t| (0..=2000).contains(&now.saturating_sub(t)))
}

#[derive(Clone)]
struct Queue {
    notices: VecDeque<(Notice, i64)>,
    scale: f64,
}
impl Default for Queue {
    fn default() -> Self {
        Self {
            notices: VecDeque::new(),
            scale: 1.0,
        }
    }
}

fn escaped(text: &str, limit: usize) -> String {
    let mut remaining = limit;
    let mut result = String::new();
    for c in text.chars() {
        if c.len_utf16() > remaining {
            break;
        }
        remaining -= c.len_utf16();
        match c {
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            '\\' | '=' | ':' | '#' | '!' | ' ' => {
                result.push('\\');
                result.push(c);
            }
            _ => result.push(c),
        }
    }
    result
}
impl Queue {
    fn snapshot(&self) -> String {
        let mut text = format!("count={}\ndpiScale={}\n", self.notices.len(), self.scale);
        for (i, (notice, created)) in self.notices.iter().enumerate() {
            let _ = writeln!(
                text,
                "{i}.title={}\n{i}.body={}\n{i}.createdUnixMs={created}",
                escaped(&notice.title, 160),
                escaped(&notice.body, 320)
            );
        }
        text
    }
    fn write(&self, dir: &Path) -> io::Result<()> {
        publish(dir, "notices.properties", self.snapshot().as_bytes())
    }
    fn push(&mut self, notice: Notice, now: i64, scale: f64) {
        self.notices
            .retain(|(_, t)| now.saturating_sub(*t) < LIFETIME);
        while self.notices.len() >= 3 {
            self.notices.pop_front();
        }
        self.notices.push_back((notice, now));
        self.scale = scale;
    }
}

struct Active {
    dir: PathBuf,
    session: Session,
    queue: Queue,
}
#[derive(Default)]
struct Watcher {
    active: Mutex<Option<Active>>,
    stop: AtomicBool,
}
impl Watcher {
    fn tick(&self, foreground: Option<Display>, now: i64) {
        let Ok(mut state) = self.active.lock() else {
            return;
        };
        let Some(active) = state.as_mut() else { return };
        if active
            .queue
            .notices
            .iter()
            .all(|(_, t)| now.saturating_sub(*t) >= LIFETIME)
            || session(&active.dir) != Some(active.session)
        {
            *state = None;
            return;
        }
        if let Some(d) = foreground.filter(|d| d.session == active.session) {
            if d.scale != active.queue.scale {
                let previous = active.queue.scale;
                active.queue.scale = d.scale;
                if active.queue.write(&active.dir).is_err() {
                    active.queue.scale = previous;
                }
            }
        } else {
            let _ = Queue::default().write(&active.dir);
            *state = None;
        }
    }
    fn watch(&self) {
        while !self.stop.load(Ordering::Acquire) {
            let idle = self.active.lock().map_or(true, |s| s.is_none());
            if idle {
                thread::park();
                continue;
            }
            thread::park_timeout(Duration::from_millis(500));
            if !self.stop.load(Ordering::Acquire) {
                self.tick(windows::foreground(), Utc::now().timestamp_millis());
            }
        }
    }
}
pub struct Notices {
    minecraft: PathBuf,
    arrivals: Arrivals,
    watcher: Arc<Watcher>,
    worker: Option<JoinHandle<()>>,
}

impl Notices {
    pub fn new(minecraft: &Path) -> Self {
        let watcher = Arc::new(Watcher::default());
        let state = watcher.clone();
        let worker = thread::Builder::new()
            .name("notice-dpi".into())
            .spawn(move || state.watch())
            .ok();
        let service = Self {
            minecraft: minecraft.to_owned(),
            arrivals: Arrivals::default(),
            worker,
            watcher,
        };
        for dir in service.sessions() {
            if let Some(s) = session(&dir) {
                if windows::started(s.process_id) == Some(s.started_utc_ticks) {
                    let _ = Queue::default().write(&dir);
                    let _ = publish(&dir, "style.properties", STYLE.as_bytes());
                } else {
                    if let Ok(agent) = path(&dir, "portable-direct-agent.jar") {
                        let _ = fs::remove_file(agent);
                    }
                    for file in fs::read_dir(&dir)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.file_name())
                    {
                        let Some(file) = file.to_str().filter(|name| network_session_file(name))
                        else {
                            continue;
                        };
                        if let Ok(file) = path(&dir, file) {
                            let _ = fs::remove_file(file);
                        }
                    }
                    for (name, ..) in FONTS {
                        if let Ok(file) = path(&dir, name) {
                            let _ = fs::remove_file(file);
                        }
                    }
                }
            }
        }
        service
    }
    fn sessions(&self) -> impl Iterator<Item = PathBuf> {
        path(&self.minecraft, SESSIONS)
            .and_then(fs::read_dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|d| valid_dir(d) && ordinary_dir(d).is_ok())
    }

    /// The returned notices need desktop presentation.
    pub fn observe(&mut self, peers: &[Peer]) -> Vec<Notice> {
        self.observe_with(peers, str::to_owned)
    }

    /// The resolver is presentation-only. Compare the pack's wire identity
    /// across polls even when the verified catalog renames a display title.
    pub fn observe_with(&mut self, peers: &[Peer], title: impl Fn(&str) -> String) -> Vec<Notice> {
        self.arrivals
            .observe(peers, Instant::now(), title)
            .into_iter()
            .filter(|n| !self.show(n))
            .collect()
    }
    pub fn show(&self, notice: &Notice) -> bool {
        windows::foreground()
            .is_some_and(|display| self.deliver(notice, display, Utc::now().timestamp_millis()))
    }
    fn deliver(&self, notice: &Notice, display: Display, now: i64) -> bool {
        let Some(worker) = self.worker.as_ref() else {
            return false;
        };
        let Ok(mut state) = self.watcher.active.lock() else {
            return false;
        };
        for dir in self.sessions() {
            if session(&dir) != Some(display.session)
                || !bounded_file(&dir, "heartbeat.properties")
                    .is_some_and(|t| ready(&t, display.session.process_id, now))
            {
                continue;
            }
            let mut queue = state
                .as_ref()
                .filter(|a| a.dir == dir && a.session == display.session)
                .map(|a| a.queue.clone())
                .unwrap_or_default();
            queue.push(notice.clone(), now, display.scale);
            if queue.write(&dir).is_err() {
                return false;
            }
            if let Some(old) = state.as_ref()
                && old.dir != dir
                && session(&old.dir) == Some(old.session)
            {
                let _ = Queue::default().write(&old.dir);
            }
            *state = Some(Active {
                dir,
                session: display.session,
                queue,
            });
            worker.thread().unpark();
            return true;
        }
        false
    }
}
impl Drop for Notices {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.watcher.stop.store(true, Ordering::Release);
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
