//! Optional release-only update engine. The copied helper runs under
//! Minecraft/Personal/Updates and derives all paths from its own location.
use super::{Manifest, Startup};
use crate::{
    Cancelled, Progress,
    native::{Dir, Mutex, bytes_hash, check as check_win32, file_hash, process, wide},
    transport::notify,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File},
    io,
    os::windows::io::AsRawHandle,
    path::Path,
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows_sys::{
    Wdk::Storage::FileSystem::FILE_OPEN,
    Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        Storage::FileSystem::ReplaceFileW,
        System::Threading::WaitForSingleObject,
    },
};

const EXE: &str = "LANMinecraft.exe";
const POINTER: &str = "update.json";
const JOURNAL: &str = "install-journal.json";
const BACKUP: &str = "LANMinecraft.exe.bak";
const CANDIDATE: &str = "LANMinecraft.exe.candidate";
const RESTART: &str = "restart-requested";
const CHANNEL: &str = "https://github.com/MarkZamore/LANMinecraft/releases/download/latest/";
const TRANSITION: &str = "rust-install.json";
const BLOCKED: &str = "failed-target.json";

struct Store {
    root: Arc<Dir>,
    updates: Arc<Dir>,
    name: String,
    gate: Mutex,
}
impl Store {
    fn open(root: &Path, name: &str) -> Result<Self> {
        ensure!(
            name.to_ascii_lowercase().ends_with(".exe") && !name.contains(['/', '\\', ':', '\0']),
            "Недопустимое имя приложения"
        );
        let root = Dir::replacement_root(root)?;
        let updates = root.personal()?.child("Updates")?;
        let gate = Mutex::new(&format!(
            r"Local\LANMinecraft.Update.{}",
            bytes_hash(root.path.as_os_str().as_encoded_bytes())
        ))?;
        Ok(Self {
            root,
            updates,
            name: name.to_string(),
            gate,
        })
    }
    fn current(root: &Path) -> Result<Self> {
        let exe = env::current_exe()?.canonicalize()?;
        let store = Self::open(
            root,
            exe.file_name()
                .and_then(|s| s.to_str())
                .context("Имя приложения")?,
        )?;
        ensure!(
            exe.parent() == Some(&store.root.path),
            "Приложение запущено из другой папки"
        );
        Ok(store)
    }
    fn transaction(&self) -> Result<Option<Transaction>> {
        self.updates
            .bytes(TRANSITION, 64 * 1024)?
            .map(|b| {
                let tx: Transaction = serde_json::from_slice(&b)?;
                ensure!(
                    tx.name == self.name
                        && tx.previous.len() == 64
                        && tx.previous.bytes().all(|c| c.is_ascii_hexdigit()),
                    "Недопустимый журнал замены"
                );
                Manifest::parse(&serde_json::to_vec(&tx.target)?)?;
                Ok(tx)
            })
            .transpose()
    }

    fn save(&self, tx: &Transaction) -> Result<()> {
        self.updates
            .write_atomic(TRANSITION, &serde_json::to_vec(tx)?)
    }
    fn legacy_active(&self) -> Result<bool> {
        let Some(bytes) = self.updates.bytes(JOURNAL, 64 * 1024)? else {
            return Ok(false);
        };
        let json: serde_json::Value =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?;
        if !matches!(json["status"].as_str(), Some("Scheduled" | "Applying")) {
            return Ok(false);
        }
        let id = json["helperProcessId"].as_u64().unwrap_or(0);
        if id != 0 {
            return Ok(process(u32::try_from(id)?).is_ok_and(|(handle, _)| {
                // SAFETY: borrowed process handle lives through the nonblocking query.
                unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
            }));
        }
        let metadata = self
            .updates
            .read(JOURNAL)?
            .context("Журнал исчез")?
            .metadata()?;
        Ok(metadata.modified()?.elapsed().unwrap_or_default() < Duration::from_secs(120))
    }

    fn rejected(&self, manifest: &Manifest) -> Result<bool> {
        Ok(self
            .updates
            .bytes(BLOCKED, 1024 * 1024)?
            .is_some_and(|bytes| {
                Manifest::parse(&bytes)
                    .is_ok_and(|bad| bad.sha256.eq_ignore_ascii_case(&manifest.sha256))
            }))
    }

    fn ready(&self, commit: &str) -> Result<Option<Manifest>> {
        if let Some(dir) = self.updates.directory("Ready", FILE_OPEN)?
            && let Some(m) = pair(&dir, commit)?
            && !self.rejected(&m)?
        {
            return Ok(Some(m));
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.updates.path)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name.starts_with(".ready-") || name.starts_with(".previous-") {
                names.push((entry.metadata()?.modified()?, name));
            }
        }
        names.sort_unstable_by(|a, b| b.cmp(a));
        let sources = names.into_iter().map(|(_, s)| Some(s)).chain([None]);
        for source in sources {
            let dir = if let Some(name) = source {
                let Some(dir) = self.updates.directory(&name, FILE_OPEN)? else {
                    continue;
                };
                dir
            } else {
                self.updates.clone()
            };
            if let Some(m) = pair(&dir, commit)?
                && !self.rejected(&m)?
            {
                self.promote(&dir, &m)?;
                return Ok(Some(m));
            }
        }
        Ok(None)
    }

    fn promote(&self, source: &Arc<Dir>, manifest: &Manifest) -> Result<()> {
        let from = verified(source, EXE, &manifest.sha256, Some(manifest.size_bytes))?;
        let ready = self.updates.child("Ready")?;
        ready.copy_atomic(EXE, &from)?;
        verified(&ready, EXE, &manifest.sha256, Some(manifest.size_bytes))?;
        ready.write_atomic(POINTER, &serde_json::to_vec(manifest)?)?;
        drop(from);
        // If power fails before the new pair is complete, source remains
        // intact. Remove only the recognized pair after durable publication.
        source.remove(EXE)?;
        source.remove(POINTER)?;
        Ok(())
    }

    fn launch_helper(&self, tx: &Transaction) -> Result<()> {
        let helper = tx.helper_name();
        let original = verified(&self.root, &self.name, &tx.previous, None)?;
        self.updates.copy_atomic(&helper, &original)?;
        let _guard = verified(&self.updates, &helper, &tx.previous, None)?;
        self.start_helper(tx)
    }
    fn start_helper(&self, tx: &Transaction) -> Result<()> {
        let name = tx.helper_name();
        let _guard = verified(&self.updates, &name, &tx.previous, None)?;
        self.save(tx)?;
        Command::new(self.updates.path.join(name))
            .arg("--apply-rust-update")
            .current_dir(&self.root.path)
            .spawn()?;
        Ok(())
    }
    fn fail(&self, tx: &Transaction) -> Result<()> {
        // Quarantine the identity, not just this download. It must stay
        // blocked even if a later poll still returns the same pointer.
        self.updates
            .write_atomic(BLOCKED, &serde_json::to_vec(&tx.target)?)?;
        if !matches_hash(&self.root, &self.name, &tx.previous)? {
            let _ = verified(&self.updates, BACKUP, &tx.previous, None)?;
            if self.root.read(&self.name)?.is_some() {
                replace(
                    &self.root.path.join(&self.name),
                    &self.updates.path.join(BACKUP),
                    None,
                )?;
            } else {
                fs::rename(
                    self.updates.path.join(BACKUP),
                    self.root.path.join(&self.name),
                )?;
            }
        }
        let _ = verified(&self.root, &self.name, &tx.previous, None)?;
        self.finish(tx)?;
        Ok(())
    }
    fn finish(&self, tx: &Transaction) -> Result<()> {
        if let Some(ready) = self.updates.directory("Ready", FILE_OPEN)?
            && matches_hash(&ready, EXE, &tx.target.sha256)?
        {
            ready.remove(EXE)?;
            ready.remove(POINTER)?;
        }
        if matches_hash(&self.updates, BACKUP, &tx.previous)? {
            self.updates.remove(BACKUP)?;
        }
        if matches_hash(&self.updates, CANDIDATE, &tx.target.sha256)? {
            self.updates.remove(CANDIDATE)?;
        }
        self.updates.remove(RESTART)?;
        self.updates.remove(TRANSITION)?;
        // A running helper cannot remove itself. An ordinary later start
        // cleans that verified file after the image mapping is released.
        let helper = tx.helper_name();
        if matches_hash(&self.updates, &helper, &tx.previous)? {
            let _ = self.updates.remove(&helper);
        }
        Ok(())
    }
    fn clean_helpers(&self) -> Result<()> {
        for entry in fs::read_dir(&self.updates.path)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(hash) = name
                .strip_prefix("apply-")
                .and_then(|s| s.strip_suffix(".exe"))
                && hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && matches_hash(&self.updates, name, hash)?
            {
                let _ = self.updates.remove(name);
            }
        }
        Ok(())
    }
}

fn pair(dir: &Dir, commit: &str) -> Result<Option<Manifest>> {
    let Some(bytes) = dir.bytes(POINTER, 1024 * 1024)? else {
        return Ok(None);
    };
    let Ok(m) = Manifest::parse(&bytes) else {
        return Ok(None);
    };
    if !m.available(commit) {
        return Ok(None);
    }
    let Some(file) = dir.read(EXE)? else {
        return Ok(None);
    };
    if file.metadata()?.len() != m.size_bytes || !file_hash(&file)?.eq_ignore_ascii_case(&m.sha256)
    {
        return Ok(None);
    }
    Ok(Some(m))
}

fn matches_hash(dir: &Dir, name: &str, hash: &str) -> Result<bool> {
    let Some(file) = dir.read(name)? else {
        return Ok(false);
    };
    Ok(file_hash(&file)?.eq_ignore_ascii_case(hash))
}

fn verified(dir: &Dir, name: &str, hash: &str, length: Option<u64>) -> Result<File> {
    let file = dir
        .read(name)?
        .with_context(|| format!("Не найден файл {name}"))?;
    ensure!(
        length.is_none_or(|size| file.metadata().is_ok_and(|m| m.len() == size))
            && file_hash(&file)?.eq_ignore_ascii_case(hash),
        "Контрольная сумма не совпала для {name}"
    );
    Ok(file)
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Scheduled,
    Applying,
    AwaitingLaunch,
    Trying,
    Rollback,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transaction {
    phase: Phase,
    target: Manifest,
    previous: String,
    name: String,
    restart: bool,
    source_pid: u32,
    source_born: u64,
    helper_pid: u32,
    helper_born: u64,
}

impl Transaction {
    fn helper_name(&self) -> String {
        format!("apply-{}.exe", self.previous)
    }
    fn helper_live(&self) -> bool {
        process(self.helper_pid).is_ok_and(|(handle, birth)| {
            // SAFETY: the process handle is alive and is queried synchronously.
            birth == self.helper_born
                && unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
        })
    }
    fn wait_for_source(&self) -> Result<()> {
        if let Ok((handle, birth)) = process(self.source_pid)
            && birth == self.source_born
        {
            // SAFETY: wait only on the verified original PID/creation-time pair.
            ensure!(
                unsafe { WaitForSingleObject(handle.as_raw_handle(), 120_000) } == WAIT_OBJECT_0,
                "Предыдущий процесс не завершился"
            );
        }
        Ok(())
    }
}

pub fn prestart(root: &Path, current: &str, game_in_use: bool) -> Result<Startup> {
    if current.is_empty() {
        return Ok(Startup::Continue);
    }
    let store = Store::current(root)?;
    let _guard = store
        .gate
        .lock(5000)?
        .context("Установка обновления занята")?;
    if store.legacy_active()? {
        store.updates.write_atomic(RESTART, b"1")?;
        return Ok(Startup::Exit);
    }
    if let Some(mut tx) = store.transaction()? {
        let new = matches_hash(&store.root, &store.name, &tx.target.sha256)?;
        if new && matches!(tx.phase, Phase::AwaitingLaunch | Phase::Applying) {
            tx.phase = Phase::Trying;
            store.save(&tx)?;
            return Ok(Startup::Continue);
        }
        if tx.helper_live() {
            if new && tx.phase == Phase::Trying {
                return Ok(Startup::Continue);
            }
            store.updates.write_atomic(RESTART, b"1")?;
            return Ok(Startup::Exit);
        }
        if new {
            tx.phase = Phase::Rollback;
            tx.restart = true;
            tx.source_pid = std::process::id();
            tx.source_born = process(tx.source_pid)?.1;
            store.start_helper(&tx)?;
            return Ok(Startup::Exit);
        }
        ensure!(
            matches_hash(&store.root, &store.name, &tx.previous)?,
            "Неизвестная версия после обновления"
        );
        store.fail(&tx)?;
    }
    store.clean_helpers()?;
    if env::args_os().any(|a| a.to_string_lossy().starts_with("--skip-prestart-update=")) {
        return Ok(Startup::Continue);
    }
    let Some(ready) = store.ready(current)? else {
        return Ok(Startup::Continue);
    };
    if game_in_use {
        return Ok(Startup::WaitForGame);
    }
    schedule(&store, ready, true)?;
    Ok(Startup::Exit)
}

pub fn install(root: &Path, current: &str, restart: bool) -> Result<()> {
    ensure!(!current.is_empty(), "Нет идентификатора выпуска");
    let store = Store::current(root)?;
    let _guard = store
        .gate
        .lock(5000)?
        .context("Установка обновления занята")?;
    ensure!(
        store.transaction()?.is_none() && !store.legacy_active()?,
        "Установка уже выполняется"
    );
    let ready = store
        .ready(current)?
        .context("Нет проверенного обновления")?;
    schedule(&store, ready, restart)
}

fn schedule(store: &Store, target: Manifest, restart: bool) -> Result<()> {
    let pid = std::process::id();
    let previous = file_hash(
        &store
            .root
            .read(&store.name)?
            .context("Не найден запущенный файл")?,
    )?;
    ensure!(
        !previous.eq_ignore_ascii_case(&target.sha256),
        "Совпадающий файл обновления"
    );
    ensure!(
        store.updates.read(BACKUP)?.is_none(),
        "Сохранена резервная копия незавершённой установки"
    );
    store.updates.remove(RESTART)?;
    let tx = Transaction {
        phase: Phase::Scheduled,
        target,
        previous,
        name: store.name.clone(),
        restart,
        source_pid: pid,
        source_born: process(pid)?.1,
        helper_pid: 0,
        helper_born: 0,
    };
    store.launch_helper(&tx)
}

pub fn confirm(root: &Path) -> Result<()> {
    let store = Store::current(root)?;
    let _guard = store
        .gate
        .lock(5000)?
        .context("Установка обновления занята")?;
    if let Some(tx) = store.transaction()?
        && tx.phase == Phase::Trying
    {
        verified(
            &store.root,
            &store.name,
            &tx.target.sha256,
            Some(tx.target.size_bytes),
        )?;
        store.finish(&tx)?;
    }
    Ok(())
}

fn replace(target: &Path, candidate: &Path, backup: Option<&Path>) -> Result<()> {
    let backup = backup.map(wide);
    // SAFETY: the immutable, nul-terminated UTF-16 arguments remain live
    // through ReplaceFileW. Parents are locked by the store.
    check_win32(unsafe {
        ReplaceFileW(
            wide(target).as_ptr(),
            wide(candidate).as_ptr(),
            backup.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    })?;
    Ok(())
}

fn apply(store: &Store, tx: &Transaction) -> Result<()> {
    let ready = store
        .updates
        .directory("Ready", FILE_OPEN)?
        .context("Пакет обновления отсутствует")?;
    let payload = verified(&ready, EXE, &tx.target.sha256, Some(tx.target.size_bytes))?;
    store.updates.copy_atomic(CANDIDATE, &payload)?;
    let target = store.root.path.join(&store.name);
    let candidate = store.updates.path.join(CANDIDATE);
    let backup = store.updates.path.join(BACKUP);
    for attempt in 0..10 {
        verified(
            &store.updates,
            CANDIDATE,
            &tx.target.sha256,
            Some(tx.target.size_bytes),
        )?;
        verified(&store.root, &store.name, &tx.previous, None)?;
        ensure!(
            store.updates.read(BACKUP)?.is_none(),
            "Резервная копия занята"
        );
        match replace(&target, &candidate, Some(&backup)) {
            Ok(()) => break,
            Err(e)
                if attempt < 9
                    && e.downcast_ref::<io::Error>()
                        .is_some_and(|e| matches!(e.raw_os_error(), Some(32 | 33 | 1175))) =>
            {
                thread::sleep(Duration::from_millis(500))
            }
            Err(e) => return Err(e),
        }
    }
    verified(
        &store.root,
        &store.name,
        &tx.target.sha256,
        Some(tx.target.size_bytes),
    )?;
    verified(&store.updates, BACKUP, &tx.previous, None)?;
    Ok(())
}

fn restart(store: &Store, tx: &Transaction, rollback: bool) -> Result<Child> {
    let hash = if rollback {
        &tx.previous
    } else {
        &tx.target.sha256
    };
    let _guard = verified(&store.root, &store.name, hash, None)?;
    let mut cmd = Command::new(store.root.path.join(&store.name));
    if rollback {
        cmd.arg(format!("--skip-prestart-update={}", tx.target.commit_sha));
    }
    Ok(cmd.current_dir(&store.root.path).spawn()?)
}

pub(crate) fn helper() -> Result<i32> {
    let exe = env::current_exe()?.canonicalize()?;
    let root = exe.ancestors().nth(4).context("Неверная папка помощника")?;
    let updates = exe.parent().context("Неверная папка обновления")?;
    ensure!(
        updates == root.join("Minecraft/Personal/Updates"),
        "Путь помощника не совпадает"
    );
    let first = Dir::replacement_root(root)?.personal()?.child("Updates")?;
    let tx: Transaction =
        serde_json::from_slice(&first.bytes(TRANSITION, 64 * 1024)?.context("Нет задания")?)?;
    let store = Store::open(root, &tx.name)?;
    let mut tx = {
        let _guard = store
            .gate
            .lock(5000)?
            .context("Установка обновления занята")?;
        let mut tx = store.transaction()?.context("Нет транзакции")?;
        ensure!(
            exe == updates.join(tx.helper_name())
                && matches!(tx.phase, Phase::Scheduled | Phase::Rollback),
            "Неверный помощник"
        );
        verified(&store.updates, &tx.helper_name(), &tx.previous, None)?;
        tx.helper_pid = std::process::id();
        tx.helper_born = process(tx.helper_pid)?.1;
        if tx.phase == Phase::Scheduled {
            tx.phase = Phase::Applying
        }
        store.save(&tx)?;
        tx
    };
    tx.wait_for_source()?;
    let child = {
        let _guard = store
            .gate
            .lock(5000)?
            .context("Установка обновления занята")?;
        let mut restart_requested = tx.restart || store.updates.read(RESTART)?.is_some();
        let result = if tx.phase == Phase::Rollback {
            Err(anyhow::anyhow!("Не подтверждён первый запуск"))
        } else {
            apply(&store, &tx)
        };
        if let Err(error) = result {
            let _ = store.updates.write_atomic(
                "update.log",
                format!(
                    "Не удалось установить обновление {}. {error:#}\n",
                    tx.target.release_number
                )
                .as_bytes(),
            );
            store.fail(&tx)?;
            if restart_requested {
                restart(&store, &tx, true)?;
            }
            return Ok(1);
        }
        restart_requested |= store.updates.read(RESTART)?.is_some();
        tx.phase = if restart_requested {
            Phase::Trying
        } else {
            Phase::AwaitingLaunch
        };
        store.save(&tx)?;
        if !restart_requested {
            return Ok(0);
        }
        match restart(&store, &tx, false) {
            Ok(child) => child,
            Err(e) => {
                store.fail(&tx)?;
                restart(&store, &tx, true)?;
                return Err(e);
            }
        }
    };
    monitor(&store, &tx, child)
}

fn monitor(store: &Store, tx: &Transaction, mut child: Child) -> Result<i32> {
    loop {
        thread::sleep(Duration::from_millis(250));
        let _guard = store
            .gate
            .lock(5000)?
            .context("Установка обновления занята")?;
        if store.transaction()?.is_none() {
            return Ok(0);
        }
        if child.try_wait()?.is_some() {
            store.fail(tx)?;
            restart(store, tx, true)?;
            return Ok(1);
        }
    }
}

async fn wait_with_progress<T>(
    operation: impl Future<Output = Result<T>>,
    cancel: &AtomicBool,
    interval: Duration,
    mut keep_going: impl FnMut() -> bool,
) -> Result<T> {
    tokio::pin!(operation);
    loop {
        tokio::select! {
            result = &mut operation => return result,
            _ = tokio::time::sleep(interval) => {
                if !keep_going() {
                    cancel.store(true, Ordering::Release);
                    return Err(Cancelled.into());
                }
            }
        }
    }
}

/// Run from the dedicated update worker, never the UI thread. The launcher
/// chooses when to retry an unavailable service or to defer installation.
pub fn check(
    root: &Path,
    current: &str,
    mut progress: impl FnMut(Progress) -> bool,
) -> Result<Option<Manifest>> {
    if current.is_empty() {
        return Ok(None);
    }
    let store = Store::current(root)?;
    let cached = {
        let _guard = store
            .gate
            .lock(5000)?
            .context("Установка обновления занята")?;
        ensure!(
            store.transaction()?.is_none(),
            "Обновление ожидает подтверждения"
        );
        store.ready(current)?
    };
    let cancel = AtomicBool::new(false);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let checking = Progress {
            stage: "Проверяем обновления",
            downloaded: 0,
            total: 0,
        };
        if !progress(checking) {
            return Err(Cancelled.into());
        }
        let client = lm_io::Http::new()?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let url = format!("{CHANNEL}{POINTER}?cache={stamp}");
        let timeout = Duration::from_secs(if cached.is_some() { 5 } else { 20 });
        let data = tokio::time::timeout(
            timeout,
            wait_with_progress(
                client.get(&url, 1024 * 1024, &cancel),
                &cancel,
                Duration::from_millis(250),
                || progress(checking),
            ),
        )
        .await??;
        let m = Manifest::parse(&data)?;
        if !m.available(current)
            || store.rejected(&m)?
            || cached.as_ref().is_some_and(|old| {
                old.release_number > m.release_number
                    || (old.commit_sha.eq_ignore_ascii_case(&m.commit_sha)
                        && old.sha256.eq_ignore_ascii_case(&m.sha256))
            })
        {
            return Ok(cached.clone());
        }
        let dir = store.updates.child(&format!(".ready-{}", m.sha256))?;
        let bytes = AtomicU64::new(0);
        let on_bytes = |n| {
            // Http reports each individual chunk.
            bytes.fetch_add(n, Ordering::Relaxed);
        };
        let url = format!("{CHANNEL}{EXE}");
        let destination = dir.path.join(EXE);
        let stage = "Загружаем обновление";
        notify(&mut progress, stage, 0, m.size_bytes)?;
        let task = client.download(
            &url,
            &destination,
            Some(m.size_bytes),
            Some(&m.sha256),
            &cancel,
            &on_bytes,
        );
        wait_with_progress(task, &cancel, Duration::from_millis(100), || {
            progress(Progress {
                stage,
                downloaded: bytes.load(Ordering::Relaxed),
                total: m.size_bytes,
            })
        })
        .await?;
        notify(&mut progress, stage, m.size_bytes, m.size_bytes)?;
        let _guard = store
            .gate
            .lock(5000)?
            .context("Установка обновления занята")?;
        ensure!(store.transaction()?.is_none(), "Установка уже выполняется");
        dir.write_atomic(POINTER, &data)?;
        store.promote(&dir, &m)?;
        Ok(Some(m))
    });
    match result {
        Err(error) if cached.is_some() && !error.is::<Cancelled>() => Ok(cached),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_interrupts_a_stalled_manifest_without_an_endpoint() {
        let cancel = AtomicBool::new(false);
        let waiting = wait_with_progress(
            std::future::pending::<Result<()>>(),
            &cancel,
            Duration::from_millis(5),
            || false,
        );
        let error = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("hung waiting for the manifest")
            .unwrap_err();
        assert!(error.is::<Cancelled>());
        assert!(cancel.load(Ordering::Acquire));
    }
}
