//! File boundaries shared by local saves, recovery and peer imports.
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
pub(crate) fn stamp(time: impl Into<OffsetDateTime>) -> String {
    let t = time.into();
    t.replace_nanosecond(t.nanosecond() / 100 * 100)
        .unwrap_or(t)
        .format(&Rfc3339)
        .unwrap_or_default()
}
pub(crate) fn now() -> String {
    stamp(OffsetDateTime::now_utc())
}
pub(crate) fn parse_time(s: &str) -> io::Result<OffsetDateTime> {
    OffsetDateTime::parse(s, &Rfc3339).map_err(|_| invalid("Некорректное время файла"))
}
pub(crate) fn valid_leaf(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && !name.ends_with([' ', '.'])
        && !name.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
        && !matches!(
            base.as_str(),
            "CON" | "CONIN$" | "CONOUT$" | "PRN" | "AUX" | "NUL"
        )
        && !base
            .strip_prefix("COM")
            .or_else(|| base.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
}
pub(crate) fn is_link(m: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.is_symlink()
    }
}
pub(crate) fn checked(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if is_link(&m) => Err(invalid(format!(
            "Обнаружена ссылка в папке мира: {}",
            path.display()
        ))),
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
pub(crate) fn guard(root: &Path, path: &Path) -> io::Result<()> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| invalid("Путь за пределами переносимой папки"))?;
    checked(root)?;
    let mut p = root.to_owned();
    for c in rel.components() {
        let Component::Normal(leaf) = c else {
            return Err(invalid("Недопустимый путь мира"));
        };
        if !leaf.to_str().is_some_and(valid_leaf) {
            return Err(invalid("Недопустимое имя файла мира"));
        }
        p.push(leaf);
        checked(&p)?;
    }
    Ok(())
}
pub(crate) fn checked_join(root: &Path, rel: &str) -> io::Result<PathBuf> {
    if !rel.split('/').all(valid_leaf) {
        return Err(invalid(format!("Некорректный путь: {rel}")));
    }
    let p = root.join(rel);
    guard(root, &p)?;
    Ok(p)
}
pub(crate) fn children(dir: &Path) -> io::Result<Vec<PathBuf>> {
    if checked(dir)?.is_none() {
        return Ok(Vec::new());
    }
    fs::read_dir(dir)?.map(|e| e.map(|v| v.path())).collect()
}
pub(crate) fn filename(path: &Path) -> io::Result<&str> {
    path.file_name()
        .and_then(|s| s.to_str())
        .filter(|s| valid_leaf(s))
        .ok_or_else(|| invalid("Некорректное имя файла"))
}
pub(crate) fn limited_read(file: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if checked(file)?.is_none_or(|m| !m.is_file() || m.len() > limit) {
        return Err(invalid(format!(
            "Нет файла или превышен размер: {}",
            file.display()
        )));
    }
    let mut data = Vec::new();
    File::open(file)?.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(invalid("Файл превышает допустимый размер"));
    }
    Ok(data)
}
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = limited_read(path, 32 << 20)?;
    serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .map_err(|e| invalid(format!("{}: {e}", path.display())))
}
pub(crate) fn json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    atomic(path, &serde_json::to_vec_pretty(value)?)
}
pub(crate) fn retry<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for i in 1..=5 {
        match operation() {
            Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => {
                std::thread::sleep(Duration::from_millis(50 * i))
            }
            r => return r,
        }
    }
    operation()
}
/// A first publication must not overwrite a concurrently created file.
pub(crate) fn rename_new(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        // MoveFileW does not add the extended-length prefix used by std::fs.
        // Revision filenames commonly cross MAX_PATH on portable installations.
        let full = |p: &Path| -> io::Result<PathBuf> {
            let parent = p
                .parent()
                .ok_or_else(|| invalid("Некорректный путь переноса"))?;
            Ok(fs::canonicalize(parent)?.join(filename(p)?))
        };
        let from = wide(&full(source)?);
        let to = wide(&full(destination)?);
        // SAFETY: both NUL-terminated strings outlive this synchronous call.
        if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(from.as_ptr(), to.as_ptr()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if fs::symlink_metadata(destination).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, destination)
    }
}
pub(crate) fn atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| invalid("Не указана папка для записи"))?;
    checked(dir)?;
    fs::create_dir_all(dir)?;
    let exists = checked(path)?.is_some();
    let tmp = dir.join(format!(".{}.tmp", Uuid::new_v4().simple()));
    let mut f = File::create_new(&tmp)?;
    let result = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        retry(|| {
            if exists {
                fs::rename(&tmp, path)
            } else {
                rename_new(&tmp, path)
            }
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
pub(crate) fn hash(file: &Path) -> io::Result<String> {
    checked(file)?;
    let mut digest = Sha256::new();
    io::copy(&mut File::open(file)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}
/// Hold both a Windows sharing exclusion and the range lock while rewriting.
pub(crate) fn lock_closed(world: &Path) -> io::Result<Option<File>> {
    let path = world.join("session.lock");
    if checked(&path)?.is_none() {
        return Ok(None);
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0x4); // Permit delete requests while refusing read/write access.
    }
    let f = opts.open(path).map_err(|_| {
        invalid(format!(
            "Мир {} открыт. Закройте его в Minecraft.",
            world.display()
        ))
    })?;
    f.try_lock().map_err(io::Error::from)?;
    Ok(Some(f))
}
pub(crate) fn inspect_tree(root: &Path) -> io::Result<()> {
    let mut pending = vec![root.to_owned()];
    while let Some(p) = pending.pop() {
        if checked(&p)?.is_some_and(|m| m.is_dir()) {
            pending.extend(children(&p)?);
        }
    }
    Ok(())
}
pub(crate) fn remove_tree(root: &Path, path: &Path) -> io::Result<()> {
    if root == path {
        return Err(invalid("Удаление корневого каталога недопустимо"));
    }
    guard(root, path)?;
    if !path.try_exists()? {
        return Ok(());
    }
    inspect_tree(path)?;
    fs::remove_dir_all(path)
}
