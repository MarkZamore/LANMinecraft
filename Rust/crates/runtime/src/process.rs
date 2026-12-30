//! A PID is never enough evidence of process identity.
#[cfg(test)]
#[path = "local_test.rs"]
mod local_test;
use crate::{
    MemoryIssue, PreparedGame,
    placement::Tracker,
    store::*,
    termination::{ShutdownGuard, main_finished},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use lm_io::safe_join;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME},
    System::Threading::*,
};

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
pub struct GameSession {
    pub process_id: u32,
    pub started_utc: DateTime<Utc>,
    pub pack_relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playtime_repository: Option<String>,
    #[serde(default)]
    pub component_hashes: Vec<String>,
    #[serde(default)]
    pub component_revision: Option<String>,
}

fn probe(pid: u32) -> Result<Option<DateTime<Utc>>> {
    let mut started = FILETIME::default();
    let mut exited = started;
    let mut kernel = started;
    let mut user = started;
    let mut wide = vec![0; 32768];
    let mut count = wide.len() as u32;
    // SAFETY: handle is used only for queries and closed once on every successful open.
    let valid = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(87) {
                return Ok(None);
            }
            return Err(error.into());
        }
        let ok = GetProcessTimes(handle, &mut started, &mut exited, &mut kernel, &mut user) != 0
            && QueryFullProcessImageNameW(handle, 0, wide.as_mut_ptr(), &mut count) != 0;
        CloseHandle(handle);
        ok
    };
    ensure!(valid, "Не удалось проверить игровой процесс");
    if !Path::new(&String::from_utf16_lossy(&wide[..count as usize]))
        .file_name()
        .is_some_and(|s| s.to_string_lossy().to_ascii_lowercase().starts_with("java"))
    {
        return Ok(None);
    }
    let ticks = ((started.dwHighDateTime as i64) << 32) | started.dwLowDateTime as i64;
    let unix = ticks - 116444736000000000;
    Ok(DateTime::from_timestamp(
        unix / 10_000_000,
        (unix % 10_000_000) as u32 * 100,
    ))
}
pub fn live_sessions(root: &Path) -> Result<Vec<GameSession>> {
    let dir = safe_join(root, Path::new("Personal/ClientSessions"))?;
    let mut sessions = Vec::new();
    if !dir.exists() {
        return Ok(sessions);
    }
    for item in fs::read_dir(&dir)? {
        let item = item?;
        let path = safe_join(&dir, Path::new(&item.file_name()))?;
        if path.extension().is_none_or(|s| s != "json") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|n| n.to_str())
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(start) = probe(id)? else { continue };
        let session: GameSession = serde_json::from_value(json_file(&path, 1 << 20)?)?;
        if id == session.process_id
            && (session.started_utc - start)
                .num_milliseconds()
                .unsigned_abs()
                < 1500
        {
            segment(&session.pack_relative_path)?;
            sessions.push(session);
        }
    }
    Ok(sessions)
}
struct Console {
    file: Option<File>,
    bytes: u64,
    tail: Vec<u8>,
}
impl Console {
    fn new(instance: &Path) -> Result<Self> {
        let logs = safe_join(instance, Path::new("logs"))?;
        fs::create_dir_all(&logs)?;
        let path = safe_join(&logs, Path::new("launcher-console.log"))?;
        if path.exists() {
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
            let _ = fs::rename(&path, logs.join(format!("launcher-console-{stamp}.log")));
        }
        let mut archives: Vec<_> = fs::read_dir(&logs)?
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let n = name.to_string_lossy();
                n.strip_prefix("launcher-console-")
                    .and_then(|s| s.strip_suffix(".log"))
                    .is_some_and(|s| {
                        s.len() == 15 && s.chars().all(|c| c == '-' || c.is_ascii_digit())
                    })
            })
            .map(|e| e.path())
            .collect();
        archives.sort();
        for p in archives.iter().rev().skip(5) {
            let _ = fs::remove_file(p);
        }
        Ok(Self {
            file: File::create_new(path).ok(),
            bytes: 0,
            tail: Vec::new(),
        })
    }
    fn append(&mut self, bytes: &[u8]) {
        self.tail.extend_from_slice(bytes);
        if self.tail.len() > 8192 {
            self.tail.drain(..self.tail.len() - 8192);
        }
        if self.bytes + bytes.len() as u64 > 16 << 20 {
            self.file = None;
        }
        if let Some(file) = &mut self.file {
            let _ = file.write_all(bytes);
            self.bytes += bytes.len() as u64;
        }
    }
}
async fn drain(mut pipe: impl AsyncRead + Unpin, sink: Arc<Mutex<Console>>) {
    let mut buf = [0; 8192];
    while let Ok(n) = pipe.read(&mut buf).await {
        if n == 0 {
            break;
        }
        if let Ok(mut log) = sink.lock() {
            log.append(&buf[..n]);
        }
    }
}
pub struct GameExit {
    pub status: ExitStatus,
    pub ended_after_shutdown: bool,
}

pub struct RunningGame {
    heap_gb: u32,
    readers: Vec<tokio::task::JoinHandle<()>>,
    child: tokio::process::Child,
    session: GameSession,
    path: PathBuf,
    _args: Option<OwnedPath>,
    instance: PathBuf,
    console: Arc<Mutex<Console>>,
    tracker: Tracker,
    pub notice_directory: Option<PathBuf>,
}
impl PreparedGame {
    pub async fn start(mut self) -> Result<RunningGame> {
        let root = &self.request.minecraft;
        let instance = &self.request.instance;
        let console = Arc::new(Mutex::new(Console::new(instance)?));
        self.request.check()?;
        let spawn = |cmd: &mut tokio::process::Command| {
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(false)
                .spawn()
        };
        let mut command = tokio::process::Command::from(self.command);
        let child = match spawn(&mut command) {
            // CreateProcessW may reject the command even if the estimate was below 32767.
            Err(err) if err.raw_os_error() == Some(206) && self.argument_file.is_none() => {
                let (short, file) = crate::arguments::retry_command(
                    command.as_std(),
                    &safe_join(root, Path::new("Launcher"))?,
                    self.java_major,
                    &self.main,
                )?;
                self.argument_file = Some(file);
                self.request.check()?;
                spawn(&mut tokio::process::Command::from(short))
            }
            result => result,
        };
        let mut child = child.map_err(MemoryIssue::start_failure)?;
        let mut readers = Vec::new();
        if let Some(pipe) = child.stdout.take() {
            readers.push(tokio::spawn(drain(pipe, console.clone())));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.push(tokio::spawn(drain(pipe, console.clone())));
        }
        let pid = child
            .id()
            .context("Процесс Minecraft завершился сразу после запуска")?;
        let setup = (|| -> Result<(GameSession, PathBuf)> {
            let session = GameSession {
                process_id: pid,
                started_utc: probe(pid)?.context("Не удалось проверить время запуска Java")?,
                pack_relative_path: self.request.name()?.to_owned(),
                component_hashes: self.components.hashes.clone(),
                component_revision: Some(self.components.revision.clone()),
                playtime_repository: None,
            };
            let path = safe_join(
                root,
                Path::new(&format!("Personal/ClientSessions/{pid}.json")),
            )?;
            write_json(&path, &serde_json::to_value(&session)?)?;
            if let Some(dir) = &self.notice_dir {
                let _ = write_json(
                    &dir.0.join("session.json"),
                    &serde_json::json!({"ProcessId":pid,"StartedUtcTicks":session.started_utc.timestamp_nanos_opt().unwrap_or_default()/100+621355968000000000i64}),
                );
            }
            self.components.commit()?;
            Ok((session, path))
        })();
        let (session, path) = match setup {
            Ok(v) => v,
            Err(e) => {
                let _ = child.kill().await;
                return Err(e);
            }
        };
        let mut game = RunningGame {
            readers,
            heap_gb: self.request.heap_gb,
            child,
            session,
            path,
            instance: instance.clone(),
            console,
            tracker: Tracker::new(root),
            _args: self.argument_file,
            notice_directory: self.notice_dir.map(OwnedPath::release),
        };
        if let Ok(exit) = tokio::time::timeout(Duration::from_secs(2), game.child.wait()).await {
            let status = exit?;
            game.finished().await;
            if let Some(issue) = game.memory_issue() {
                return Err(anyhow::anyhow!("Minecraft завершился при запуске ({status}). Подробности в logs/launcher-console.log.").context(issue));
            }
            bail!(
                "Minecraft завершился при запуске ({status}). Подробности в logs/launcher-console.log."
            );
        }
        Ok(game)
    }
}
impl RunningGame {
    pub fn id(&self) -> u32 {
        self.session.process_id
    }
    pub fn mark_playtime_ready(&self, repo: &str) -> Result<()> {
        ensure!(
            (1..=100).contains(&repo.len())
                && !matches!(repo, "." | "..")
                && repo
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
            "Неизвестный идентификатор сборки"
        );
        let mut session = self.session.clone();
        session.playtime_repository = Some(repo.to_owned());
        write_json(&self.path, &serde_json::to_value(session)?)
    }
    fn forget(&self) {
        if let Ok(s) = json_file(&self.path, 1 << 20)
            .and_then(|v| Ok(serde_json::from_value::<GameSession>(v)?))
            && s.started_utc == self.session.started_utc
        {
            let _ = fs::remove_file(&self.path);
        }
        if let Some(dir) = &self.notice_directory {
            for name in [
                "session.json",
                "notices.properties",
                "style.properties",
                "Roboto-Regular.ttf",
                "Roboto-SemiBold.ttf",
            ] {
                let _ = fs::remove_file(dir.join(name));
            }
            let _ = fs::remove_dir(dir);
        }
    }
    fn tail(&self) -> Result<String> {
        let mut file = File::open(safe_join(&self.instance, Path::new("logs/latest.log"))?)?;
        let meta = file.metadata()?;
        ensure!(
            DateTime::<Utc>::from(meta.modified()?) >= self.session.started_utc,
            "Журнал предыдущей игры"
        );
        file.seek(SeekFrom::Start(meta.len().saturating_sub(65536)))?;
        let mut buf = Vec::new();
        file.take(65536).read_to_end(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
    async fn finished(&mut self) {
        // The final line may still be in a pipe after the last process handle is signalled.
        // Do not wait forever if a spawned helper inherited the pipe.
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            for reader in &mut self.readers {
                let _ = reader.await;
            }
        })
        .await;
        for reader in self.readers.drain(..) {
            reader.abort();
        }
        self.forget();
    }
    fn memory_issue(&self) -> Option<MemoryIssue> {
        let console = self
            .console
            .lock()
            .map(|s| String::from_utf8_lossy(&s.tail).into_owned())
            .unwrap_or_default();
        MemoryIssue::detect(&console, &self.tail().unwrap_or_default(), self.heap_gb)
    }
    pub async fn wait(self) -> Result<ExitStatus> {
        Ok(self.wait_report().await?.status)
    }
    pub async fn wait_report(mut self) -> Result<GameExit> {
        let mut shutdown = ShutdownGuard::default();
        let mut checked = Instant::now();
        let mut ended_after_shutdown = false;
        let mut can_end = true;
        loop {
            if let Ok(result) =
                tokio::time::timeout(Duration::from_millis(500), self.child.wait()).await
            {
                let status = result?;
                self.finished().await;
                if !ended_after_shutdown
                    && !status.success()
                    && let Some(issue) = self.memory_issue()
                {
                    return Err(anyhow::anyhow!(
                        "Minecraft завершился ({status}). Подробности в logs/launcher-console.log."
                    )
                    .context(issue));
                }
                return Ok(GameExit {
                    status,
                    ended_after_shutdown,
                });
            }
            if !can_end {
                continue;
            }
            let visible = self.tracker.tick(self.id());
            if visible {
                shutdown = ShutdownGuard::default();
                continue;
            }
            if checked.elapsed() < Duration::from_secs(5) {
                continue;
            }
            checked = Instant::now();
            let finished = self.tail().is_ok_and(|s| main_finished(&s));
            if shutdown.ready(Instant::now(), !visible, finished) {
                if self.child.try_wait()?.is_some() {
                    continue;
                }
                if self.tracker.tick(self.id()) || !self.tail().is_ok_and(|s| main_finished(&s)) {
                    shutdown = ShutdownGuard::default();
                    continue;
                }
                // Never end an adopted PID, only our own child via its original process handle.
                can_end = false;
                ended_after_shutdown = self.child.start_kill().is_ok();
            }
        }
    }
}
