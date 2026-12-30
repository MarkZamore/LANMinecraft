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
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileDispositionInfo, FileRenameInfo, GetFileInformationByHandle, SetFileInformationByHandle,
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

fn directory(dir: &Path, access: u32) -> io::Result<File> {
    let handle = OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)?;
    let m = handle.metadata()?;
    if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Небезопасный каталог {}", dir.display()),
        ));
    }
    Ok(handle)
}

/// Hold an existing directory inside the portable data tree. A metadata-only
/// handle (access 0) does not participate in Windows' rename sharing checks.
pub fn guard_directory(dir: &Path) -> io::Result<File> {
    directory(dir, FILE_LIST_DIRECTORY)
}

fn same_root(dir: &Path, root: &Path) -> bool {
    if dir == root {
        return true;
    }
    if !dir
        .file_name()
        .zip(root.file_name())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        return false;
    }
    // Match the complete install path, not the first/last directory called
    // Minecraft. The updater can supply the equivalent extended Win32 path.
    fn normalized(path: &Path) -> Option<String> {
        let text = path.to_str()?.replace('/', "\\");
        let plain = text.strip_prefix(r"\\?\").unwrap_or(&text);
        if let Some(share) = plain.strip_prefix(r"UNC\") {
            return Some(format!(r"\\{share}"));
        }
        Some(plain.to_owned())
    }
    normalized(dir)
        .zip(normalized(root))
        .is_some_and(|(left, right)| {
            left.chars().count() == right.chars().count()
                && left
                    .chars()
                    .zip(right.chars())
                    .all(|(a, b)| a.to_uppercase().eq(b.to_uppercase()))
        })
}

pub fn parents(path: &Path) -> Result<Vec<File>> {
    static ROOT: std::sync::LazyLock<io::Result<PathBuf>> =
        std::sync::LazyLock::new(|| std::env::current_exe().map(|p| p.with_file_name("Minecraft")));
    parents_in(ROOT.as_ref()?, path, true)
}

/// Maintenance must not recreate directories that disappeared during a sweep.
pub fn guard_existing_parents(root: &Path, path: &Path) -> Result<Vec<File>> {
    parents_in(root, path, false)
}

fn parents_in(root: &Path, path: &Path, create: bool) -> Result<Vec<File>> {
    let absolute = std::path::absolute(path)?;
    let parent = absolute.parent().context("Не задан каталог файла")?;
    let mut result = Vec::new();
    let mut protected = false;
    for dir in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if dir.parent().is_none() {
            continue;
        }
        protected = protected || same_root(dir, root);
        if create && !dir.try_exists()? {
            match fs::create_dir(dir) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
        }
        let handle = if protected {
            guard_directory(dir)
        } else {
            directory(dir, 0)
        }
        .with_context(|| format!("Защита каталога {}", dir.display()))?;
        result.push(handle);
    }
    ensure!(create || protected, "Файл вне защищаемой папки");
    ordinary(&absolute)?;
    Ok(result)
}

static NEXT: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Stage {
    pub path: PathBuf,
    handle: File,
    _guards: Vec<File>,
    keep: bool,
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
                .access_mode(FILE_GENERIC_WRITE | DELETE)
                .share_mode(0)
                .open(&path)
            {
                Ok(file) => {
                    let stage = Self {
                        path,
                        handle: file,
                        _guards: guards,
                        keep: false,
                    };
                    let writer = stage.handle.try_clone()?;
                    return Ok((stage, writer));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("Невозможно выделить временное имя")
    }
    /// A reusable sibling is never truncated before the exclusive handle,
    /// ancestor leases and single-link identity are all in place.
    pub(crate) fn resume(destination: &Path) -> Result<(Self, File)> {
        let guards = parents(destination)?;
        let parent = destination.parent().context("У файла нет каталога")?;
        let mut partial = destination
            .file_name()
            .context("Не задано имя файла")?
            .to_owned();
        partial.push(".part");
        let path = safe_join(parent, Path::new(&partial))?;
        let handle = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(0)
            .open(&path)?;
        let stage = Self {
            path,
            handle,
            _guards: guards,
            keep: true,
        };
        stage.verify_link()?;
        ensure!(
            stage.handle.metadata()?.is_file(),
            "Ожидался обычный временный файл"
        );
        let file = stage.handle.try_clone()?;
        Ok((stage, file))
    }
    fn verify_link(&self) -> Result<()> {
        let mut info: BY_HANDLE_FILE_INFORMATION = Default::default();
        // SAFETY: The exclusive handle is held continuously since opening.
        if unsafe { GetFileInformationByHandle(self.handle.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(
            info.nNumberOfLinks == 1 && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Временный файл подменён"
        );
        Ok(())
    }
    pub fn commit(mut self, destination: &Path) -> Result<()> {
        ordinary(destination)?;
        ensure!(
            self.path.parent() == destination.parent(),
            "Каталог назначения изменился"
        );
        self.verify_link()?;
        // std::fs handles long paths internally. The raw Win32 move also
        // needs an extended path for both local volumes and UNC shares.
        // Canonicalize the guarded directory only, not a destination leaf.
        let dir = fs::canonicalize(self.path.parent().context("Не указан каталог")?)?;
        let to: Vec<u16> = dir
            .join(destination.file_name().context("Не указано имя файла")?)
            .as_os_str()
            .encode_wide()
            .collect();
        let bytes = std::mem::size_of_val(to.as_slice());
        let allocation = size_of::<FILE_RENAME_INFO>() + bytes;
        // FILE_RENAME_INFO ends in a variable-length WCHAR array. Use a typed
        // allocation for alignment, including space for a trailing NUL.
        let mut storage =
            vec![FILE_RENAME_INFO::default(); allocation.div_ceil(size_of::<FILE_RENAME_INFO>())];
        let raw = storage.as_mut_ptr();
        // SAFETY: raw and its flexible tail are inside one allocation. Both
        // stay live for this call. No path lookup of the source is performed.
        if unsafe {
            (*raw).Anonymous.ReplaceIfExists = true;
            (*raw).FileNameLength = bytes.try_into()?;
            std::ptr::copy_nonoverlapping(
                to.as_ptr(),
                std::ptr::addr_of_mut!((*raw).FileName).cast::<u16>(),
                to.len(),
            );
            SetFileInformationByHandle(
                self.handle.as_raw_handle(),
                FileRenameInfo,
                raw.cast(),
                allocation.try_into()?,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        self.keep = true;
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.keep {
            // A pending Tokio write can outlive its future. Mark the exact
            // open file for deletion on last close, even in that case.
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: the file handle, opened with DELETE, and info live through the call.
            unsafe {
                SetFileInformationByHandle(
                    self.handle.as_raw_handle(),
                    FileDispositionInfo,
                    std::ptr::from_ref(&info).cast(),
                    size_of_val(&info) as u32,
                );
            }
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
    fn compare_portable_roots_as_complete_paths() {
        for (a, b) in [
            (r"C:\Игра\Minecraft", r"\\?\c:\ИГРА\minecraft"),
            (r"\\share\dir\Minecraft", r"\\?\UNC\Share\Dir\MINECRAFT"),
        ] {
            assert!(same_root(Path::new(a), Path::new(b)));
        }
        assert!(!same_root(
            Path::new(r"D:\Minecraft"),
            Path::new(r"D:\Minecraft\Minecraft")
        ));
    }

    #[test]
    fn pin_only_the_portable_tree_and_release_after_use() -> Result<()> {
        let base = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("io-tree-{}", std::process::id()));
        let outer = base.join("Minecraft");
        let install = outer.join("Игра");
        let mc = install.join("MiNeCrAfT");
        let inner = mc.join("Minecraft");
        let file = inner.join("new.bin");
        fs::create_dir_all(&install)?;
        // This ancestor cannot be listed by another handle. A metadata-only
        // open is still permitted. No ACLs are modified.
        let external = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&outer)?;
        assert!(guard_directory(&outer).is_err());
        let root = install.join("Minecraft");
        let leases = parents_in(&root, &file, true)?;
        let moved = install.join("moved");
        assert!(fs::rename(&inner, &moved).is_err());
        assert!(fs::rename(&mc, &moved).is_err());
        drop(leases);
        fs::rename(&mc, &moved)?;
        fs::remove_dir(moved.join("Minecraft"))?;
        fs::remove_dir(moved)?;
        drop(external);
        fs::remove_dir(install)?;
        fs::remove_dir(outer)?;
        fs::remove_dir(base)?;
        Ok(())
    }
    #[test]
    fn publish_beyond_max_path() -> Result<()> {
        let dir = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("long-{}", std::process::id()));
        let sub = dir.join("Длинное имя ".repeat(12) + "1");
        let target = sub.join("Каталог ".repeat(12) + "2");
        let file = target.join("adapter-state.json");
        assert!(file.as_os_str().encode_wide().count() > 260);
        write_atomic(&file, b"first")?;
        write_atomic(&file, b"second")?;
        assert_eq!(fs::read(&file)?, b"second");
        fs::remove_file(file)?;
        for d in [target, sub, dir] {
            fs::remove_dir(d)?;
        }
        Ok(())
    }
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
        let path = tmp.path.clone();
        assert!(fs::rename(&path, dir.join("replacement")).is_err());
        drop(tmp);
        drop(file);
        assert!(!path.exists());
        let (tmp, file) = Stage::new(&p)?;
        drop(file);
        assert!(fs::rename(&tmp.path, dir.join("replacement")).is_err());
        drop(tmp);
        assert_eq!(fs::read(&p)?, b"before");
        write_atomic(&p, b"after")?;
        assert_eq!(fs::read(&p)?, b"after");
        fs::remove_file(p)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
