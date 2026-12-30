use anyhow::{Context, Result, ensure};
use std::os::windows::io::AsRawHandle;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

fn ordinary(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Перенаправление пути запрещено: {}",
            path.display()
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn valid_component(s: &str) -> bool {
    let base = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(&*base, "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|p| {
            base.strip_prefix(p)
                .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
        });
    !s.is_empty()
        && !device
        && !s.ends_with(['.', ' '])
        && !s
            .chars()
            .any(|ch| ch.is_control() || "<>:\"|?*".contains(ch))
}

/// Validate untrusted manifest paths before joining. Parents are checked again
/// under open handles at publication time.
pub fn safe_join(root: &Path, relative: &Path) -> Result<PathBuf> {
    let text = relative.to_str().context("Путь не представлен в Unicode")?;
    ensure!(
        !text.is_empty() && text.split(['\\', '/']).all(valid_component),
        "Недопустимый относительный путь: {text}"
    );
    let mut path = root.to_path_buf();
    ordinary(root)?;
    for part in relative.components() {
        let Component::Normal(segment) = part else {
            anyhow::bail!("Ожидался относительный путь")
        };
        path.push(segment);
        ordinary(&path)?;
    }
    Ok(path)
}

// Keep all directory names stable during the operation. Windows denies a rename
// while an ancestor handle without FILE_SHARE_DELETE remains open.
pub(crate) fn parents(path: &Path) -> Result<Vec<File>> {
    let absolute = std::path::absolute(path)?;
    let parent = absolute.parent().context("Не задан каталог файла")?;
    let mut result = Vec::new();
    for dir in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if dir.parent().is_none() {
            continue;
        }
        if !dir.try_exists()? {
            match fs::create_dir(dir) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
        }
        let handle = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)
            .with_context(|| format!("Защита каталога {}", dir.display()))?;
        let m = handle.metadata()?;
        ensure!(
            m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Небезопасный каталог {}",
            dir.display()
        );
        result.push(handle);
    }
    ordinary(&absolute)?;
    Ok(result)
}

static NEXT: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Stage {
    pub path: PathBuf,
    _guards: Vec<File>,
    committed: bool,
}
impl Stage {
    pub fn new(destination: &Path) -> Result<(Self, File)> {
        let guards = parents(destination)?;
        let parent = destination.parent().context("У файла нет каталога")?;
        for _ in 0..32 {
            let path = parent.join(format!(
                ".lm-{}-{}.part",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .share_mode(0)
                .open(&path)
            {
                Ok(file) => {
                    return Ok((
                        Self {
                            path,
                            _guards: guards,
                            committed: false,
                        },
                        file,
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("Невозможно выделить временное имя")
    }
    pub fn commit(mut self, destination: &Path) -> Result<()> {
        ordinary(destination)?;
        let _hold = OpenOptions::new()
            .read(true)
            .share_mode(
                FILE_SHARE_READ | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
            )
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.path)?;
        let mut info: BY_HANDLE_FILE_INFORMATION = Default::default();
        // SAFETY: _hold owns a live file handle and info is writable for the call.
        if unsafe { GetFileInformationByHandle(_hold.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(
            info.nNumberOfLinks == 1 && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Временный файл подменён"
        );
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(&self.path), wide(destination));
        // SAFETY: NUL-terminated buffers live for the entire synchronous call.
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        self.committed = true;
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let (stage, mut out) = Stage::new(path)?;
    out.write_all(bytes)?;
    out.sync_all()?;
    drop(out);
    stage.commit(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_ambiguous_names() {
        let base = Path::new(".");
        for s in [
            "",
            "..",
            "../x",
            "a/./b",
            "a\\..\\b",
            "C:rel",
            "D:\\x",
            "\\\\host\\share",
            "a/CON.png",
            "conout$",
            "a/aux .txt",
            "LPT³.log",
            "a:b",
            "a. ",
            "file.",
            "a//b",
        ] {
            assert!(safe_join(base, Path::new(s)).is_err(), "{s}");
        }
        assert!(safe_join(base, Path::new("Папка сборки/Minecraft.jar")).is_ok());
    }
    #[test]
    fn aborted_writer_keeps_last_complete_version() -> Result<()> {
        let dir = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("io-{}", std::process::id()));
        let p = dir.join("Файл 1");
        write_atomic(&p, b"before")?;
        let (tmp, file) = Stage::new(&p)?;
        drop(file);
        drop(tmp);
        assert_eq!(fs::read(&p)?, b"before");
        write_atomic(&p, b"after")?;
        assert_eq!(fs::read(&p)?, b"after");
        fs::remove_file(p)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
