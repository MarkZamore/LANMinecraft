//! File-level write-ahead log compatible with 558. Backups live outside worlds.
//! A live owner, a future schema or an old journal may never undo a later save.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs::File};
use time::OffsetDateTime;
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Journal {
    schema_version: u32,
    // Retain schema 2 for 558. This bit also protects a one-entry journal
    // whose digest fields were lost in a damaged copy.
    verify_hashes: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    created_utc: Option<String>,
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
const MAX_FILE: u64 = 256 << 20;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn file_digest(path: &Path) -> io::Result<Option<String>> {
    match checked(path)? {
        None => Ok(None),
        Some(m) if m.is_file() && m.len() <= MAX_FILE => hash(path).map(Some),
        Some(_) => Err(invalid("Недопустимый файл профиля")),
    }
}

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
            verify_hashes: true,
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
    fn track(&mut self, path: &Path, before: Option<&str>, after: &str) -> io::Result<()> {
        allowed(self.root, path)?;
        if self.seen.contains(path) {
            return Err(invalid(
                "Повторное изменение файла профиля в одной транзакции",
            ));
        }
        let name = format!("{:06}.backup", self.data.entries.len());
        let old = checked(path)?;
        if old.is_some() != before.is_some() {
            return Err(invalid("Файл изменился до резервного копирования"));
        }
        let mut entry = Entry {
            path: std::path::absolute(path)?,
            existed: old.is_some(),
            backup_file: name.clone(),
            last_write_utc: "0001-01-01T00:00:00Z".into(),
            created_utc: None,
            attributes: 0,
            relative_path: path.strip_prefix(self.root).ok().map(Path::to_owned),
            backup_sha256: before.map(str::to_owned),
            written_sha256: Some(after.to_owned()),
        };
        if let Some(m) = old {
            if !m.is_file() || m.len() > MAX_FILE {
                return Err(invalid("Ожидался файл профиля"));
            }
            entry.last_write_utc = stamp(m.modified()?);
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                entry.attributes = m.file_attributes();
                entry.created_utc = m.created().ok().map(stamp);
            }
            let mut src = retry(|| File::open(path))?;
            let mut dst = File::create_new(self.folder.join(&name))?;
            io::copy(&mut src, &mut dst)?;
            dst.sync_all()?;
            if file_digest(&self.folder.join(&name))? != entry.backup_sha256 {
                return Err(invalid("Файл изменился до резервного копирования"));
            }
        }
        self.data.entries.push(entry);
        json(&self.folder.join(LOG), &self.data)?;
        self.seen.insert(path.to_owned());
        Ok(())
    }
    pub fn write(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        allowed(self.root, path)?;
        self.publish(path, file_digest(path)?, bytes)
    }
    /// The model reset already read the original while deciding what to change.
    pub fn replace_verified(
        &mut self,
        path: &Path,
        before: Option<&[u8]>,
        after: &[u8],
    ) -> io::Result<()> {
        self.publish(path, before.map(digest), after)
    }
    fn publish(&mut self, path: &Path, before: Option<String>, after: &[u8]) -> io::Result<()> {
        if after.len() as u64 > MAX_FILE {
            return Err(invalid("Превышен размер файла профиля"));
        }
        let written = digest(after);
        self.track(path, before.as_deref(), &written)?;
        if file_digest(path)? != before {
            return Err(invalid("Профиль изменился до записи"));
        }
        atomic(path, after)?;
        if hash(path)? != written {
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

struct RestoreFile<'a> {
    path: PathBuf,
    backup: PathBuf,
    entry: &'a Entry,
    original: Option<String>,
    current: Option<String>,
}

impl RestoreFile<'_> {
    fn check_target(&self, root: &Path) -> io::Result<()> {
        allowed(root, &self.path)?;
        if file_digest(&self.path)? != self.current {
            return Err(invalid("Профиль изменился во время восстановления"));
        }
        Ok(())
    }

    fn undo(&self, root: &Path, folder: &Path) -> io::Result<()> {
        if self.current == self.original {
            return Ok(());
        }
        let Some(sum) = &self.original else {
            self.check_target(root)?;
            return fs::remove_file(&self.path);
        };
        // level.dat's mtime determines the hosted world. Publish its original
        // timestamps together with the bytes, never patch a live save in place.
        // A crash before the rename leaves only a disposable journal member.
        let staged = folder.join(format!(".{}.tmp", Uuid::new_v4().simple()));
        let out = File::create_new(&staged)?;
        let result = (|| {
            self.stage(&staged, out)?;
            if hash(&staged)? != *sum {
                return Err(invalid("Резервная копия профиля изменилась"));
            }
            if let Some(parent) = self.path.parent() {
                guard(root, parent)?;
                fs::create_dir_all(parent)?;
            }
            retry(|| {
                self.check_target(root)?;
                if self.current.is_some() {
                    fs::rename(&staged, &self.path)
                } else {
                    rename_new(&staged, &self.path)
                }
            })
        })();
        if result.is_err() {
            let _ = fs::remove_file(&staged);
        }
        result?;
        if hash(&self.path)? != *sum {
            return Err(invalid("Восстановленный профиль не прошёл проверку"));
        }
        Ok(())
    }

    fn stage(&self, path: &Path, mut out: File) -> io::Result<()> {
        use std::io::Read;
        let e = self.entry;
        checked(&self.backup)?;
        let mut source = File::open(&self.backup)?.take(MAX_FILE + 1);
        if io::copy(&mut source, &mut out)? > MAX_FILE {
            return Err(invalid("Превышен размер резервной копии профиля"));
        }
        let times =
            fs::FileTimes::new().set_modified(SystemTime::from(parse_time(&e.last_write_utc)?));
        #[cfg(windows)]
        let times = if let Some(created) = &e.created_utc {
            use std::os::windows::fs::FileTimesExt;
            times.set_created(SystemTime::from(parse_time(created)?))
        } else {
            times
        };
        out.set_times(times)?;
        out.sync_all()?;
        drop(out);
        #[cfg(windows)]
        if e.attributes != 0 {
            use std::os::windows::ffi::OsStrExt;
            let wide = fs::canonicalize(path)?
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
        Ok(())
    }
}

// 558 did not record digests. Preserve the files we are about to displace
// and its original path mapping, even if an interrupted rollback is retried.
fn preserve_legacy(root: &Path, folder: &Path, files: &[RestoreFile<'_>]) -> io::Result<()> {
    let dir = checked_join(
        root,
        &format!("Personal/Backups/ProfileRecovery/{}", filename(folder)?),
    )?;
    let keep = |name: &str, source: &Path, expected: &str| -> io::Result<()> {
        let destination = checked_join(&dir, name)?;
        if checked(&destination)?.is_none() {
            let bytes = limited_read(source, MAX_FILE)?;
            if digest(&bytes) != expected {
                return Err(invalid("Профиль изменился при резервном копировании"));
            }
            atomic(&destination, &bytes)?;
        }
        if hash(&destination)? != expected {
            return Err(invalid("Конфликт резервной копии профиля 558"));
        }
        Ok(())
    };
    let log = folder.join(LOG);
    keep(LOG, &log, &hash(&log)?)?;
    for file in files {
        if file.current != file.original
            && let Some(sum) = &file.current
        {
            keep(&file.entry.backup_file, &file.path, sum)?;
        }
    }
    Ok(())
}

fn restore(root: &Path, folder: &Path, data: &Journal, check_locks: bool) -> io::Result<()> {
    let mut work = Vec::new();
    let mut worlds = HashSet::new();
    let mut paths = HashSet::new();
    for (index, e) in data.entries.iter().enumerate() {
        if let Some(rel) = &e.relative_path
            && (rel.is_absolute() || !e.path.ends_with(rel))
        {
            return Err(invalid("Несогласованные пути журнала профиля"));
        }
        let p = e
            .relative_path
            .as_ref()
            .map(|rel| root.join(rel))
            .unwrap_or_else(|| e.path.clone());
        allowed(root, &p)?;
        if e.backup_file != format!("{index:06}.backup")
            || !paths.insert(p.to_string_lossy().to_uppercase())
        {
            return Err(invalid("Повреждён журнал резервных копий"));
        }
        let backup = folder.join(&e.backup_file);
        if e.existed {
            if !checked(&backup)?.is_some_and(|m| m.is_file()) {
                return Err(invalid("Нет резервной копии для восстановления"));
            }
            parse_time(&e.last_write_utc)?;
            if let Some(created) = &e.created_utc {
                parse_time(created)?;
            }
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
        work.push(RestoreFile {
            path: p,
            backup,
            entry: e,
            original: None,
            current: None,
        });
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
    // Validate the entire set before touching the first target. A file can
    // still have its old bytes after a crash between logging and publication,
    // or after a previous interrupted rollback.
    let verified = data.verify_hashes
        || data.operation == model_reset::OPERATION
        || data
            .entries
            .iter()
            .any(|e| e.written_sha256.is_some() || e.backup_sha256.is_some());
    for file in &mut work {
        let e = file.entry;
        file.original = file_digest(&file.backup)?;
        file.current = file_digest(&file.path)?;
        if e.existed != file.original.is_some() {
            return Err(invalid("Неверное состояние резервной копии"));
        }
        if verified {
            let next = e
                .written_sha256
                .as_ref()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| invalid("Нет контрольной суммы профиля"))?;
            if file.original != e.backup_sha256 {
                return Err(invalid("Резервная копия профиля не прошла проверку"));
            }
            if file.current != file.original && file.current.as_ref() != Some(next) {
                return Err(invalid("Профиль изменился после прерывания записи"));
            }
        }
    }
    if !verified
        && work
            .iter()
            .any(|f| f.current.is_some() && f.current != f.original)
    {
        preserve_legacy(root, folder, &work)?;
    }
    for file in work.into_iter().rev() {
        file.undo(root, folder)?;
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
    #[cfg(not(windows))]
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
            // A transient sharing or disk error can interrupt a rollback.
            // Retain a valid journal to finish the remaining entries on retry.
            if e.kind() != io::ErrorKind::InvalidData {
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
