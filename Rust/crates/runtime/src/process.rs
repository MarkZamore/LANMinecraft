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
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt};
#[cfg(test)]
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::*,
};

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
pub struct GameSession {
    #[serde(alias = "processId")]
    pub process_id: u32,
    #[serde(alias = "startedUtc")]
    pub started_utc: DateTime<Utc>,
    #[serde(alias = "packRelativePath")]
    pub pack_relative_path: String,
    #[serde(
        alias = "playtimeRepository",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub playtime_repository: Option<String>,
    #[serde(alias = "componentHashes", default)]
    pub component_hashes: Vec<String>,
    #[serde(alias = "componentRevision", default)]
    pub component_revision: Option<String>,
}

fn probe(pid: u32) -> Result<Option<DateTime<Utc>>> {
    // A monitor may keep the process object and PID after the JVM exits.
    // Test the same handle before and after the image/time queries: the
    // image can stop being available while the process is shutting down.
    // SAFETY: the PID is numeric. The resulting handle is owned exactly once.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(None);
        }
        return Err(error.into());
    }
    // SAFETY: OpenProcess returned a non-null owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let exited = || -> std::io::Result<bool> {
        // SAFETY: the process handle remains live and has SYNCHRONIZE access.
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(std::io::Error::last_os_error()),
        }
    };
    if exited()? {
        return Ok(None);
    }
    let mut started = FILETIME::default();
    let mut end = started;
    let mut kernel = started;
    let mut user = started;
    let mut wide = vec![0; 32768];
    let mut count = wide.len() as u32;
    // SAFETY: the handle and writable result buffers live through both queries.
    let valid = unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut started,
            &mut end,
            &mut kernel,
            &mut user,
        ) != 0
            && QueryFullProcessImageNameW(handle.as_raw_handle(), 0, wide.as_mut_ptr(), &mut count)
                != 0
    };
    if exited()? {
        return Ok(None);
    }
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

fn same_start(session: &GameSession, start: DateTime<Utc>) -> bool {
    (session.started_utc - start)
        .num_milliseconds()
        .unsigned_abs()
        < 1500
}

// 558 retired stale notes during discovery. A restarted launcher no longer
// owns the original child handle, so recheck the exact file AND process.
fn retire_closed(root: &Path, path: &Path, id: u32, observed: Option<DateTime<Utc>>) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ, FileDispositionInfo,
        GetFileInformationByHandle, SetFileInformationByHandle,
    };
    ensure!(
        id != 0
            && path
                .file_name()
                .is_some_and(|n| n == format!("{id}.json").as_str())
    );
    let _parents = lm_io::guard_existing_parents(root, path)?;
    let mut file = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file stays open and info is writable throughout the call.
    ensure!(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0);
    ensure!(info.nNumberOfLinks == 1 && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0);
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= 1 << 20);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let session: GameSession =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))?;
    segment(&session.pack_relative_path)?;
    ensure!(
        session.process_id == id
            && session.started_utc.timestamp() > 0
            && session.started_utc <= Utc::now()
    );
    ensure!(observed.is_none_or(|start| !same_start(&session, start)) && probe(id)? == observed);
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: delete only this verified handle, never a reopened path. The
    // sharing mode excludes both replacement and mutation during validation.
    ensure!(
        unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                std::ptr::from_ref(&disposition).cast(),
                size_of_val(&disposition) as u32,
            )
        } != 0
    );
    Ok(())
}

/// Enumerate live clients. Retire confirmed stale notes on a best-effort
/// basis, preserving errors that prevent verification of a running game.
pub fn live_sessions(root: &Path) -> Result<Vec<GameSession>> {
    let dir = safe_join(root, Path::new("Personal/ClientSessions"))?;
    let mut sessions = Vec::new();
    if !dir.exists() {
        return Ok(sessions);
    }
    for item in fs::read_dir(&dir)? {
        let item = item?;
        let path = item.path();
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
        let Some(start) = probe(id)? else {
            let _ = retire_closed(root, &path, id, None);
            continue;
        };
        let path = safe_join(&dir, Path::new(&item.file_name()))?;
        let session: GameSession = serde_json::from_value(json_file(&path, 1 << 20)?)?;
        if id == session.process_id && same_start(&session, start) {
            segment(&session.pack_relative_path)?;
            sessions.push(session);
        } else if id == session.process_id {
            let _ = retire_closed(root, &path, id, Some(start));
        }
    }
    Ok(sessions)
}

#[test]
fn exited_session_with_retained_process_handle_is_not_live() -> Result<()> {
    use std::{os::windows::fs::OpenOptionsExt, process::Command};

    const HELPER: &str = "java-session-held-test.exe";
    let exe = std::env::current_exe()?;
    if exe.file_name().unwrap() == HELPER {
        // The test parent's wait closes this pipe, ending our synthetic client.
        std::io::stdin().read_to_end(&mut Vec::new())?;
        return Ok(());
    }
    let root = OwnedPath::directory(exe.parent().unwrap(), "session-probe")?;
    let helper = root.0.join(HELPER);
    fs::copy(exe, &helper)?;
    let mut child = Command::new(helper)
        .args([
            "--exact",
            "process::exited_session_with_retained_process_handle_is_not_live",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let pid = child.id();
    let start = probe(pid)?.context("The test child is not live")?;
    let path = root.0.join(format!("Personal/ClientSessions/{pid}.json"));
    let record = serde_json::json!({
        "ProcessId": pid, "StartedUtc": start, "PackRelativePath": "QA"
    });
    write_json(&path, &serde_json::json!({}))?;
    assert!(live_sessions(&root.0).is_err());
    let mut legacy = serde_json::json!({
        "processId": pid, "startedUtc": start, "packRelativePath": "QA",
        "playtimeRepository": "Test"
    });
    write_json(&path, &legacy)?;
    assert_eq!(
        live_sessions(&root.0)?[0].playtime_repository.as_deref(),
        Some("Test")
    );
    legacy["ProcessId"] = 0.into();
    write_json(&path, &legacy)?;
    assert!(live_sessions(&root.0).is_err());
    assert_eq!(json_file(&path, 1 << 20)?, legacy);
    write_json(&path, &record)?;
    // Simulate a fresh session being registered between the initial probe
    // and the attempt to discard a previous note for the same PID.
    assert!(retire_closed(&root.0, &path, pid, None).is_err());
    assert!(retire_closed(&root.0, &path, pid, Some(start)).is_err());
    assert_eq!(live_sessions(&root.0)?.len(), 1);
    assert!(child.wait()?.success());
    // SAFETY: Child still owns a process handle even after wait() returned.
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    let held = File::options().read(true).share_mode(1).open(&path)?;
    assert!(live_sessions(&root.0)?.is_empty());
    assert_eq!(json_file(&path, 1 << 20)?, record);
    drop(held);
    let link = path.with_extension("other");
    fs::hard_link(&path, &link)?;
    assert!(live_sessions(&root.0)?.is_empty() && path.exists());
    fs::remove_file(link)?;
    for broken in [
        serde_json::json!({}),
        serde_json::json!({"ProcessId":0, "StartedUtc":start, "PackRelativePath":"QA"}),
        serde_json::json!({"ProcessId":pid, "StartedUtc":start, "PackRelativePath":".."}),
    ] {
        write_json(&path, &broken)?;
        assert!(live_sessions(&root.0)?.is_empty());
        assert_eq!(json_file(&path, 1 << 20)?, broken);
    }
    write_json(&path, &record)?;
    assert!(live_sessions(&root.0)?.is_empty() && !path.exists());
    drop(child);
    Ok(())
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
use lm_steam::notices::network_session_file;
#[test]
fn only_session_owned_network_files_are_removed() {
    for file in [
        "network.request",
        "network.tsv",
        "direct-76561198000000001.tsv",
        "network-19683.tmp",
    ] {
        assert!(network_session_file(file));
    }
    for file in [
        "network.log",
        "direct-.tsv",
        "direct-123.tsv.bak",
        "direct-user.tsv",
        "network-data.tmp",
    ] {
        assert!(!network_session_file(file));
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
        if let Some(dir) = &self.notice_directory
            && safe_join(dir, Path::new("session.json")).is_ok()
        {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name();
                if name.to_str().is_some_and(network_session_file)
                    && let Ok(path) = safe_join(dir, Path::new(&name))
                {
                    let _ = fs::remove_file(path);
                }
            }
            for name in [
                "session.json",
                "portable-direct-agent.jar",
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
