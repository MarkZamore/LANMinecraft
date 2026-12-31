//! Optional release-only update engine. The copied helper runs under
//! Minecraft/Personal/Updates and derives all paths from its own location.
use super::{Manifest, Progress, Stage, Startup};
use crate::{
    Cancelled,
    native::{Dir, Mutex, bytes_hash, check as check_win32, file_hash, process, wide},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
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
    Wdk::Storage::FileSystem::{FILE_CREATE, FILE_OPEN},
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
    release_floor: u32,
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
            release_floor: env!("LAUNCHER_RELEASE").parse()?,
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
        // A torn or obsolete 558 journal must not prevent startup. Keep the
        // original bytes in place for diagnostics and for a live legacy helper.
        let Some(file) = self.updates.read(JOURNAL)? else {
            return Ok(false);
        };
        let mut bytes = Vec::new();
        file.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 64 * 1024 {
            return Ok(false);
        }
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(
            bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
        ) else {
            return Ok(false);
        };
        if !matches!(json["status"].as_str(), Some("Scheduled" | "Applying")) {
            return Ok(false);
        }
        let date = |key: &str| -> Option<SystemTime> {
            let dt = chrono::DateTime::parse_from_rfc3339(json[key].as_str()?).ok()?;
            UNIX_EPOCH.checked_add(Duration::new(
                dt.timestamp().try_into().ok()?,
                dt.timestamp_subsec_nanos(),
            ))
        };
        let Some(updated) = date("updatedAtUtc") else {
            return Ok(false);
        };
        if !updated
            .elapsed()
            .is_ok_and(|age| age < Duration::from_secs(120))
        {
            return Ok(false);
        }
        let Some(id) = json["helperProcessId"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
        else {
            return Ok(false);
        };
        if id == 0 {
            return Ok(json["status"] == "Scheduled");
        }
        let Some(started) = date("startedAtUtc") else {
            return Ok(false);
        };
        Ok(process(id).is_ok_and(|(handle, birth)| {
            // The 558 helper wrote its PID after it had been launched. A
            // process born outside this interval cannot be that helper.
            let ticks = |t: SystemTime| {
                t.duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_nanos() / 100 + 116_444_736_000_000_000)
            };
            let Some((begin, end)) = ticks(started).zip(ticks(updated)) else {
                return false;
            };
            (begin..=end).contains(&u128::from(birth))
            // SAFETY: the borrowed process handle remains open during the query.
            && unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
        }))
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

    fn eligible(&self, m: &Manifest, current: &str) -> Result<bool> {
        // During publication different caches can briefly serve different
        // releases. Never run a lower release from latest or a stale Ready.
        // An explicit local rollback uses the verified backup independently.
        if m.release_number < self.release_floor || !m.available(current) || self.rejected(m)? {
            return Ok(false);
        }
        Ok(!same_exe(&self.root, &self.name, m)?)
    }

    fn staged(&self, include_ready: bool) -> Result<Vec<(Arc<Dir>, Manifest)>> {
        let mut sources = Vec::new();
        let mut add = |dir: Arc<Dir>| -> Result<()> {
            if let Some(m) = pair(&dir)? {
                sources.push((dir, m));
            }
            Ok(())
        };
        // Retain unrecognized contents in every directory. Only a validated
        // schema-2 manifest and its matching EXE constitute a removable pair.
        add(self.updates.clone())?;
        for entry in fs::read_dir(&self.updates.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if (name.starts_with(".ready-") || name.starts_with(".previous-"))
                && entry.file_type()?.is_dir()
                && !entry.file_type()?.is_symlink()
                && let Some(dir) = self.updates.directory(name, FILE_OPEN)?
            {
                add(dir)?;
            }
        }
        if include_ready && let Some(dir) = self.updates.directory("Ready", FILE_OPEN)? {
            add(dir)?;
        }
        Ok(sources)
    }

    fn discard_obsolete(&self, target: &Manifest, include_ready: bool) -> Result<()> {
        // Remove lower releases first. The current marker remains a ceiling
        // for offline recovery even if cleanup itself gets interrupted.
        let mut entries = self.staged(include_ready)?;
        entries.sort_by_key(|(dir, m)| (m.release_number, dir.path.ends_with("Ready")));
        for (dir, m) in entries {
            if m.release_number <= target.release_number {
                dir.remove(EXE)?;
                dir.remove(POINTER)?;
            }
        }
        Ok(())
    }

    fn ready(&self, commit: &str) -> Result<Option<Manifest>> {
        // A staged backup must not look like a new update on a later offline
        // launch. Prefer the greatest verified release, then canonical Ready.
        let sources = self.staged(true)?;
        let Some((dir, m)) = sources.iter().max_by_key(|(dir, m)| {
            (
                m.release_number,
                dir.path.ends_with("Ready"),
                !m.available(commit),
            )
        }) else {
            return Ok(None);
        };
        if !self.eligible(m, commit)? {
            // Antivirus may hold an obsolete duplicate open. It is ineligible
            // even if the file cannot be removed until a later startup.
            let _ = self.discard_obsolete(m, true);
            return Ok(None);
        }
        if !dir.path.ends_with("Ready") {
            self.promote(dir, m)?;
        }
        if sources.len() > 1 {
            self.discard_obsolete(m, false)?;
        }
        Ok(Some(m.clone()))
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

    fn launch_helper(&self, tx: &mut Transaction) -> Result<()> {
        let helper = tx.helper_name();
        let original = verified(&self.root, &self.name, &tx.previous, None)?;
        self.updates.copy_atomic(&helper, &original)?;
        let _guard = verified(&self.updates, &helper, &tx.previous, None)?;
        self.start_helper(tx)
    }
    fn start_helper(&self, tx: &mut Transaction) -> Result<()> {
        let name = tx.helper_name();
        let _guard = verified(&self.updates, &name, &tx.previous, None)?;
        self.save(tx)?;
        let child = Command::new(self.updates.path.join(name))
            .arg("--apply-rust-update")
            .current_dir(&self.root.path)
            .spawn();
        let child = match child {
            Ok(child) => child,
            Err(e) => {
                if tx.phase == Phase::Scheduled {
                    // The verified Ready pair is still usable on the next attempt.
                    self.updates.remove(TRANSITION)?;
                }
                return Err(e.into());
            }
        };
        // The helper will record itself under the same gate. Publish its
        // identity before releasing the gate too, so another invocation
        // during child startup cannot mistake Scheduled for an orphan.
        if let Ok((_, born)) = process(child.id()) {
            tx.helper_pid = child.id();
            tx.helper_born = born;
            let _ = self.save(tx);
        }
        Ok(())
    }
    fn fail(&self, tx: &Transaction) -> Result<()> {
        // Rollback takes precedence over writing a diagnostic on a full disk.
        let backup = tx.backup_name();
        let unchanged = matches_hash(&self.root, &self.name, &tx.previous)?;
        if unchanged && matches!(tx.phase, Phase::Scheduled | Phase::Applying) {
            // A stopped helper or a sharing violation before ReplaceFile has
            // not tested the new executable. Retain the verified Ready pair
            // and do not blacklist its digest. Only clear this attempt.
            self.updates.remove(RESTART)?;
            self.updates.remove(TRANSITION)?;
            if matches_hash(&self.updates, CANDIDATE, &tx.target.sha256).unwrap_or(false) {
                let _ = self.updates.remove(CANDIDATE);
            }
            return Ok(());
        }
        if !unchanged {
            verified(&self.updates, &backup, &tx.previous, None)?;
            if self.root.read(&self.name)?.is_some() {
                replace(
                    &self.root.path.join(&self.name),
                    &self.updates.path.join(&backup),
                    None,
                )?;
            } else {
                fs::rename(
                    self.updates.path.join(&backup),
                    self.root.path.join(&self.name),
                )?;
            }
        }
        verified(&self.root, &self.name, &tx.previous, None)?;
        let bad = serde_json::to_vec(&tx.target)?;
        let retry = self.updates.write_atomic(BLOCKED, &bad).is_err();
        self.finish(tx)?;
        if retry {
            // Removing the failed candidate may have made enough room.
            let _ = self.updates.write_atomic(BLOCKED, &bad);
        }
        Ok(())
    }
    fn finish(&self, tx: &Transaction) -> Result<()> {
        self.discard_obsolete(&tx.target, true)?;
        let backup = tx.backup_name();
        if matches_hash(&self.updates, &backup, &tx.previous)? {
            self.updates.remove(&backup)?;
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

// A rebuilt pointer with another commit but the same EXE must not
// trigger staging, including on the first run without an update store.
fn same_exe(root: &Dir, name: &str, m: &Manifest) -> Result<bool> {
    let Some(file) = root.read(name)? else {
        return Ok(false);
    };
    Ok(file.metadata()?.len() == m.size_bytes && file_hash(&file)?.eq_ignore_ascii_case(&m.sha256))
}

fn pair(dir: &Dir) -> Result<Option<Manifest>> {
    let Some(file) = dir.read(POINTER)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    let Ok(m) = Manifest::parse(&bytes) else {
        return Ok(None);
    };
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
    Confirmed,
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
    #[serde(default)]
    backup_slot: u32,
}

impl Transaction {
    fn backup_name(&self) -> String {
        match self.backup_slot {
            0 => BACKUP.to_owned(),
            n => format!("{BACKUP}.{n}"),
        }
    }

    fn choose_backup(&mut self, store: &Store) -> Result<()> {
        // An interrupted 558 update can leave a unique rollback image.
        // Reserve an unused leaf for this transaction without touching it.
        for n in 0..=1024 {
            self.backup_slot = n;
            match fs::symlink_metadata(store.updates.path.join(self.backup_name())) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
        }
        anyhow::bail!("Нет свободного имени для резервной копии")
    }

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
    if current.is_empty() || !root.join("Minecraft").try_exists()? {
        return Ok(Startup::Continue);
    }
    let store = Store::current(root)?;
    prestart_store(&store, current, game_in_use)
}

fn prestart_store(store: &Store, current: &str, game_in_use: bool) -> Result<Startup> {
    let _guard = store
        .gate
        .lock(5000)?
        .context("Установка обновления занята")?;
    if store.legacy_active()? {
        store.updates.write_atomic(RESTART, b"1")?;
        return Ok(Startup::Exit);
    }
    // Do not schedule, discard, or try to repair an ambiguous installation
    // from an incomplete journal. Open the current application first.
    // confirm_store() will surface the error after the first frame and
    // prevent a new automatic update until the journal is understood.
    let Ok(transaction) = store.transaction() else {
        return Ok(Startup::Continue);
    };
    if let Some(mut tx) = transaction {
        let new = matches_hash(&store.root, &store.name, &tx.target.sha256)?;
        if tx.phase == Phase::Confirmed {
            ensure!(new, "Изменился подтверждённый файл приложения");
            // Failure to clean up an in-use file can wait for a later startup.
            // A confirmed application must never roll back because of it.
            let _ = store.finish(&tx);
            return Ok(Startup::Continue);
        }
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
            if matches!(tx.phase, Phase::Trying | Phase::Rollback)
                && !matches_hash(&store.updates, &tx.backup_name(), &tx.previous)?
            {
                // Compatibility with an earlier bootstrap which could remove
                // the backup after confirmation but before clearing Trying.
                // The only verified executable must be allowed to start.
                if tx.phase == Phase::Rollback {
                    tx.phase = Phase::Trying;
                    store.save(&tx)?;
                }
                return Ok(Startup::Continue);
            }
            tx.phase = Phase::Rollback;
            tx.restart = true;
            tx.source_pid = std::process::id();
            tx.source_born = process(tx.source_pid)?.1;
            store.start_helper(&mut tx)?;
            return Ok(Startup::Exit);
        }
        ensure!(
            matches_hash(&store.root, &store.name, &tx.previous)?,
            "Неизвестная версия после обновления"
        );
        store.fail(&tx)?;
        if matches!(tx.phase, Phase::Scheduled | Phase::Applying) {
            // Open the working launcher once before retrying on close or a
            // subsequent startup. Never relaunch the helper in this call.
            return Ok(Startup::Continue);
        }
    }
    // At this point recovery has finished and no active transaction
    // requires a particular executable. A locked optional download must
    // not keep the installed launcher from opening. Retry on a later start.
    match discover_update(store, current, game_in_use) {
        Err(error) if matches!(store.transaction(), Ok(None)) => {
            let _ = store.updates.write_atomic(
                "update.log",
                format!("Не удалось подготовить обновление при запуске. {error:#}\n").as_bytes(),
            );
            Ok(Startup::Continue)
        }
        result => result,
    }
}

fn discover_update(store: &Store, current: &str, game_in_use: bool) -> Result<Startup> {
    store.clean_helpers()?;
    if env::args_os().skip(1).any(|a| {
        a.to_string_lossy()
            .split_once('=')
            .is_some_and(|(key, _)| key.eq_ignore_ascii_case("--skip-prestart-update"))
    }) {
        return Ok(Startup::Continue);
    }
    let Some(ready) = store.ready(current)? else {
        return Ok(Startup::Continue);
    };
    if game_in_use {
        return Ok(Startup::WaitForGame);
    }
    schedule(store, ready, true)?;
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
    store.updates.remove(RESTART)?;
    let mut tx = Transaction {
        phase: Phase::Scheduled,
        target,
        previous,
        name: store.name.clone(),
        restart,
        source_pid: pid,
        source_born: process(pid)?.1,
        helper_pid: 0,
        helper_born: 0,
        backup_slot: 0,
    };
    tx.choose_backup(store)?;
    store.launch_helper(&mut tx)
}

pub fn confirm(root: &Path) -> Result<()> {
    if !root.join("Minecraft").try_exists()? {
        return Ok(());
    }
    let store = Store::current(root)?;
    confirm_store(&store)
}

fn confirm_store(store: &Store) -> Result<()> {
    let _guard = store
        .gate
        .lock(5000)?
        .context("Установка обновления занята")?;
    if let Some(mut tx) = store.transaction()?
        && tx.phase == Phase::Trying
    {
        verified(
            &store.root,
            &store.name,
            &tx.target.sha256,
            Some(tx.target.size_bytes),
        )?;
        tx.phase = Phase::Confirmed;
        store.save(&tx)?;
        // The acknowledgement is now durable. A later startup can safely
        // repeat cleanup even after the backup has already been removed.
        let _ = store.finish(&tx);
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
    let backup_name = tx.backup_name();
    let backup = store.updates.path.join(&backup_name);
    for attempt in 0..10 {
        verified(
            &store.updates,
            CANDIDATE,
            &tx.target.sha256,
            Some(tx.target.size_bytes),
        )?;
        verified(&store.root, &store.name, &tx.previous, None)?;
        ensure!(
            store.updates.read(&backup_name)?.is_none(),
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
    verified(&store.updates, &backup_name, &tx.previous, None)?;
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
        crate::private_temp(root)?;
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
        if store.transaction()?.is_none_or(|current| {
            current.phase == Phase::Confirmed
                || current.target != tx.target
                || current.helper_pid != tx.helper_pid
                || current.helper_born != tx.helper_born
        }) {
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

// Keep a single manifest snapshot per attempt. A channel switch can change
// the payload at the same URL. Only bytes from this snapshot may be staged.
trait Source {
    async fn manifest(&self, cancel: &AtomicBool) -> Result<Vec<u8>>;
    async fn download(
        &self,
        manifest: &Manifest,
        destination: &Path,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()>;
}

impl Source for lm_io::Http {
    async fn manifest(&self, cancel: &AtomicBool) -> Result<Vec<u8>> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        self.get(
            &format!("{CHANNEL}{POINTER}?cache={stamp}"),
            1024 * 1024,
            cancel,
        )
        .await
    }
    async fn download(
        &self,
        manifest: &Manifest,
        destination: &Path,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        self.download(
            &format!("{CHANNEL}{EXE}"),
            destination,
            Some(manifest.size_bytes),
            Some(&manifest.sha256),
            cancel,
            progress,
        )
        .await
    }
}

/// Run from the dedicated update worker, never the UI thread. The launcher
/// chooses when to retry an unavailable service or to defer installation.
pub fn check(
    root: &Path,
    current: &str,
    progress: impl FnMut(Progress) -> bool,
) -> Result<Option<Manifest>> {
    if current.is_empty() {
        return Ok(None);
    }
    if !root.join("Minecraft").try_exists()? {
        let exe = env::current_exe()?.canonicalize()?;
        let dir = Dir::replacement_root(root)?;
        ensure!(
            exe.parent() == Some(&dir.path),
            "Приложение запущено из другой папки"
        );
        let name = exe
            .file_name()
            .and_then(|s| s.to_str())
            .context("Имя приложения")?;
        return check_channel(
            ChannelState::Fresh {
                root: &dir,
                name,
                floor: env!("LAUNCHER_RELEASE").parse()?,
                prepare: &|| crate::private_temp(root),
            },
            current,
            progress,
            lm_io::Http::new,
        );
    }
    let store = Store::current(root)?;
    check_with(&store, current, progress, lm_io::Http::new)
}

// A fresh launcher has no update journal, rejected digest or offline
// candidate. Do not create any of those directories to read the pointer.
enum ChannelState<'a> {
    Existing(&'a Store),
    Fresh {
        root: &'a Dir,
        name: &'a str,
        floor: u32,
        prepare: &'a dyn Fn() -> Result<()>,
    },
}

fn check_with<S: Source>(
    store: &Store,
    current: &str,
    progress: impl FnMut(Progress) -> bool,
    source: impl FnOnce() -> Result<S>,
) -> Result<Option<Manifest>> {
    check_channel(ChannelState::Existing(store), current, progress, source)
}

fn check_channel<S: Source>(
    state: ChannelState<'_>,
    current: &str,
    mut progress: impl FnMut(Progress) -> bool,
    source: impl FnOnce() -> Result<S>,
) -> Result<Option<Manifest>> {
    let cached = if let ChannelState::Existing(store) = state {
        let _guard = store
            .gate
            .lock(5000)?
            .context("Установка обновления занята")?;
        ensure!(
            store.transaction()?.is_none(),
            "Обновление ожидает подтверждения"
        );
        store.ready(current)?
    } else {
        None
    };
    let cancel = AtomicBool::new(false);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let checking = Progress {
        stage: cached
            .as_ref()
            .map_or(Stage::Checking, |ready| Stage::Cached(ready.release_number)),
        downloaded: 0,
        total: 0,
    };
    let result = runtime.block_on(async {
        if !progress(checking) {
            return Err(Cancelled.into());
        }
        let client = source()?;
        let timeout = Duration::from_secs(if cached.is_some() { 5 } else { 20 });
        let data = tokio::time::timeout(
            timeout,
            wait_with_progress(
                client.manifest(&cancel),
                &cancel,
                Duration::from_millis(250),
                || progress(checking),
            ),
        )
        .await??;
        if !progress(checking) {
            return Err(Cancelled.into());
        }
        let m = Manifest::parse(&data)?;
        let eligible = match state {
            ChannelState::Existing(store) => store.eligible(&m, current)?,
            ChannelState::Fresh {
                root, name, floor, ..
            } => m.release_number >= floor && m.available(current) && !same_exe(root, name, &m)?,
        };
        if !eligible
            || cached.as_ref().is_some_and(|old| {
                old.release_number > m.release_number
                    || (old.commit_sha.eq_ignore_ascii_case(&m.commit_sha)
                        && old.sha256.eq_ignore_ascii_case(&m.sha256))
            })
        {
            return Ok(cached.clone());
        }
        // Once a release has been selected even failure to create its
        // staging directory is a failed download, not a failed check.
        let starting = Progress {
            stage: Stage::Starting(m.release_number),
            downloaded: 0,
            total: m.size_bytes,
        };
        if !progress(starting) {
            return Err(Cancelled.into());
        }
        let opened;
        let store = match state {
            ChannelState::Existing(store) => store,
            ChannelState::Fresh {
                root,
                name,
                prepare,
                ..
            } => {
                // Play may have initialized the same installation while the
                // manifest was in flight. Recheck under the usual update lock.
                prepare()?;
                opened = Store::open(&root.path, name)?;
                let _guard = opened
                    .gate
                    .lock(5000)?
                    .context("Установка обновления занята")?;
                ensure!(
                    opened.transaction()?.is_none() && !opened.legacy_active()?,
                    "Установка уже выполняется"
                );
                if !opened.eligible(&m, current)? {
                    return Ok(None);
                }
                &opened
            }
        };
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = store
            .updates
            .directory(&format!(".ready-{stamp:032x}"), FILE_CREATE)?
            .context("Не создана папка для загрузки обновления")?;
        let result = async {
            let bytes = AtomicU64::new(0);
            let on_bytes = |n| {
                // Http reports each individual chunk.
                bytes.fetch_add(n, Ordering::Relaxed);
            };
            let destination = dir.path.join(EXE);
            let downloading = |downloaded| Progress {
                stage: Stage::Downloading(m.release_number),
                downloaded,
                total: m.size_bytes,
            };
            let task = client.download(&m, &destination, &cancel, &on_bytes);
            wait_with_progress(task, &cancel, Duration::from_millis(100), || {
                progress(downloading(bytes.load(Ordering::Relaxed)))
            })
            .await?;
            if !progress(downloading(m.size_bytes)) {
                return Err(Cancelled.into());
            }
            let _guard = store
                .gate
                .lock(5000)?
                .context("Установка обновления занята")?;
            ensure!(
                store.transaction()?.is_none() && !store.legacy_active()?,
                "Установка уже выполняется"
            );
            let latest = store.ready(current)?;
            if store.rejected(&m)?
                || latest.as_ref().is_some_and(|other| {
                    other.release_number > m.release_number
                        || (other.release_number == m.release_number && latest != cached)
                })
            {
                return Ok(latest);
            }
            verified(&dir, EXE, &m.sha256, Some(m.size_bytes))?;
            dir.write_atomic(POINTER, &data)?;
            store.promote(&dir, &m)?;
            Ok(Some(m))
        }
        .await;
        // This fresh directory belongs only to this attempt. Retain a
        // completed pair if promotion failed between the two atomic writes.
        if matches!(dir.read(POINTER), Ok(None)) {
            let _ = dir.remove(EXE);
        }
        let path = dir.path.clone();
        drop(dir);
        let _ = fs::remove_dir(path);
        result
    });
    match result {
        Err(error) if !error.is::<Cancelled>() => {
            // A failed read can complete just before the periodic cancellation
            // tick. Closing must win even if a previous Ready is available.
            if !progress(checking) {
                return Err(Cancelled.into());
            }
            if let ChannelState::Existing(store) = state
                && cached.is_some()
            {
                let _guard = store
                    .gate
                    .lock(5000)?
                    .context("Установка обновления занята")?;
                if store.transaction()?.is_none() && !store.legacy_active()? {
                    return Ok(Some(store.ready(current)?.ok_or(error)?));
                }
            }
            Err(error)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod cases;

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
