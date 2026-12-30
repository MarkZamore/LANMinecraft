//! File-level write-ahead log compatible with 558. Backups live outside worlds.
//! A live owner, a future schema or an old journal may never undo a later save.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs::File};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Journal {
    schema_version: u32,
    operation: String,
    state: String,
    created_at_utc: String,
    owner_process_id: u32,
    owner_process_started_at_utc: String,
    entries: Vec<Entry>,
}
#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Entry {
    path: PathBuf,
    existed: bool,
    backup_file: String,
    last_write_utc: String,
    attributes: u32,
    // Rust journals can be replayed after moving the portable folder.
    relative_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    written_sha256: Option<String>,
}
pub(crate) struct Tx<'a> {
    root: &'a Path,
    folder: PathBuf,
    data: Journal,
    seen: HashSet<PathBuf>,
    active: bool,
}
const LOG: &str = "transaction.json";
const FOLDER: &str = "Personal/ProfileTransactions";
fn allowed(root: &Path, p: &Path) -> io::Result<()> {
    guard(root, p)?;
    let rel = p
        .strip_prefix(root)
        .map_err(|_| invalid("Недопустимый путь профиля"))?;
    let parts = rel.iter().filter_map(|s| s.to_str()).collect::<Vec<_>>();
    let indices = match parts.as_slice() {
        ["Worlds", ..] => 1..=2,
        [
            "Personal",
            "Transfers",
            id,
            "staging-world" | "snapshot",
            ..,
        ] if Uuid::parse_str(id).is_ok() => 3..=3,
        _ => return Err(invalid("Журнал указывает за пределы папки миров")),
    };
    for i in indices {
        match parts.get(i + 1..) {
            Some(
                [
                    "level.dat"
                    | "level.dat.launcher-old"
                    | METADATA
                    | PLAYERS
                    | ".player-model-reset",
                ],
            ) => return Ok(()),
            Some(["players" | "playerdata", name])
                if name.to_ascii_lowercase().ends_with(".dat") =>
            {
                return Ok(());
            }
            _ => {}
        }
    }
    Err(invalid("Путь не относится к файлам профиля"))
}
impl<'a> Tx<'a> {
    pub fn new(root: &'a Path, op: &str) -> io::Result<Self> {
        let dir = checked_join(root, FOLDER)?;
        fs::create_dir_all(&dir)?;
        let folder = dir.join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&folder)?;
        let pid = std::process::id();
        let data = Journal {
            schema_version: SCHEMA_VERSION,
            operation: op.into(),
            state: "Active".into(),
            created_at_utc: now(),
            owner_process_id: pid,
            owner_process_started_at_utc: process_start(pid)?
                .map(stamp)
                .unwrap_or_else(|| "0001-01-01T00:00:00Z".into()),
            entries: vec![],
        };
        json(&folder.join(LOG), &data)?;
        Ok(Tx {
            root,
            folder,
            data,
            seen: HashSet::new(),
            active: true,
        })
    }
    fn track(&mut self, path: &Path, expected: Option<(Option<&[u8]>, &[u8])>) -> io::Result<()> {
        allowed(self.root, path)?;
        if self.seen.contains(path) {
            if expected.is_some() {
                return Err(invalid("Повторное изменение файла в сбросе модели"));
            }
            return Ok(());
        }
        let name = format!("{:06}.backup", self.data.entries.len());
        let old = checked(path)?;
        let mut entry = Entry {
            path: std::path::absolute(path)?,
            existed: old.is_some(),
            backup_file: name.clone(),
            last_write_utc: "0001-01-01T00:00:00Z".into(),
            attributes: 0,
            relative_path: path.strip_prefix(self.root).ok().map(Path::to_owned),
            backup_sha256: None,
            written_sha256: None,
        };
        if let Some(m) = old {
            if !m.is_file() {
                return Err(invalid("Ожидался файл профиля"));
            }
            entry.last_write_utc = stamp(m.modified()?);
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                entry.attributes = m.file_attributes();
            }
            let mut src = retry(|| File::open(path))?;
            let mut dst = File::create_new(self.folder.join(&name))?;
            io::copy(&mut src, &mut dst)?;
            dst.sync_all()?;
        }
        if let Some((before, after)) = expected {
            entry.backup_sha256 = before.map(|b| format!("{:x}", Sha256::digest(b)));
            entry.written_sha256 = Some(format!("{:x}", Sha256::digest(after)));
            if entry.existed != before.is_some()
                || entry.existed && Some(hash(&self.folder.join(&name))?) != entry.backup_sha256
            {
                return Err(invalid("Файл изменился до резервного копирования"));
            }
        }
        self.data.entries.push(entry);
        json(&self.folder.join(LOG), &self.data)?;
        self.seen.insert(path.to_owned());
        Ok(())
    }
    pub fn write(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.track(path, None)?;
        atomic(path, bytes)
    }
    /// Each model-reset target is written at most once. Keep both digests so
    /// a damaged backup or a later user edit cannot be replayed over a save.
    pub fn replace_verified(
        &mut self,
        path: &Path,
        before: Option<&[u8]>,
        after: &[u8],
    ) -> io::Result<()> {
        self.track(path, Some((before, after)))?;
        atomic(path, after)?;
        if hash(path)? != format!("{:x}", Sha256::digest(after)) {
            return Err(invalid("Изменённый профиль не прошёл проверку"));
        }
        Ok(())
    }
    pub fn json<T: Serialize>(&mut self, path: &Path, value: &T) -> io::Result<()> {
        self.write(path, &serde_json::to_vec_pretty(value)?)
    }
    pub fn commit(mut self) -> io::Result<()> {
        self.data.state = "Committed".into();
        json(&self.folder.join(LOG), &self.data)?;
        self.active = false;
        remove_tree(self.root, &self.folder)
    }
}
impl Drop for Tx<'_> {
    fn drop(&mut self) {
        if self.active && restore(self.root, &self.folder, &self.data, false).is_ok() {
            let _ = remove_tree(self.root, &self.folder);
        }
    }
}
fn restore(root: &Path, folder: &Path, data: &Journal, check_locks: bool) -> io::Result<()> {
    let mut work = Vec::new();
    let mut worlds = HashSet::new();
    for (index, e) in data.entries.iter().enumerate() {
        let p = e
            .relative_path
            .as_ref()
            .map(|rel| root.join(rel))
            .unwrap_or_else(|| e.path.clone());
        allowed(root, &p)?;
        if e.backup_file != format!("{index:06}.backup") {
            return Err(invalid("Повреждён журнал резервных копий"));
        }
        let backup = folder.join(&e.backup_file);
        if e.existed {
            if !checked(&backup)?.is_some_and(|m| m.is_file()) {
                return Err(invalid("Нет резервной копии для восстановления"));
            }
            parse_time(&e.last_write_utc)?;
        }
        if check_locks {
            let mut dir = p.parent().ok_or_else(|| invalid("Нет каталога профиля"))?;
            if matches!(filename(dir)?, "players" | "playerdata")
                && filename(&p)?.to_ascii_lowercase().ends_with(".dat")
                && filename(&p)? != "level.dat"
            {
                dir = dir.parent().ok_or_else(|| invalid("Нет каталога мира"))?;
            }
            worlds.insert(dir.to_owned());
        }
        work.push((p, backup, e));
    }
    let mut locks = Vec::new();
    let mut reset_locks = Vec::new();
    for dir in worlds {
        if data.operation == model_reset::OPERATION {
            reset_locks.push(
                model_reset::lease(root, &dir)
                    .map_err(|e| io::Error::new(io::ErrorKind::WouldBlock, e))?,
            );
        } else {
            locks
                .push(lock_closed(&dir).map_err(|e| io::Error::new(io::ErrorKind::WouldBlock, e))?);
        }
    }
    // Validate every entry before undoing any member of a multi-file reset.
    if data.operation == model_reset::OPERATION {
        for (path, backup, e) in &work {
            let next = e
                .written_sha256
                .as_ref()
                .ok_or_else(|| invalid("Нет контрольной суммы профиля"))?;
            if e.existed != e.backup_sha256.is_some()
                || e.existed && Some(hash(backup)?) != e.backup_sha256
            {
                return Err(invalid("Резервная копия модели не прошла проверку"));
            }
            let current = checked(path)?.map(|_| hash(path)).transpose()?;
            if current != e.backup_sha256 && current.as_ref() != Some(next) {
                return Err(invalid("Профиль изменился после сброса модели"));
            }
        }
    }
    for (p, backup, e) in work.into_iter().rev() {
        if e.existed {
            atomic(&p, &limited_read(&backup, 256 << 20)?)?;
            if let Some(sum) = &e.backup_sha256
                && hash(&p)? != *sum
            {
                return Err(invalid("Восстановленный профиль не прошёл проверку"));
            }
            let f = File::options().write(true).open(&p)?;
            f.set_modified(SystemTime::from(parse_time(&e.last_write_utc)?))?;
            drop(f);
            #[cfg(windows)]
            if e.attributes != 0 {
                use std::os::windows::ffi::OsStrExt;
                let wide = fs::canonicalize(&p)?
                    .as_os_str()
                    .encode_wide()
                    .chain([0])
                    .collect::<Vec<_>>();
                // SAFETY: wide contains a NUL-terminated Win32 path and is alive for this call.
                if unsafe {
                    windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                        wide.as_ptr(),
                        e.attributes,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
        } else if checked(&p)?.is_some() {
            fs::remove_file(&p)?
        }
    }
    Ok(())
}
#[cfg(windows)]
fn process_start(pid: u32) -> io::Result<Option<OffsetDateTime>> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        },
    };
    // SAFETY: pid is a numeric ID. The handle is closed exactly once on the successful path.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if handle.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // A parent or observer may still hold the process object after exit.
        // Creation time alone cannot prove the transaction owner is live.
        match WaitForSingleObject(handle, 0) {
            WAIT_OBJECT_0 => {
                CloseHandle(handle);
                return Ok(None);
            }
            WAIT_TIMEOUT => {}
            _ => {
                let e = io::Error::last_os_error();
                CloseHandle(handle);
                return Err(e);
            }
        }
        let mut born = FILETIME::default();
        let mut end = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(handle, &mut born, &mut end, &mut kernel, &mut user);
        let error = (ok == 0).then(io::Error::last_os_error);
        CloseHandle(handle);
        if let Some(error) = error {
            return Err(error);
        }
        let ticks = ((born.dwHighDateTime as i128) << 32) | born.dwLowDateTime as i128;
        OffsetDateTime::from_unix_timestamp_nanos((ticks - 116444736000000000) * 100)
            .map(Some)
            .map_err(|_| invalid("Нет времени старта процесса"))
    }
}
#[cfg(not(windows))]
fn process_start(_pid: u32) -> io::Result<Option<OffsetDateTime>> {
    Ok(None)
}

fn live(j: &Journal) -> bool {
    if j.owner_process_id == 0 {
        return false;
    }
    if j.owner_process_id == std::process::id() {
        return true;
    }
    let Ok(start) = process_start(j.owner_process_id) else {
        return true;
    };
    start.is_some_and(|t| {
        j.owner_process_started_at_utc.starts_with("0001-")
            || parse_time(&j.owner_process_started_at_utc).map_or(true, |expected| {
                (expected - t).abs() < time::Duration::seconds(2)
            })
    })
}
fn replay(root: &Path, path: &Path) -> io::Result<()> {
    let j: Journal = read_json(&path.join(LOG))?;
    if !(1..=SCHEMA_VERSION).contains(&j.schema_version) {
        return Ok(());
    }
    if live(&j) {
        return require_idle_reset(&j);
    }
    if j.state != "Committed" {
        let age = (OffsetDateTime::now_utc() - parse_time(&j.created_at_utc)?).abs();
        if j.state != "Active" || age > time::Duration::days(2) {
            return Err(invalid("Журнал профилей устарел"));
        }
        restore(root, path, &j, true).map_err(|e| {
            if j.operation == model_reset::OPERATION && e.kind() != io::ErrorKind::InvalidData {
                io::Error::new(io::ErrorKind::WouldBlock, e)
            } else {
                e
            }
        })?;
    }
    remove_tree(root, path)
}
fn require_idle_reset(j: &Journal) -> io::Result<()> {
    if j.operation == model_reset::OPERATION && j.state == "Active" {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Не завершено восстановление моделей игроков. Закройте игру и повторите запуск лаунчера.",
        ));
    }
    Ok(())
}
pub(crate) fn ensure_reset_idle(root: &Path) -> io::Result<()> {
    for p in children(&checked_join(root, FOLDER)?)? {
        if Uuid::parse_str(filename(&p)?).is_ok() && checked(&p)?.is_some_and(|m| m.is_dir()) {
            require_idle_reset(&read_json(&p.join(LOG))?)?;
        }
    }
    Ok(())
}
pub(crate) fn recover(root: &Path) -> io::Result<()> {
    let dir = checked_join(root, FOLDER)?;
    let quarantine = dir.join("Quarantine");
    checked(&quarantine)?;
    for p in children(&dir)? {
        let name = filename(&p)?;
        if name.len() != 32
            || Uuid::parse_str(name).is_err()
            || !checked(&p)?.is_some_and(|m| m.is_dir())
        {
            continue;
        }
        if let Err(e) = replay(root, &p) {
            // Leave a valid transaction in place for the next startup when
            // another JVM is still using one of its worlds.
            if e.kind() == io::ErrorKind::WouldBlock {
                return Err(e);
            }
            fs::create_dir_all(&quarantine)?;
            let dest = quarantine.join(format!(
                "{}-{name}",
                OffsetDateTime::now_utc().unix_timestamp()
            ));
            rename_new(&p, &dest)?;
        }
    }
    for p in children(&quarantine)? {
        if let Some(m) = checked(&p)?
            && m.is_dir()
            && m.modified()?
                .elapsed()
                .is_ok_and(|age| age.as_secs() > 30 * 86400)
            && let Some((start, guid)) = filename(&p)?.split_once('-')
            && start.parse::<i64>().is_ok_and(|t| {
                t >= 0 && OffsetDateTime::now_utc().unix_timestamp() - t > 30 * 86400
            })
            && guid.len() == 32
            && Uuid::parse_str(guid).is_ok()
        {
            remove_tree(&quarantine, &p)?;
        }
    }
    Ok(())
}
