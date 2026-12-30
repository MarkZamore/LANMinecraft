use super::*;
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, GetDiskFreeSpaceExW,
    },
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    },
};

pub(crate) fn segment(s: &str) -> bool {
    let name = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    !s.is_empty()
        && s.encode_utf16().count() <= 255
        && !s.ends_with(['.', ' '])
        && !s.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
        && !matches!(
            name.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            name.strip_prefix(p).is_some_and(|suffix| {
                suffix.chars().count() == 1 && "123456789¹²³".contains(suffix)
            })
        })
}
pub(crate) fn folder(name: &str) -> Result<()> {
    ensure!(
        segment(name) && name == name.trim() && name.encode_utf16().count() <= 120,
        "Недопустимое имя сборки {name:?}"
    );
    Ok(())
}
pub(crate) fn relative(s: &str) -> Result<()> {
    ensure!(
        s.encode_utf16().count() <= 512 && s.split('/').all(segment),
        "Недопустимый путь {s:?}"
    );
    Ok(())
}
pub(crate) fn under(root: &Path, path: &str) -> Result<PathBuf> {
    relative(path)?;
    safe_join(root, Path::new(path))
}
pub(crate) fn ordinary(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
        Ok(m) => {
            ensure!(
                m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "Путь содержит ссылку {}",
                path.display()
            );
            Ok(true)
        }
    }
}
/// A link can be dangling between moving Worlds/<old> and replacing the
/// instance junction. Path::exists() follows the link and misses that case.
pub(crate) fn directory_link(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}
// Size, timestamp and bytes must refer to the same open file. Never follow
// a replacement reparse point between checking metadata and reading data.
pub(crate) fn open_payload(path: &Path) -> Result<(File, fs::Metadata)> {
    let f = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let m = f.metadata()?;
    ensure!(
        m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Ожидался файл {}",
        path.display()
    );
    Ok((f, m))
}

pub(crate) fn digest_payload(mut f: File, size: u64) -> Result<String> {
    let mut digest = Sha256::new();
    if size >= 128 * 1024 {
        let mut reader = std::io::BufReader::with_capacity(128 * 1024, f);
        std::io::copy(&mut reader, &mut digest)?;
    } else {
        std::io::copy(&mut f, &mut digest)?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(crate) fn hash_file(path: &Path) -> Result<String> {
    let (f, m) = open_payload(path)?;
    digest_payload(f, m.len())
}
pub(crate) fn free_space(path: &Path, size: u64) -> Result<()> {
    let mut bytes = 0;
    let existing = path
        .ancestors()
        .find(|p| p.is_dir())
        .context("Нет доступного диска")?;
    let path: Vec<_> = existing.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the buffer is NUL-terminated, bytes lives for the entire call.
    ensure!(
        unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut bytes,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } != 0
            && bytes >= size,
        "Недостаточно места для сборки (требуется {size} байт)."
    );
    Ok(())
}

#[derive(Debug)]
pub(crate) struct Lease {
    _handle: File,
}
impl Lease {
    pub fn new(path: &Path) -> Result<Self> {
        fs::create_dir_all(path.parent().context("Не задан каталог блокировки")?)?;
        ordinary(path)?;
        let file = File::options()
            .write(true)
            .read(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .context("Завершите текущую операцию со сборкой")?;
        ensure!(file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0);
        Ok(Self { _handle: file })
    }
}

pub(crate) struct Stage(pub PathBuf);
impl Stage {
    pub fn new(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        let dir = under(
            root,
            &format!(".pack-sync-stage-plan-{}", Uuid::new_v4().simple()),
        )?;
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent()
            && self
                .0
                .file_name()
                .is_some_and(|p| p.to_string_lossy().starts_with(".pack-sync-stage-plan-"))
        {
            let _ = remove_plain_tree(parent, &self.0);
        }
    }
}
/// Recheck each descendant. A junction is never authority to remove its target.
pub(crate) fn remove_plain_tree(root: &Path, path: &Path) -> Result<()> {
    let rel = path.strip_prefix(root)?;
    ensure!(!rel.as_os_str().is_empty() && safe_join(root, rel)? == path);
    if !ordinary(path)? {
        return Ok(());
    }
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            remove_plain_tree(root, &entry?.path())?;
        }
        fs::remove_dir(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(crate) fn walk(root: &Path, include: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    if !ordinary(root)? {
        return Ok(paths);
    }
    let mut stack = vec![(root.to_owned(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Недопустимое имя файла"))?;
            let rel = format!("{prefix}{name}");
            if !include(&rel) {
                continue;
            }
            let path = under(root, &rel)?;
            if !ordinary(&path)? {
                continue;
            }
            if path.is_dir() {
                stack.push((path, rel + "/"))
            } else {
                paths.push(rel)
            }
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

pub(crate) fn copy_checked(
    mut input: impl Read,
    mut out: impl Write,
    size: u64,
    cancel: &AtomicBool,
) -> Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 128 * 1024];
    let mut left = size;
    while left > 0 {
        check(cancel)?;
        let n = left.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..n])?;
        digest.update(&buffer[..n]);
        out.write_all(&buffer[..n])?;
        left -= n as u64;
    }
    ensure!(
        input.read(&mut buffer[..1])? == 0,
        "Файл длиннее ожидаемого"
    );
    Ok(format!("{:x}", digest.finalize()))
}

pub(crate) fn replace_file(src: &Path, dest: &Path, link: bool) -> Result<bool> {
    let parent = dest.parent().context("Не указан каталог")?;
    fs::create_dir_all(parent)?;
    let scratch = under(parent, &format!(".pack-{}.tmp", Uuid::new_v4().simple()))?;
    let linked = link && fs::hard_link(src, &scratch).is_ok();
    let result = (|| {
        if !linked {
            let mut output = File::create_new(&scratch)?;
            std::io::copy(&mut File::open(src)?, &mut output)?;
            output.sync_all()?;
        }
        for attempt in 0..5 {
            ordinary(dest)?;
            match fs::rename(&scratch, dest) {
                Ok(()) => return Ok(linked),
                Err(_) if attempt < 4 => std::thread::sleep(std::time::Duration::from_millis(120)),
                Err(e) => return Err(e.into()),
            }
        }
        bail!("Не удалось записать {}", dest.display())
    })();
    if result.is_err() {
        let _ = fs::remove_file(scratch);
    }
    result
}

impl Library {
    pub(crate) fn stopped(&self, name: &str) -> Result<()> {
        let root = self.dir("Personal/ClientSessions")?;
        if !root.is_dir() {
            return Ok(());
        }
        for item in fs::read_dir(&root)? {
            let path = item?.path();
            if !ordinary(&path)? || path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(session) = load::<Value>(&path, 1024 * 1024) else {
                continue;
            };
            // 558 and the Rust launcher write PascalCase. Some old markers
            // use camelCase and omit the timestamp. Never resolve an ambiguous
            // identity by picking whichever spelling happens to appear first.
            if !["PackRelativePath", "packRelativePath"]
                .iter()
                .any(|&key| session[key].as_str().is_some_and(|v| eq(v, name)))
            {
                continue;
            }
            let field = |key: &str, alias: &str| match (session.get(key), session.get(alias)) {
                (Some(_), Some(_)) => bail!("Дублирующееся поле {key} в записи запущенной игры"),
                (a, b) => Ok(a.or(b)),
            };
            field("PackRelativePath", "packRelativePath")?;
            let pid = field("ProcessId", "processId")?
                .and_then(Value::as_u64)
                .and_then(|id| u32::try_from(id).ok())
                .filter(|id| *id != 0)
                .context("Неизвестный процесс запущенной игры")?;
            let saved = field("StartedUtc", "startedUtc")?
                .and_then(Value::as_str)
                .and_then(|v| {
                    time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc3339)
                        .ok()
                });
            // SAFETY: we only query the process and close the owned handle immediately.
            let created = unsafe {
                let process = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                );
                if process.is_null() {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                        continue;
                    }
                    return Err(error).context("Не удалось подтвердить завершение игры.");
                }
                let mut start = FILETIME::default();
                let mut end = FILETIME::default();
                let mut kernel = FILETIME::default();
                let mut user = FILETIME::default();
                let ok = GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user);
                let state = WaitForSingleObject(process, 0);
                CloseHandle(process);
                if state == WAIT_OBJECT_0 {
                    continue;
                }
                ensure!(
                    ok != 0 && state == WAIT_TIMEOUT,
                    "Не удалось подтвердить завершение игры."
                );
                ((start.dwHighDateTime as u64) << 32) + start.dwLowDateTime as u64
            };
            ensure!(
                saved.is_some_and(|t| ((t.unix_timestamp_nanos() / 100 + 116444736000000000)
                    - i128::from(created))
                .abs()
                    >= 20_000_000),
                "Закройте Minecraft перед изменением сборки."
            );
        }
        Ok(())
    }
}

#[test]
fn pack_guard_recognizes_558_and_legacy_session_fields() -> Result<()> {
    let stage = Stage::new(std::env::current_exe()?.parent().unwrap())?;
    let lib = Library::new(&stage.0)?;
    let id = std::process::id();
    let file = lib.dir(&format!("Personal/ClientSessions/{id}.json"))?;
    for mut note in [
        json!({"PackRelativePath":"Сборка", "ProcessId":id}),
        json!({"packRelativePath":"Сборка", "processId":id}),
    ] {
        save(&file, &note)?;
        assert!(lib.stopped("сборка").is_err());
        lib.stopped("Другая")?;
        let key = if note.get("ProcessId").is_some() {
            "StartedUtc"
        } else {
            "startedUtc"
        };
        note[key] = "2000-01-01T00:00:00Z".into();
        save(&file, &note)?;
        lib.stopped("Сборка")?; // reused PID
        for (field, value) in [
            ("packRelativePath", json!("Другая")),
            ("processId", json!(0)),
            ("startedUtc", json!("2001-01-01T00:00:00Z")),
        ] {
            let mut conflict = note.clone();
            let alias = if conflict.get(field).is_some() {
                field[..1].to_uppercase() + &field[1..]
            } else {
                field.to_owned()
            };
            conflict[alias] = value;
            save(&file, &conflict)?;
            assert!(lib.stopped("Сборка").is_err(), "{field}");
            assert_eq!(load::<Value>(&file, 4096)?, conflict);
        }
    }
    Ok(())
}

#[test]
fn pack_guard_allows_a_signalled_process_with_an_open_handle() -> Result<()> {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe()?;
    let stage = Stage::new(exe.parent().unwrap())?;
    let lib = Library::new(&stage.0)?;
    let mut child = Command::new(exe)
        .arg("--list")
        .stdout(Stdio::null())
        .spawn()?;
    let pid = child.id();
    assert!(child.wait()?.success());
    let file = lib.dir(&format!("Personal/ClientSessions/{pid}.json"))?;
    save(
        &file,
        &json!({"PackRelativePath":"Сборка", "ProcessId":pid}),
    )?;
    lib.stopped("Сборка")?;
    assert!(file.exists());
    drop(child);
    Ok(())
}
