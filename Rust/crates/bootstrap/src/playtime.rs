//! The observer outlives the launcher. Keep the old command line, named
//! mutexes and millisecond JSON so both generations can safely overlap.
use crate::native::{Dir, Mutex, check, identity, process};
use anyhow::{Context, Result, ensure};
use serde::{
    Deserializer,
    de::{self, MapAccess, Visitor},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt,
    io::{self, Read},
    os::windows::io::AsRawHandle,
    path::Path,
    process::{Child, Command},
    ptr::{null, null_mut},
    sync::Arc,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
        System::{LibraryLoader::GetModuleHandleW, WindowsProgramming::QueryUnbiasedInterruptTime},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

const MAX: u64 = i64::MAX as u64;
const LIMIT: u64 = 1024 * 1024;
const TICKS_PER_MS: u64 = 10_000;
const INTERVAL: u64 = 30_000 * TICKS_PER_MS;
const TIME: &str = "time.json";

#[derive(Debug, Default)]
pub struct Snapshot {
    pub packs: BTreeMap<String, u64>,
    pub total: u64,
}

pub fn valid_key(key: &str) -> bool {
    (1..=100).contains(&key.len())
        && key != "."
        && key != ".."
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

impl Snapshot {
    pub fn get(&self, key: &str) -> u64 {
        self.packs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map_or(0, |(_, n)| *n)
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        struct TimeMap;
        impl<'de> Visitor<'de> for TimeMap {
            type Value = Snapshot;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("repository to milliseconds mapping")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut result = Snapshot::default();
                let mut seen = BTreeSet::new();
                while let Some((key, ms)) = map.next_entry::<String, u64>()? {
                    if !valid_key(&key)
                        || !seen.insert(key.to_ascii_lowercase())
                        || ms > MAX - result.total
                    {
                        return Err(de::Error::custom("Invalid playtime record"));
                    }
                    result.total += ms;
                    result.packs.insert(key, ms);
                }
                Ok(result)
            }
        }
        ensure!(bytes.len() as u64 <= LIMIT, "Слишком большой файл времени");
        let mut parser = serde_json::Deserializer::from_slice(
            bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes),
        );
        let result = parser.deserialize_map(TimeMap)?;
        parser.end()?;
        Ok(result)
    }

    fn load(personal: &Dir) -> Result<Self> {
        personal
            .bytes(TIME, LIMIT)?
            .map(|data| Self::parse(&data))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn save(&self, personal: &Dir) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(&self.packs)?;
        bytes.push(b'\n');
        ensure!(bytes.len() as u64 <= LIMIT, "Слишком большой файл времени");
        personal.write_atomic(TIME, &bytes)
    }
}

pub fn read(root: &Path) -> Result<Snapshot> {
    Snapshot::load(Dir::root(root)?.personal()?.as_ref())
}

pub fn format(ms: u64) -> String {
    fn unit(n: u64, forms: [&'static str; 3]) -> &'static str {
        match (n % 100, n % 10) {
            (11..=14, _) => forms[2],
            (_, 1) => forms[0],
            (_, 2..=4) => forms[1],
            _ => forms[2],
        }
    }
    let hours = ms / 3_600_000;
    let minutes = ms / 60_000 % 60;
    format!(
        "{hours} {} {minutes} {}",
        unit(hours, ["час", "часа", "часов"]),
        unit(minutes, ["минута", "минуты", "минут"])
    )
}

pub fn timestamp() -> Result<u64> {
    let mut t = 0;
    // SAFETY: output is a writable u64. This clock excludes suspended time.
    check(unsafe { QueryUnbiasedInterruptTime(&mut t) })?;
    Ok(t)
}

pub fn observe(pid: u32, key: &str, start: u64, resume: bool) -> Result<Child> {
    ensure!(
        valid_key(key) && start <= timestamp()?,
        "Неверный ключ или время начала"
    );
    let (_handle, birth) = process(pid)?;
    let mut cmd = Command::new(env::current_exe()?);
    cmd.arg("--track-playtime")
        .arg(pid.to_string())
        .arg(birth.to_string())
        .arg(start.to_string())
        .arg(key);
    if resume {
        cmd.arg("--resume");
    }
    Ok(cmd.spawn()?)
}

fn file_mutex(dir: &Dir) -> Result<Mutex> {
    let id = identity(&dir.file)?;
    Mutex::new(&format!(
        r"Global\LANMinecraft.Playtime.File.{}.{}.{}",
        id.dwVolumeSerialNumber, id.nFileIndexHigh, id.nFileIndexLow
    ))
}

/// Call only after validating an authoritative online catalog. An empty online
/// catalog revokes every counter. A cached/offline index cannot authorize it.
pub fn prune(root: &Path, repositories: &[String]) -> Result<()> {
    let mut keep = BTreeSet::new();
    for key in repositories {
        ensure!(valid_key(key), "Недопустимый ключ времени");
        keep.insert(key.to_ascii_lowercase());
    }
    let personal = Dir::root(root)?.personal()?;
    let mutex = file_mutex(&personal)?;
    let _guard = mutex.lock(3000)?.context("Файл времени занят")?;
    let mut snapshot = Snapshot::load(&personal)?;
    let count = snapshot.packs.len();
    snapshot
        .packs
        .retain(|k, _| keep.contains(&k.to_ascii_lowercase()));
    if count != snapshot.packs.len() {
        // Preserve the pre-prune data across the first migration without
        // adding a new file to a root swept by the legacy launcher.
        let backup = personal.child("Backups")?;
        if backup.read("time-before-prune.json")?.is_none() {
            backup.write_atomic(
                "time-before-prune.json",
                &personal.bytes(TIME, LIMIT)?.context("Файл времени исчез")?,
            )?;
        }
        snapshot.save(&personal)?;
    }
    Ok(())
}

struct Observer {
    personal: Arc<Dir>,
    mutex: Mutex,
    key: String,
    saved: u64,
    resume: bool,
    written: bool,
    revoked: bool,
}

impl Observer {
    fn checkpoint(&mut self, until: u64) -> Result<()> {
        let delta = until.checked_sub(self.saved).context("Сбой часов")? / TICKS_PER_MS;
        if self.written && delta == 0 {
            return Ok(());
        }
        let _guard = self.mutex.lock(250)?.context("Файл времени занят")?;
        let mut current = Snapshot::load(&self.personal)?;
        let existing = current
            .packs
            .keys()
            .find(|key| key.eq_ignore_ascii_case(&self.key))
            .cloned();
        if existing.is_none() && (self.written || self.resume) {
            self.revoked = true;
            return Ok(());
        }
        if existing.is_none() || delta != 0 {
            ensure!(delta <= MAX - current.total, "Переполнение времени игры");
            *current
                .packs
                .entry(existing.unwrap_or_else(|| self.key.clone()))
                .or_default() += delta;
            current.save(&self.personal)?;
        }
        self.saved += delta * TICKS_PER_MS;
        self.written = true;
        Ok(())
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if w != 0 => {
            // SAFETY: the message pump owns observer on this thread; the
            // window's data pointer is cleared before the observer is dropped.
            unsafe {
                let observer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Observer;
                if let Some(state) = observer.as_mut()
                    && let Ok(now) = timestamp()
                {
                    let _ = state.checkpoint(now);
                }
                PostQuitMessage(0);
            }
            0
        }
        // SAFETY: unmodified OS-provided message arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

struct ShutdownWindow(HWND);
impl ShutdownWindow {
    fn create(observer: *mut Observer) -> Result<Self> {
        // SAFETY: this process hosts one observer. The static class name
        // and procedure remain valid until the executable exits.
        unsafe {
            let class = w!("LANMinecraft.Playtime");
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                hInstance: instance,
                lpfnWndProc: Some(window_proc),
                lpszClassName: class,
                ..Default::default()
            };
            check(RegisterClassW(&wc) as i32)?;
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            ensure!(!hwnd.is_null(), "{}", io::Error::last_os_error());
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, observer as isize);
            Ok(Self(hwnd))
        }
    }
}
impl Drop for ShutdownWindow {
    fn drop(&mut self) {
        // SAFETY: same thread and live hidden window.
        unsafe {
            SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
            DestroyWindow(self.0);
        }
    }
}

pub(crate) fn command(action: &str, args: &[String]) -> Result<i32> {
    let exe = env::current_exe()?;
    let root = exe.parent().context("Нет каталога приложения")?;
    crate::private_temp(root)?;
    if action == "--prune-playtime" {
        let input = io::stdin();
        // SAFETY: the borrowed stdin handle remains alive for the query.
        if !args.is_empty() || unsafe { GetFileType(input.as_raw_handle()) } != FILE_TYPE_PIPE {
            return Ok(87);
        }
        let mut bytes = Vec::new();
        input.take(LIMIT + 1).read_to_end(&mut bytes)?;
        let keys: Vec<_> = Snapshot::parse(&bytes)?.packs.into_keys().collect();
        prune(root, &keys)?;
        return Ok(0);
    }
    track(root, args)
}

fn track(root: &Path, args: &[String]) -> Result<i32> {
    let resume = args.len() == 5 && args[4] == "--resume";
    if args.len() != 4 && !resume {
        return Ok(87);
    }
    ensure!(
        args[..3]
            .iter()
            .all(|v| v.bytes().all(|b| b.is_ascii_digit())),
        "Неверное число"
    );
    let pid = args[0].parse()?;
    let birth: u64 = args[1].parse()?;
    let start: u64 = args[2].parse()?;
    let key = &args[3];
    if !valid_key(key) || start > timestamp()? {
        return Ok(87);
    }
    let Ok((game, actual)) = process(pid) else {
        return Ok(1168);
    };
    if actual != birth {
        return Ok(1168);
    }
    let single = Mutex::new(&format!(r"Local\LANMinecraft.Playtime.Game.{pid}.{birth}"))?;
    let Some(_one) = single.lock(0)? else {
        return Ok(183);
    };
    let personal = Dir::root(root)?.personal()?;
    let mut observer = Box::new(Observer {
        mutex: file_mutex(&personal)?,
        personal,
        key: key.clone(),
        saved: start,
        resume,
        written: false,
        revoked: false,
    });
    let _window = ShutdownWindow::create(std::ptr::addr_of_mut!(*observer))?;
    let _ = observer.checkpoint(start);
    let handle = game.as_raw_handle();
    let mut next = start + INTERVAL;
    while !observer.revoked {
        let wait = next.saturating_sub(timestamp()?).div_ceil(TICKS_PER_MS) as u32;
        // SAFETY: ownership of game lasts through the wait, and this
        // observer thread is the only thread pumping its hidden window.
        match unsafe {
            MsgWaitForMultipleObjectsEx(1, &handle, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        } {
            WAIT_OBJECT_0 => {
                let stop = timestamp()?;
                for _ in 0..2 {
                    if observer.checkpoint(stop).is_ok() {
                        return Ok(0);
                    }
                }
                observer.checkpoint(stop)?;
                break;
            }
            WAIT_TIMEOUT => {
                let now = timestamp()?;
                let _ = observer.checkpoint(now);
                next = now + INTERVAL;
            }
            1 => {
                let mut msg = MSG::default();
                // SAFETY: messages are removed and dispatched on the owning thread.
                unsafe {
                    while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        if msg.message == WM_QUIT {
                            return Ok(0);
                        }
                        DispatchMessageW(&msg);
                    }
                }
            }
            _ => return Err(io::Error::last_os_error().into()),
        }
    }
    Ok(0)
}

#[cfg(test)]
pub(crate) mod fixture;

#[cfg(test)]
mod tests {
    use super::*;
    mod cases;
    #[test]
    fn keeps_utf8_bom_and_escaped_ascii_key_compatibility() {
        let s = Snapshot::parse(b"\xef\xbb\xbf{\"Repo-\\u0041\":97500000}").unwrap();
        assert_eq!(s.get("repo-a"), 97_500_000);
        assert_eq!(format(s.total), "27 часов 5 минут");
        assert_eq!(format(59_999), "0 часов 0 минут");
        assert_eq!(format(60_000), "0 часов 1 минута");
        assert_eq!(format((21 * 60 + 22) * 60_000), "21 час 22 минуты");
        assert_eq!(format((112 * 60 + 11) * 60_000), "112 часов 11 минут");
        assert_eq!(format((24 * 60 + 51) * 60_000), "24 часа 51 минута");
    }
    #[test]
    fn refuses_ambiguous_keys_bad_numbers_and_total_overflow() {
        for input in [
            r#"{"A":0,"a":1}"#,
            r#"{"a":0,"a":1}"#,
            r#"{"..":0}"#,
            r#"{"bad":-0}"#,
            r#"{"x":9223372036854775807,"y":1}"#,
            r#"{"x":1.0}"#,
            r#"{"x":-1}"#,
            r#"{"a":1}[]"#,
        ] {
            assert!(Snapshot::parse(input.as_bytes()).is_err(), "{input}");
        }
    }
}
