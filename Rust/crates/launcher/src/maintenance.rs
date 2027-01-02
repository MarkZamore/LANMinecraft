//! Versioned portable layout, diagnostics and resumable housekeeping.
//! Cleanup rules deliberately fail closed. Never infer ownership from a
//! recognizable directory name in Packs or an untrusted path in a receipt.
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use lm_io::{guard_directory as guard, guard_existing_parents as parents, safe_join, write_atomic};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FileDispositionInfo, MoveFileExW,
    SetFileInformationByHandle,
};

const SCHEMA: &str = "Launcher/.storage-layout.json";
const CHECKPOINT: &str = "Launcher/.launcher-maintenance.utc";
const MIB: u64 = 1 << 20;
const DAY: u64 = 86400;
const TEMP_FLAGS: u32 = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;

fn under(root: &Path, relative: &str) -> Result<PathBuf> {
    safe_join(root, Path::new(relative))
}
fn label(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}
fn protect(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "saves"
            | "worlds"
            | "screenshots"
            | "backups"
            | "options.txt"
            | "servers.dat"
            | "level.dat"
            | "level.dat_old"
            | "resourcepacks"
            | "texturepacks"
            | "shaderpacks"
            | "mods"
    )
}
fn regular(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}
fn named_lock(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    ensure!(regular(&f.metadata()?), "Перенаправленная блокировка");
    Ok(f)
}
fn cleanup_runtime(mc: &Path) -> Result<impl Send + Sync + use<>> {
    let path = under(mc, "Launcher/.shared-runtime.lock")?;
    let guard = lm_packs::try_maintenance(&path)?;
    Ok((named_lock(&path)?, guard))
}
fn fresh() -> String {
    // The Windows wall clock may return the same tick to several workers.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let instant = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{:08x}{instant:016x}{sequence:08x}", std::process::id())
}
fn rename_new(mc: &Path, from: &Path, to: &Path) -> Result<()> {
    ensure!(
        from.parent() == to.parent(),
        "Переезд между разными каталогами запрещён"
    );
    let _guard = parents(mc, from)?;
    ensure!(
        regular(&fs::symlink_metadata(from)?) && !to.try_exists()?,
        "Путь изменился"
    );
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(from), wide(to));
    // SAFETY: NUL-terminated names, same protected directory, no replacement.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn stamp(m: &fs::Metadata) -> (u64, u64, u64) {
    (m.len(), m.creation_time(), m.last_write_time())
}
fn exclusive(path: &Path, directory: bool) -> Result<File> {
    let f = OpenOptions::new()
        .access_mode(if directory { 0x10080 } else { 0x80010080 })
        .share_mode(0)
        .custom_flags(TEMP_FLAGS)
        .open(path)?;
    let m = f.metadata()?;
    ensure!(
        regular(&m) && m.is_dir() == directory,
        "Тип файла изменился"
    );
    Ok(f)
}
fn dispose(file: &File) -> Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: The handle is exclusively owned and opened with DELETE access.
    // The kernel checks emptiness for directories and removes that exact entry.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
fn remove(mc: &Path, file: &Path, meta: &fs::Metadata) -> Result<()> {
    let rel = file.strip_prefix(mc)?;
    ensure!(
        rel.components()
            .all(|c| c.as_os_str().to_str().is_some_and(|s| !protect(s))),
        "Защищённый путь"
    );
    let _guards = parents(mc, file)?;
    let owned = exclusive(&safe_join(mc, rel)?, meta.is_dir())
        .with_context(|| rel.display().to_string())?;
    ensure!(
        stamp(&owned.metadata()?) == stamp(meta),
        "Файл изменился после проверки"
    );
    dispose(&owned)
}
fn read_json(file: &mut File, limit: u64) -> Result<serde_json::Value> {
    ensure!(
        file.metadata()?.len() <= limit,
        "Слишком большой служебный файл"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit);
    Ok(serde_json::from_slice(
        bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
    )?)
}
fn current(mc: &Path) -> Result<bool> {
    let file = under(mc, SCHEMA)?;
    if !file.try_exists()? {
        return Ok(false);
    }
    let version = read_json(&mut File::open(file).context(SCHEMA)?, 4096)?;
    ensure!(
        version["schemaVersion"].as_u64() == Some(1),
        "Неизвестная версия структуры данных"
    );
    Ok(true)
}
fn mark_current(mc: &Path) -> Result<()> {
    let dest = under(mc, SCHEMA)?;
    let _guard = parents(mc, &dest)?;
    let tmp = dest.with_file_name(format!("..storage-layout.json.{}.tmp", fresh()));
    let mut f = File::create_new(&tmp)?;
    let result = (|| {
        f.write_all(br#"{"schemaVersion":1}"#)?;
        f.sync_all()?;
        drop(f);
        rename_new(mc, &tmp, &dest)
    })();
    if result.is_err()
        && let Ok(m) = fs::symlink_metadata(&tmp)
    {
        let _ = remove(mc, &tmp, &m);
    }
    result
}

fn check_layout_tree(root: &Path, launcher: bool) -> Result<()> {
    let mut dirs = vec![root.to_owned()];
    let mut count = 0;
    while let Some(dir) = dirs.pop() {
        let _dir = guard(&dir)?;
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            count += 1;
            ensure!(
                regular(&meta) && (!launcher || count <= 65536),
                "Нельзя проверить прежнее хранилище"
            );
            if launcher && dir == root {
                let name = label(&path).context("Неизвестное имя кэша")?;
                let hash = if meta.is_dir() {
                    name
                } else {
                    name.strip_suffix(".lease").context("Нет владельца")?
                };
                ensure!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
                let lease = under(root, &format!("{hash}.lease"))?;
                let mut f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(lease)?;
                let expected = format!("LMHOST01\n{hash}\n");
                ensure!(regular(&f.metadata()?) && f.metadata()?.len() == expected.len() as u64);
                let mut bytes = vec![0; expected.len()];
                f.read_exact(&mut bytes)?;
                ensure!(bytes == expected.as_bytes(), "Неизвестный владелец кэша");
            }
            if meta.is_dir() {
                dirs.push(path);
            }
        }
    }
    Ok(())
}
fn adopt(mc: &Path, old: &str, new: &str, launcher: bool) -> Result<()> {
    let from = under(mc, &format!("Launcher/{old}"))?;
    let to = under(mc, &format!("Launcher/{new}"))?;
    let _guard = parents(mc, &from)?;
    if to.try_exists()? {
        guard(&to)?;
    }
    if !from.try_exists()? {
        return Ok(());
    }
    guard(&from)?;
    if fs::read_dir(&from)?.next().is_none() {
        return remove(mc, &from, &fs::symlink_metadata(&from)?);
    }
    if to.try_exists()? {
        ensure!(
            fs::read_dir(&to)?.next().is_none(),
            "В обоих каталогах есть данные"
        );
    }
    check_layout_tree(&from, launcher)?;
    if to.try_exists()? {
        remove(mc, &to, &fs::symlink_metadata(&to)?)?;
    }
    rename_new(mc, &from, &to)
}
fn idle(mc: &Path) -> Result<()> {
    let sessions = under(mc, "Personal/ClientSessions")?;
    if sessions.try_exists()? {
        for entry in fs::read_dir(&sessions)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("json"))
            {
                ensure!(regular(&fs::symlink_metadata(&path)?));
                let data = read_json(&mut File::open(&path)?, MIB)?;
                let pid = data
                    .get("ProcessId")
                    .or_else(|| data.get("processId"))
                    .and_then(|v| v.as_u64());
                ensure!(
                    pid.is_some()
                        && pid
                            == path
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .and_then(|s| s.parse().ok()),
                    "Непроверенная активная игра"
                );
            }
        }
    }
    ensure!(
        lm_runtime::live_sessions(mc)?.is_empty(),
        "Игра ещё запущена"
    );
    Ok(())
}
fn reconcile(mc: &Path) -> Result<()> {
    if current(mc)? {
        return Ok(());
    }
    let _guard = guard(&under(mc, "Launcher")?)?;
    let _lock = named_lock(&under(mc, "Launcher/.shared-runtime.lock")?)?;
    idle(mc)?;
    let a = adopt(mc, "Runtimes", "PackRuntimes", false);
    let b = adopt(mc, "Runtime", "LauncherRuntime", true);
    a?;
    b?;
    mark_current(mc)
}
fn rotate(mc: &Path) -> Result<()> {
    let log = under(mc, "Personal/Logs/logs.log")?;
    if !log.try_exists()? {
        return Ok(());
    }
    let meta = fs::symlink_metadata(&log)?;
    ensure!(regular(&meta) && meta.is_file());
    if meta.len() == 0 {
        return remove(mc, &log, &meta);
    }
    let end: DateTime<Utc> = meta.modified()?.into();
    let name = format!("logs-{}", end.format("%Y%m%d-%H%M%S"));
    let mut target = log.with_file_name(format!("{name}.log"));
    if target.try_exists()? {
        target = log.with_file_name(format!("{name}-{}.log", fresh()));
    }
    rename_new(mc, &log, &target)
}

pub fn prestart(mc: &Path) -> Result<()> {
    for dir in ["Personal/Logs", "Launcher"] {
        let dir = under(mc, dir)?;
        fs::create_dir_all(&dir)?;
        guard(&dir)?;
    }
    if current(mc).is_err() {
        return Ok(());
    }
    // Failed migrations and busy logs must not block a portable launch.
    let _ = rotate(mc);
    if let Err(e) = reconcile(mc) {
        crate::app::log(mc, &format!("Подготовка {SCHEMA}: {e:#}"));
    }
    Ok(())
}

struct Sweep<'a> {
    mc: &'a Path,
    cancel: &'a AtomicBool,
    start: Cell<Instant>,
}
impl Sweep<'_> {
    fn check(&self) -> io::Result<()> {
        if self.start.get().elapsed() >= Duration::from_millis(25) {
            std::thread::sleep(Duration::from_millis(75));
            self.start.set(Instant::now());
        }
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }
    fn entries(&self, root: &Path) -> Result<Vec<PathBuf>> {
        if !root.try_exists()? {
            return Ok(vec![]);
        }
        let _guard = guard(root)?;
        let mut files = vec![];
        for item in fs::read_dir(root)? {
            self.check()?;
            let file = item?.path();
            if regular(&fs::symlink_metadata(&file)?) {
                files.push(file);
            }
        }
        files.sort();
        Ok(files)
    }
    fn prune(&self, mut logs: Vec<PathBuf>, budget: u64) -> Result<()> {
        let mut files = vec![];
        for path in logs.drain(..) {
            self.check()?;
            if let Ok(meta) = fs::symlink_metadata(&path)
                && regular(&meta)
                && meta.is_file()
            {
                files.push((path, meta));
            }
        }
        files.sort_by_key(|(_, meta)| std::cmp::Reverse(meta.last_write_time()));
        let mut used = 0u64;
        for (path, m) in files {
            self.check()?;
            let old = expired(&m, 7);
            if !old && !label(&path).is_some_and(crash) {
                used = used.saturating_add(m.len());
            }
            if old || (used > budget && !label(&path).is_some_and(crash)) {
                let _ = remove(self.mc, &path, &m);
            }
        }
        Ok(())
    }
    fn launcher_logs(&self) -> Result<()> {
        let paths = self
            .entries(&under(self.mc, "Personal/Logs")?)?
            .into_iter()
            .filter(|p| label(p).is_some_and(archive))
            .collect();
        self.prune(paths, 16 * MIB)
    }
    fn debug(&self, logs: &Path) -> Result<()> {
        if !logs.try_exists()? {
            return Ok(());
        }
        let _guards = parents(self.mc, &logs.join("debug.log"))?;
        let mut list = self
            .entries(logs)?
            .into_iter()
            .filter_map(|p| Some((debug_index(label(&p)?)?, p)))
            .collect::<Vec<_>>();
        list.sort_by_key(|(i, _)| std::cmp::Reverse(*i));
        ensure!(list.len() <= 1024);
        let mut handles = vec![];
        for (index, p) in list {
            self.check()?;
            handles.push((
                exclusive(&p, false)?,
                index != 0 || !label(&p).is_some_and(|s| s.eq_ignore_ascii_case("debug.log")),
            ));
        }
        lm_steam::reports::keep_debug(logs, &mut handles, || self.check())?;
        for (file, _) in handles {
            self.check()?;
            dispose(&file)?;
        }
        Ok(())
    }
    fn instance(&self, root: &Path) -> Result<()> {
        let mut logs = vec![];
        for folder in ["logs", "debug", "crash-reports"] {
            let dir = under(root, folder)?;
            if folder == "logs" {
                self.debug(&dir)?;
            }
            for p in self.entries(&dir)? {
                let Some(name) = label(&p).map(str::to_ascii_lowercase) else {
                    continue;
                };
                if matches!(name.as_str(), "latest.log" | "e4steam-previous.log")
                    || debug_index(&name).is_some()
                {
                    continue;
                }
                if name.ends_with(".log")
                    || name.ends_with(".log.gz")
                    || folder == "crash-reports" && crash(&name)
                {
                    logs.push(p);
                }
            }
        }
        self.prune(logs, 64 * MIB)
    }
    fn stale(&self) -> Result<()> {
        for dir in ["", "Personal", "Launcher"] {
            let root = if dir.is_empty() {
                self.mc.to_owned()
            } else {
                under(self.mc, dir)?
            };
            for file in self.entries(&root)? {
                let Some(name) = label(&file) else { continue };
                if !atomic_temp(name) {
                    continue;
                }
                let m = fs::symlink_metadata(&file)?;
                if m.is_file() && expired(&m, 1) {
                    let _ = remove(self.mc, &file, &m);
                }
            }
        }
        let updates = under(self.mc, "Personal/Updates")?;
        let journal = under(&updates, "install-journal.json")?;
        for file in self.entries(&updates)? {
            let Some(name) = label(&file).map(str::to_ascii_lowercase) else {
                continue;
            };
            if !matches!(
                name.as_str(),
                "lanminecraft.exe.new"
                    | "lanminecraft.exe.download"
                    | "lanminecraft.bsdiff.download"
            ) && !name
                .strip_prefix("lanminecraft.from-")
                .and_then(|s| s.strip_suffix(".bsdiff.download"))
                .is_some_and(digits)
            {
                continue;
            }
            let m = fs::symlink_metadata(&file)?;
            if m.is_file() && expired(&m, 1) && !journal.try_exists()? {
                let _ = remove(self.mc, &file, &m);
            }
        }
        Ok(())
    }
}
fn expired(meta: &fs::Metadata, days: u64) -> bool {
    meta.modified()
        .and_then(|t| t.elapsed().map_err(io::Error::other))
        .is_ok_and(|age| age > Duration::from_secs(DAY * days))
}
fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}
fn nonce(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn atomic_temp(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|s| s.strip_suffix(".tmp"))
        .and_then(|s| s.rsplit_once('.'))
        .is_some_and(|(base, id)| !base.is_empty() && nonce(id))
}
fn debug_index(name: &str) -> Option<u32> {
    let name = name.to_ascii_lowercase();
    if name == "debug.log" {
        return Some(0);
    }
    name.strip_prefix("debug-")?
        .strip_suffix(".log.gz")?
        .parse()
        .ok()
}
fn archive(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(s) = name.strip_suffix(".log") else {
        return false;
    };
    let regular = s.starts_with("logs-");
    let Some(s) = s
        .strip_prefix("logs-")
        .or_else(|| s.strip_prefix("steam-spike-"))
    else {
        return false;
    };
    let mut it = s.split('-');
    let (Some(day), Some(time)) = (it.next(), it.next()) else {
        return false;
    };
    day.len() == 8
        && digits(day)
        && time.len() == 6
        && digits(time)
        && it.next().is_none_or(|s| regular && nonce(s))
        && it.next().is_none()
}
fn crash(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(s) = name.strip_prefix("crash-").and_then(|s| {
        s.strip_suffix("-client.txt")
            .or_else(|| s.strip_suffix("-server.txt"))
    }) else {
        return false;
    };
    s.len() == 19
        && s.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'_',
            13 | 16 => b == b'.',
            _ => b.is_ascii_digit(),
        })
}

fn live_roots(receipt: &serde_json::Value, pack: &str) -> Result<HashSet<String>> {
    let generation = receipt["schemaVersion"]
        .as_u64()
        .context("Нет номера квитанции")?;
    ensure!((1..=6).contains(&generation));
    let files = receipt["files"].as_object().context("Нет таблицы файлов")?;
    ensure!(generation != 6 || !files.is_empty());
    let mut keep = HashSet::new();
    let mut record = |s: &str| -> Result<()> {
        let normalized = s.replace('\\', "/").to_lowercase();
        ensure!(
            !normalized.contains([':', '*', '?', '"', '<', '>', '|'])
                && normalized.split('/').all(|p| !p.is_empty()
                    && !p.ends_with(['.', ' '])
                    && !p.chars().any(char::is_control))
        );
        let mut relative = normalized.as_str();
        for prefix in ["packruntimes", "runtimes"] {
            if let Some(path) =
                normalized.strip_prefix(&format!("{prefix}/{}/", pack.to_lowercase()))
            {
                relative = path;
            }
        }
        keep.insert(relative.split('/').next().unwrap_or("").to_string());
        Ok(())
    };
    for (path, proof) in files {
        ensure!(proof.is_object());
        record(path)?;
    }
    for field in ["javaPathRelativePath", "clientJarRelativePath"] {
        if let Some(p) = receipt.get(field) {
            let value = p.as_str().context("Неверный путь в квитанции")?;
            if !value.is_empty() {
                record(value)?;
            }
        }
    }
    Ok(keep)
}
impl Sweep<'_> {
    // Bound depth and inventory before removing a generated tree. Reparse
    // points, protected names and active files keep the tree in place.
    fn retired(&self, base: &Path) -> Result<()> {
        base.strip_prefix(self.mc)?;
        if !base.try_exists()? {
            return Ok(());
        }
        let mut todo = vec![base.to_owned()];
        let mut inventory = vec![];
        while let Some(p) = todo.pop() {
            self.check()?;
            ensure!(inventory.len() < 65536 && p.strip_prefix(base)?.components().count() <= 96);
            ensure!(label(&p).is_some_and(|name| !protect(name)));
            let _guard = parents(self.mc, &p)?;
            let m = fs::symlink_metadata(&p)?;
            ensure!(regular(&m), "Перенаправленный элемент");
            if m.is_dir() {
                let _dir = guard(&p)?;
                for entry in fs::read_dir(&p)? {
                    self.check()?;
                    ensure!(todo.len() < 65536);
                    todo.push(entry?.path());
                }
            } else {
                exclusive(&p, false)?;
            }
            inventory.push((p, m));
        }
        for (p, m) in inventory.into_iter().rev() {
            self.check()?;
            if m.is_dir() {
                // Removing children changes the directory timestamp. An
                // intervening new entry still prevents deleting this folder.
                let latest = fs::symlink_metadata(&p)?;
                ensure!(
                    regular(&latest)
                        && latest.is_dir()
                        && latest.creation_time() == m.creation_time()
                );
                remove(self.mc, &p, &latest)?;
            } else {
                remove(self.mc, &p, &m)?;
            }
        }
        Ok(())
    }
    fn deprecated(&self) -> Result<()> {
        // Do not erase old recordings or skins. Launcher-generated files are
        // enumerated by name. Unrecognized user directories are left alone.
        for rel in [
            "Personal/network-peers.json",
            "Personal/lan-relay-ports.json",
            "Personal/peer-support-certificate.json",
            "Launcher/Start-MinecraftFromLauncher.ps1",
            "Launcher/Start-Minecraft.ps1",
            "Launcher/Start-Minecraft.cmd",
            "Launcher/standalone-classpath.txt",
            "Launcher/standalone-jvmargs.txt",
            "Launcher/standalone-clientargs.txt",
            "Launcher/minecraft-window-icon.jar",
            "Launcher/launcher-bootstrap-manifest.json",
            "Launcher/runtime-bootstrap-manifest.json",
            "Launcher/bootstrap-manifest.json",
        ] {
            self.check()?;
            let file = under(self.mc, rel)?;
            if file.try_exists()? {
                let m = fs::symlink_metadata(&file)?;
                if m.is_file() {
                    remove(self.mc, &file, &m)?;
                }
            }
        }
        for name in [
            "ManagedComponents/tiptothescales",
            "ManagedComponents/ftb-essentials",
            "ManagedComponents/the-bumblezone",
            "ManagedComponents/oritech",
            "IdentityAdapters",
            "NativeInterop",
            "NoticeOverlay/Agent",
        ] {
            self.retired(&under(self.mc, &format!("Launcher/{name}"))?)?;
        }
        Ok(())
    }
    fn private(&self, pack: &str) -> Result<()> {
        let dir = under(self.mc, &format!("Launcher/PackRuntimes/{pack}"))?;
        let state = under(&dir, ".portable-runtime.json")?;
        if !state.try_exists()? {
            return Ok(());
        }
        // Lease the validated receipt through the entire cleanup. No writes
        // or renames of that receipt are permitted while it is used as proof.
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&state)?;
        ensure!(regular(&file.metadata()?));
        let doc = read_json(&mut file, 32 * MIB)?;
        let keep = live_roots(&doc, pack)?;
        for name in [
            "assets",
            "libraries",
            "versions",
            "runtime",
            "resources",
            "java21-windows-x86-64",
        ] {
            self.check()?;
            if !keep.contains(name) {
                let base = under(&dir, name)?;
                if base.is_dir() {
                    self.retired(&base)?;
                }
            }
        }
        Ok(())
    }
    fn pack(&self, catalog: &lm_packs::Catalog, pack: &str) -> Result<()> {
        let _lease = lm_packs::maintenance_lease(self.mc, pack)?;
        if !lm_packs::published_pack(self.mc, catalog, pack)? {
            return Ok(());
        }
        idle(self.mc)?;
        let root = under(self.mc, &format!("Personal/Instances/{pack}"))?;
        if root.is_dir() {
            self.instance(&root)?;
        }
        self.check()?;
        let _shared = cleanup_runtime(self.mc)?;
        idle(self.mc)?;
        self.private(pack)
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Progress {
    format: u32,
    release: u32,
    completed_steps: BTreeSet<String>,
    deferred_packs: BTreeSet<String>,
    cursors: BTreeMap<String, String>,
}
impl Progress {
    fn read(file: &Path) -> Result<Self> {
        let release = crate::RELEASE.parse()?;
        let mut state = Self {
            format: 1,
            release,
            ..Default::default()
        };
        if file.try_exists()? {
            let doc = read_json(&mut File::open(file)?, 512 * 1024)?;
            let old: Self = serde_json::from_value(doc)?;
            ensure!(old.format == 1, "Неизвестный формат состояния уборки");
            state.deferred_packs = old.deferred_packs;
            if old.release == release {
                state.completed_steps = old
                    .completed_steps
                    .into_iter()
                    .filter(|k| k.starts_with("service:"))
                    .collect();
                state.cursors = old.cursors;
            }
        }
        Ok(state)
    }
    fn finish(&mut self, path: &Path, key: &str, complete: bool) -> Result<()> {
        if complete {
            self.completed_steps.insert(key.into());
            self.cursors.remove(key);
        }
        if let Some(pack) = key.strip_prefix("pack:") {
            if complete {
                self.deferred_packs.remove(pack);
            } else {
                self.deferred_packs.insert(pack.into());
            }
        }
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= 512 * 1024);
        write_atomic(path, &bytes)
    }
}

/// Count pack checks and service work separately. Reserve 100 for a clean
/// finish of both passes, including deletion of the recovery checkpoint.
pub fn cleanup(
    mc: &Path,
    library: &lm_packs::Library,
    catalog: &lm_packs::Catalog,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u8),
) -> Result<Vec<String>> {
    let mut last = 0;
    let mut report = |value| {
        if value > last {
            last = value;
            progress(value);
        }
    };
    let mut warnings = library.maintain_with_progress(catalog, cancel, |p| report(p / 2))?;
    warnings.extend(maintain_with_progress(mc, cancel, |p| {
        report(50 + p.min(99) / 2)
    })?);
    if warnings.is_empty() {
        report(100);
    }
    Ok(warnings)
}

#[cfg(test)]
pub fn maintain(mc: &Path, cancel: &AtomicBool) -> Result<Vec<String>> {
    maintain_with_progress(mc, cancel, |_| {})
}
pub fn maintain_with_progress(
    mc: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u8),
) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let task = Sweep {
        mc,
        cancel,
        start: Cell::new(Instant::now()),
    };
    task.check()?;
    if !current(mc)? {
        return Ok(vec![
            "Обслуживание отложено до завершения переноса служебных каталогов.".to_owned(),
        ]);
    }
    let checkpoint = under(mc, CHECKPOINT)?;
    let mut state = Progress::read(&checkpoint).context(CHECKPOINT)?;
    let library = lm_packs::Library::new(mc.parent().context("Нет каталога программы")?)?;
    let catalog = library.cached_catalog()?;
    let mut work = vec![
        "service:LauncherArchives".to_owned(),
        "service:UpdateTransfers".into(),
        "service:DeprecatedFiles".into(),
    ];
    let mut packs = task
        .entries(&under(mc, "Packs")?)?
        .into_iter()
        .filter(|p| p.is_dir())
        .filter_map(|p| label(&p).map(str::to_owned))
        .filter(|p| catalog.find(p).is_some())
        .collect::<Vec<_>>();
    packs.sort_by_key(|p| !state.deferred_packs.contains(p));
    work.extend(packs.into_iter().map(|s| format!("pack:{s}")));
    progress(0);
    for (index, key) in work.iter().enumerate() {
        task.check()?;
        if !state.completed_steps.contains(key) {
            let result = (|| {
                if key == "service:LauncherArchives" {
                    return task.launcher_logs();
                }
                idle(mc)?;
                match key.as_str() {
                    "service:UpdateTransfers" => task.stale(),
                    "service:DeprecatedFiles" => {
                        let _shared = cleanup_runtime(mc)?;
                        idle(mc)?;
                        task.deprecated()
                    }
                    _ => task.pack(
                        &catalog,
                        key.strip_prefix("pack:").context("Неизвестный этап")?,
                    ),
                }
            })();
            task.check()?;
            state
                .finish(&checkpoint, key, result.is_ok())
                .with_context(|| format!("Запись {CHECKPOINT} после {key}"))?;
            if let Err(e) = result {
                warnings.push(format!("Обслуживание {key} отложено. {e:#}"));
            }
        }
        progress(((index + 1) * 99 / work.len()) as u8);
    }
    if warnings.is_empty() {
        if checkpoint.try_exists()? {
            remove(
                mc,
                &checkpoint,
                &fs::symlink_metadata(&checkpoint).context(CHECKPOINT)?,
            )
            .context(CHECKPOINT)?;
        }
        progress(100);
    }
    Ok(warnings)
}
#[cfg(test)]
mod tests {
    use super::*;
    mod benchmark;
    mod mixed;
    #[test]
    fn distinct_names_within_a_clock_tick() {
        let values: std::collections::HashSet<_> = (0..4096).map(|_| fresh()).collect();
        assert_eq!(values.len(), 4096);
        assert!(
            values
                .iter()
                .all(|name| name.len() == 32 && name.bytes().all(|c| c.is_ascii_hexdigit()))
        );
    }
    struct Stand {
        mc: PathBuf,
        stop: AtomicBool,
    }
    impl Stand {
        fn new() -> Self {
            let exe = std::env::current_exe().unwrap();
            let root = exe
                .parent()
                .unwrap()
                .join(format!("lm-storage-{}", fresh()));
            fs::create_dir(&root).unwrap();
            let mc = root.join("Minecraft");
            fs::create_dir(&mc).unwrap();
            Self {
                mc,
                stop: AtomicBool::new(false),
            }
        }
        fn put(&self, rel: &str, content: &[u8]) -> PathBuf {
            let path = under(&self.mc, rel).unwrap();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }
        fn sweep(&self) -> Sweep<'_> {
            Sweep {
                mc: &self.mc,
                cancel: &self.stop,
                start: Cell::new(Instant::now()),
            }
        }
    }
    impl Drop for Stand {
        fn drop(&mut self) {
            // Only test-owned stands. Never follow the saves junction or any
            // changed or redirected path during cleanup.
            fn cleanup(root: &Path, p: &Path) {
                if !p.starts_with(root) {
                    return;
                }
                let Ok(m) = fs::symlink_metadata(p) else {
                    return;
                };
                if !regular(&m) {
                    return;
                }
                if m.is_dir() {
                    for entry in fs::read_dir(p).into_iter().flatten().flatten() {
                        cleanup(root, &entry.path());
                    }
                    let _ = fs::remove_dir(p);
                } else {
                    let _ = fs::remove_file(p);
                }
            }
            if let Some(root) = self.mc.parent()
                && (root == mixed::qa_root()
                    || (label(root)
                        .is_some_and(|s| s.strip_prefix("lm-storage-").is_some_and(nonce))
                        && root.parent() == std::env::current_exe().unwrap().parent()))
            {
                cleanup(root, root);
            }
        }
    }
    #[test]
    fn maintenance_guards_do_not_recreate_or_pin_after_release() -> Result<()> {
        let s = Stand::new();
        let path = s.mc.join("Personal/Logs/logs.log");
        assert!(parents(&s.mc, &path).is_err());
        assert!(!s.mc.join("Personal").exists());
        s.put("Personal/Logs/logs.log", b"saved");
        let folder = path.parent().unwrap();
        let moved = s.mc.join("Personal/relocated");
        let leases = parents(&s.mc, &path)?;
        assert!(fs::rename(folder, &moved).is_err());
        assert_eq!(fs::read(&path)?, b"saved");
        drop(leases);
        fs::rename(folder, &moved)?;
        assert_eq!(fs::read(moved.join("logs.log"))?, b"saved");
        Ok(())
    }

    #[tokio::test]
    async fn play_priority_protects_the_shared_runtime_during_handoff() -> Result<()> {
        let s = Stand::new();
        s.put("Launcher/.shared-runtime.lock", b"");
        let path = s.mc.join("Launcher/.shared-runtime.lock");
        let cleanup = cleanup_runtime(&s.mc)?;
        let playing = lm_packs::launch_priority(&path, &s.stop);
        tokio::pin!(playing);
        assert!(futures_util::poll!(&mut playing).is_pending());
        drop(cleanup);
        let priority = tokio::time::timeout(Duration::from_secs(2), playing).await??;
        assert!(cleanup_runtime(&s.mc).is_err());
        let actual = named_lock(&path)?;
        drop(priority);
        assert!(cleanup_runtime(&s.mc).is_err());
        drop(actual);
        cleanup_runtime(&s.mc)?;
        Ok(())
    }
    #[test]
    fn migration_preserves_old_receipt_and_retries_after_busy_runtime() {
        let s = Stand::new();
        let old = s.put("Launcher/Runtimes/Мир 1/.portable-runtime.json", b"receipt");
        let lock = named_lock(&s.mc.join("Launcher/.shared-runtime.lock")).unwrap();
        prestart(&s.mc).unwrap();
        assert!(old.is_file() && !s.mc.join(SCHEMA).exists());
        drop(lock);
        fs::create_dir(s.mc.join("Launcher/PackRuntimes")).unwrap();
        prestart(&s.mc).unwrap();
        assert!(!old.exists() && current(&s.mc).unwrap());
        assert_eq!(
            fs::read(s.mc.join("Launcher/PackRuntimes/Мир 1/.portable-runtime.json")).unwrap(),
            b"receipt"
        );
        prestart(&s.mc).unwrap();
        assert!(current(&s.mc).unwrap());
    }
    #[test]
    fn migration_defers_conflicts_and_does_not_merge() {
        let s = Stand::new();
        let a = s.put("Launcher/Runtimes/A/data", b"old");
        let b = s.put("Launcher/PackRuntimes/A/data", b"new");
        prestart(&s.mc).unwrap();
        assert!(!s.mc.join(SCHEMA).exists());
        assert_eq!(fs::read(a).unwrap(), b"old");
        assert_eq!(fs::read(b).unwrap(), b"new");
    }
    #[test]
    fn native_runtime_requires_exact_owner_lease() {
        let s = Stand::new();
        let hash = "a".repeat(64);
        let lease = s.put(&format!("Launcher/Runtime/{hash}.lease"), b"incorrect");
        let old = s.put(&format!("Launcher/Runtime/{hash}/lib.dll"), b"data");
        prestart(&s.mc).unwrap();
        assert!(!s.mc.join(SCHEMA).exists() && old.exists());
        fs::write(lease, format!("LMHOST01\n{hash}\n")).unwrap();
        prestart(&s.mc).unwrap();
        assert!(current(&s.mc).unwrap());
        assert!(
            s.mc.join(format!("Launcher/LauncherRuntime/{hash}/lib.dll"))
                .is_file()
        );
    }
    #[test]
    fn unknown_schema_and_bad_session_block_cleanup() {
        for value in ["{}", r#"{"schemaVersion":2}"#, "broken"] {
            let s = Stand::new();
            let path = s.put(SCHEMA, value.as_bytes());
            let old = s.put("Launcher/Runtimes/A/data", b"x");
            prestart(&s.mc).unwrap();
            assert!(maintain(&s.mc, &s.stop).is_err());
            assert!(old.exists());
            assert_eq!(fs::read_to_string(path).unwrap(), value);
        }
        let s = Stand::new();
        s.put("Personal/ClientSessions/10.json", b"{");
        prestart(&s.mc).unwrap();
        assert!(!s.mc.join(SCHEMA).exists());
    }
    #[test]
    fn rotation_uses_mtime_and_preserves_both_colliding_logs() {
        let s = Stand::new();
        for text in [b"one", b"two"] {
            let log = s.put("Personal/Logs/logs.log", text);
            File::options()
                .write(true)
                .open(log)
                .unwrap()
                .set_modified(UNIX_EPOCH)
                .unwrap();
            prestart(&s.mc).unwrap();
        }
        let dir = s.mc.join("Personal/Logs");
        let logs = s.sweep().entries(&dir).unwrap();
        assert_eq!(logs.len(), 2);
        assert!(logs.iter().all(|f| archive(label(f).unwrap())));
        assert!(dir.join("logs-19700101-000000.log").is_file());
        let arbitrary = s.put("Personal/Logs/my-notes.log", b"keep");
        s.sweep().launcher_logs().unwrap();
        assert_eq!(s.sweep().entries(&dir).unwrap(), [arbitrary]);
    }
    #[test]
    fn only_expired_idle_atomic_files_are_removed() -> Result<()> {
        let s = Stand::new();
        for base in ["", "Personal/", "Launcher/"] {
            let temp = |id: &str| s.put(&format!("{base}.draft.{id}.tmp"), b"draft");
            let abandoned = temp(&fresh());
            let recent = temp(&fresh());
            let held = temp(&fresh());
            let manual = temp("mine");
            for path in [&abandoned, &held, &manual] {
                File::options()
                    .write(true)
                    .open(path)?
                    .set_modified(UNIX_EPOCH)?;
            }
            let lock = File::options().read(true).share_mode(0).open(&held)?;
            s.sweep().stale()?;
            assert!(!abandoned.exists());
            drop(lock);
            assert_eq!(fs::read(&held)?, b"draft");
            s.sweep().stale()?;
            assert!(!held.exists());
            for path in [recent, manual] {
                assert_eq!(fs::read(path)?, b"draft");
            }
        }
        Ok(())
    }
    #[test]
    fn held_log_and_orphaned_update_journal_preserve_their_inputs() {
        let s = Stand::new();
        let p = s.put("Personal/Logs/logs.log", b"held");
        let _hold = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&p)
            .unwrap();
        prestart(&s.mc).unwrap();
        assert!(p.exists());
        let file = s.put("Personal/Updates/LANMinecraft.exe.download", b"update");
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        let journal = s.put("Personal/Updates/install-journal.json", b"{}");
        s.sweep().stale().unwrap();
        assert!(file.exists());
        fs::remove_file(journal).unwrap();
        s.sweep().stale().unwrap();
        assert!(!file.exists());
    }
    #[test]
    fn instance_log_retains_e4steam_and_preserves_busy_debug_source() {
        let s = Stand::new();
        let log=s.put("Personal/Instances/Мир/logs/debug.log",
            b"[time] [main/INFO] [init]: e4steam in list\n[time] [e4steam-client/DEBUG] [session]: connected\n  stack\n[time] [main/WARN] [x]: ignored\n");
        let dir = log.parent().unwrap().parent().unwrap();
        let hold = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&log)
            .unwrap();
        assert!(s.sweep().instance(dir).is_err() && log.exists());
        drop(hold);
        s.sweep().instance(dir).unwrap();
        assert!(!log.exists());
        let kept = fs::read_to_string(dir.join("logs/e4steam-previous.log")).unwrap();
        assert!(kept.contains("connected") && kept.contains("stack"));
        assert!(!kept.contains("in list") && !kept.contains("ignored"));
    }
    #[test]
    fn both_passes_advance_and_only_success_reaches_100() -> Result<()> {
        let s = Stand::new();
        prestart(&s.mc)?;
        let lib = lm_packs::Library::new(s.mc.parent().unwrap())?;
        let catalog = lib.cached_catalog()?;
        let stale = s.put("Launcher/standalone-jvmargs.txt", b"legacy");
        let lock = File::options().read(true).share_mode(0).open(&stale)?;
        let mut steps = vec![];
        let warnings = cleanup(&s.mc, &lib, &catalog, &s.stop, |p| steps.push(p))?;
        assert!(!warnings.is_empty() && !steps.contains(&100));
        assert!(stale.exists() && s.mc.join(CHECKPOINT).exists());
        drop(lock);
        steps.clear();
        assert!(cleanup(&s.mc, &lib, &catalog, &s.stop, |p| steps.push(p))?.is_empty());
        assert!(steps.windows(2).all(|w| w[0] < w[1]));
        assert!(steps.iter().any(|&p| p > 0 && p < 50));
        assert!(steps.iter().any(|&p| p > 50 && p < 100));
        assert_eq!(steps.last(), Some(&100));
        assert!(!stale.exists() && !s.mc.join(CHECKPOINT).exists());
        Ok(())
    }
    #[test]
    fn blocked_checkpoint_reports_path_and_retries() -> Result<()> {
        let s = Stand::new();
        let launcher = s.mc.join("Launcher");
        fs::create_dir_all(&launcher)?;
        let pin = OpenOptions::new()
            .access_mode(1)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(TEMP_FLAGS)
            .open(&launcher)?;
        assert!(mark_current(&s.mc).is_err());
        drop(pin);
        mark_current(&s.mc)?;
        let checkpoint = s.put(CHECKPOINT, b"{}");
        let lock = File::options().read(true).share_mode(0).open(&checkpoint)?;
        let err = maintain(&s.mc, &s.stop).unwrap_err();
        assert!(format!("{err:#}").contains(CHECKPOINT));
        drop(lock);
        fs::remove_file(&checkpoint)?;
        assert!(maintain(&s.mc, &s.stop)?.is_empty());
        assert!(!checkpoint.exists());
        Ok(())
    }
    #[test]
    fn unknown_instance_files_and_personal_data_survive() {
        let s = Stand::new();
        prestart(&s.mc).unwrap();
        let a = s.put("Personal/Instances/Local/logs/debug.log", b"personal");
        let b = s.put("Worlds/Local/level.dat", b"world");
        let c = s.put("Launcher/MyFolder/data", b"unknown");
        let d = s.put("Personal/Skin/avatar.png", b"skin");
        let e = s.put("Packs/.pack-sync-stage-plan-thing/payload", b"unknown");
        let old = s.put("Launcher/standalone-jvmargs.txt", b"legacy");
        let mut progress = vec![];
        maintain_with_progress(&s.mc, &s.stop, |p| progress.push(p)).unwrap();
        assert!(progress.is_sorted() && progress.last() == Some(&100));
        assert!(!old.exists() && !s.mc.join(CHECKPOINT).exists());
        for file in [a, b, c, d, e] {
            assert!(file.is_file());
        }
    }
    #[test]
    fn leased_pack_is_deferred_while_independent_steps_finish_then_retried() -> Result<()> {
        let s = Stand::new();
        prestart(&s.mc)?;
        let catalog = lm_packs::Library::new(s.mc.parent().unwrap())?.cached_catalog()?;
        let busy = &catalog.packs[0].relative_path;
        let free = &catalog.packs[1].relative_path;
        for pack in [busy, free] {
            s.put(&format!("Packs/{pack}/mine.txt"), b"keep");
        }
        let lease = lm_packs::maintenance_lease(&s.mc, busy)?;
        let stale = s.put("Launcher/standalone-jvmargs.txt", b"legacy");
        let checkpoint = s.mc.join(CHECKPOINT);
        let mut steps = Vec::new();
        let warnings = maintain_with_progress(&s.mc, &s.stop, |p| steps.push(p))?;
        assert!(warnings.iter().any(|w| w.contains(busy)));
        assert!(!stale.exists() && !steps.contains(&100));
        let state: Progress = serde_json::from_slice(&fs::read(&checkpoint)?)?;
        assert!(state.deferred_packs.contains(busy));
        assert!(state.completed_steps.contains(&format!("pack:{free}")));
        assert!(!state.completed_steps.contains(&format!("pack:{busy}")));
        drop(lease);
        steps.clear();
        assert!(
            maintain_with_progress(&s.mc, &s.stop, |p| {
                if p == 100 {
                    assert!(!checkpoint.exists());
                }
                steps.push(p);
            })?
            .is_empty()
        );
        assert_eq!(steps.last(), Some(&100));
        for pack in [busy, free] {
            assert_eq!(
                fs::read(s.mc.join("Packs").join(pack).join("mine.txt"))?,
                b"keep"
            );
        }
        Ok(())
    }
    #[test]
    fn stops_at_checkpoints_and_resumes_completed_steps() {
        let s = Stand::new();
        prestart(&s.mc).unwrap();
        let stale = s.put("Personal/network-peers.json", b"{}");
        let r = maintain_with_progress(&s.mc, &s.stop, |p| {
            if p > 0 {
                s.stop.store(true, Ordering::Release);
            }
        });
        assert!(r.is_err() && stale.exists());
        assert!(
            Progress::read(&s.mc.join(CHECKPOINT))
                .unwrap()
                .completed_steps
                .contains("service:LauncherArchives")
        );
        s.stop.store(false, Ordering::Release);
        maintain(&s.mc, &s.stop).unwrap();
        assert!(!stale.exists() && !s.mc.join(CHECKPOINT).exists());
    }
    #[test]
    fn private_runtime_requires_valid_state_and_preserves_referenced_trees() {
        let s = Stand::new();
        let refd = s.put("Launcher/PackRuntimes/A/assets/index.json", b"index");
        let old = s.put("Launcher/PackRuntimes/A/libraries/jar", b"old");
        let state = s.put(
            "Launcher/PackRuntimes/A/.portable-runtime.json",
            br#"{"schemaVersion":6,"files":{"../escape":{}}}"#,
        );
        assert!(s.sweep().private("A").is_err() && old.exists());
        fs::write(
            state,
            br#"{"schemaVersion":6,"files":{"Runtimes/A/assets/index.json":{}}}"#,
        )
        .unwrap();
        s.sweep().private("A").unwrap();
        assert!(!old.exists() && refd.exists());
    }
    #[test]
    fn log_limits_keep_latest_crash_and_unknown_archives() {
        let s = Stand::new();
        let now = SystemTime::now();
        let create = |rel: &str, size: u64, age: u64| {
            let file = s.put(rel, b"");
            let handle = OpenOptions::new().write(true).open(&file).unwrap();
            handle.set_len(size).unwrap();
            handle.set_modified(now - Duration::from_secs(age)).unwrap();
            file
        };
        let first = create("Personal/Logs/logs-20260101-000000.log", 9 * MIB, 2);
        let second = create("Personal/Logs/steam-spike-20260101-000001.log", 8 * MIB, 1);
        let named = create("Personal/Logs/manual-old.log", 20, DAY * 10);
        s.sweep().launcher_logs().unwrap();
        assert!(second.is_file() && !first.exists() && named.is_file());
        let latest = create("Personal/Instances/Pack/logs/latest.log", 8, DAY * 30);
        let large = create(
            "Personal/Instances/Pack/logs/archive.log.gz",
            64 * MIB + 1,
            1,
        );
        let crash = create(
            "Personal/Instances/Pack/crash-reports/crash-2026-12-29_14.07.08-client.txt",
            20,
            30,
        );
        let expired = create(
            "Personal/Instances/Pack/crash-reports/crash-2026-10-19_14.07.08-server.txt",
            20,
            DAY * 8,
        );
        s.sweep()
            .instance(latest.parent().unwrap().parent().unwrap())
            .unwrap();
        assert!(latest.exists() && !large.exists() && crash.exists() && !expired.exists());
    }
    #[test]
    fn broken_rolled_debug_preserves_every_source_and_previous_transcript() {
        let s = Stand::new();
        let gz = s.put("Personal/Instances/Pack/logs/debug-1.log.gz", b"broken");
        let current = s.put(
            "Personal/Instances/Pack/logs/debug.log",
            b"[time] [e4steam/DEBUG] [session]: hello",
        );
        let saved = s.put(
            "Personal/Instances/Pack/logs/e4steam-previous.log",
            b"earlier",
        );
        assert!(
            s.sweep()
                .instance(gz.parent().unwrap().parent().unwrap())
                .is_err()
        );
        assert!(current.exists() && gz.exists());
        assert_eq!(fs::read(saved).unwrap(), b"earlier");
    }
    #[test]
    fn owned_runtime_preserves_protected_subtrees_and_held_files() {
        let s = Stand::new();
        let root = s.mc.join("Launcher/PackRuntimes/A/resources");
        let protected = s.put(
            "Launcher/PackRuntimes/A/resources/shaderpacks/a.zip",
            b"user",
        );
        let other = s.put("Launcher/PackRuntimes/A/resources/data.json", b"cache");
        assert!(s.sweep().retired(&root).is_err());
        assert!(protected.exists() && other.exists());
        let _hold = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&other)
            .unwrap();
        assert!(s.sweep().retired(&other).is_err() && other.exists());
    }
}
