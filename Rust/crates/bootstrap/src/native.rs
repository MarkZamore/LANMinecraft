//! Windows handle-relative operations. Lock every directory before descending.
//! Payloads and checkpoints are always written to new, single-link files.
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    mem::{offset_of, size_of},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use windows_sys::{
    Wdk::{Foundation::OBJECT_ATTRIBUTES, Storage::FileSystem as nt},
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{IO::IO_STATUS_BLOCK, Threading::*},
    },
};

pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

pub(crate) fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn bytes_hash(input: &[u8]) -> String {
    format!("{:x}", Sha256::digest(input))
}

pub(crate) fn file_hash(mut file: &File) -> Result<String> {
    file.rewind()?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    file.rewind()?;
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn identity(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrow keeps the handle alive and info is writable.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    Ok(info)
}

fn ordinary(file: &File, directory: bool) -> Result<()> {
    let info = identity(file)?;
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) == directory
            && (directory || info.nNumberOfLinks == 1),
        "Недопустимая ссылка или тип файла"
    );
    Ok(())
}

fn final_path(file: &File) -> Result<PathBuf> {
    let mut path = vec![0u16; 32768];
    // SAFETY: the UTF-16 buffer is valid for the entire call.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            0,
        )
    };
    ensure!(
        len != 0 && (len as usize) < path.len(),
        "Не удалось проверить путь"
    );
    Ok(PathBuf::from(OsString::from_wide(&path[..len as usize])))
}

fn nt_status(status: NTSTATUS) -> io::Result<()> {
    if status < 0 {
        // SAFETY: stateless NTSTATUS conversion.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(())
}

pub(crate) struct Dir {
    pub path: PathBuf,
    pub file: File,
    sharing: u32,
    _parent: Option<Arc<Dir>>,
}

impl Dir {
    pub fn root(path: &Path) -> Result<Arc<Self>> {
        Self::open_root(path, FILE_SHARE_READ)
    }
    #[cfg(feature = "self-update")]
    pub fn replacement_root(path: &Path) -> Result<Arc<Self>> {
        // ReplaceFile opens both parent directories for adding entries.
        // Still deny delete/rename sharing and validate every opened leaf.
        Self::open_root(path, FILE_SHARE_READ | FILE_SHARE_WRITE)
    }
    fn open_root(path: &Path, sharing: u32) -> Result<Arc<Self>> {
        ensure!(
            path.is_absolute() && path.parent().is_some(),
            "Укажите папку приложения"
        );
        for parent in path.ancestors() {
            ensure!(!is_reparse(parent)?, "Перенаправленный путь приложения");
        }
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | SYNCHRONIZE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(sharing)
            .open(path)?;
        ordinary(&file, true)?;
        let path = final_path(&file)?;
        ensure!(path.parent().is_some(), "Корень диска не поддерживается");
        Ok(Arc::new(Self {
            path,
            file,
            sharing,
            _parent: None,
        }))
    }

    fn relative(
        &self,
        name: &str,
        access: u32,
        sharing: u32,
        mode: u32,
        directory: bool,
    ) -> Result<Option<File>> {
        let mut name16: Vec<_> = name.encode_utf16().collect();
        ensure!(
            !name.is_empty()
                && name != "."
                && name != ".."
                && !name.contains(['/', '\\', ':', '\0'])
                && !name.ends_with(['.', ' '])
                && name16.len() <= 255,
            "Недопустимое имя"
        );
        let len = (name16.len() * 2) as u16;
        let unicode = UNICODE_STRING {
            Length: len,
            MaximumLength: len,
            Buffer: name16.as_mut_ptr(),
        };
        let attr = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.file.as_raw_handle(),
            ObjectName: &unicode,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let mut result = null_mut();
        let mut io = IO_STATUS_BLOCK::default();
        let kind = if directory {
            nt::FILE_DIRECTORY_FILE
        } else {
            nt::FILE_NON_DIRECTORY_FILE
        };
        // SAFETY: name, its counted UTF-16 span and the locked parent live through this synchronous call.
        let status = unsafe {
            nt::NtCreateFile(
                &mut result,
                access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                &attr,
                &mut io,
                null(),
                FILE_ATTRIBUTE_NORMAL,
                sharing,
                mode,
                kind | nt::FILE_OPEN_REPARSE_POINT | nt::FILE_SYNCHRONOUS_IO_NONALERT,
                null(),
                0,
            )
        };
        if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
            return Ok(None);
        }
        nt_status(status).with_context(|| format!("Не удалось открыть {name}"))?;
        // SAFETY: NtCreateFile transferred ownership on success.
        let file = unsafe { File::from_raw_handle(result) };
        ordinary(&file, directory)?;
        Ok(Some(file))
    }

    pub fn child(self: &Arc<Self>, name: &str) -> Result<Arc<Self>> {
        self.directory(name, nt::FILE_OPEN_IF)?
            .context("Папка не создана")
    }

    pub fn directory(self: &Arc<Self>, name: &str, mode: u32) -> Result<Option<Arc<Self>>> {
        self.directory_with_sharing(name, mode, self.sharing)
    }

    // Atomic replacement of siblings of Bootstrap needs FILE_ADD_FILE on
    // Launcher. Keep denying delete/rename and retain strict child sharing.
    pub fn launcher_directory(self: &Arc<Self>) -> Result<Arc<Self>> {
        self.directory_with_sharing(
            "Launcher",
            nt::FILE_OPEN_IF,
            self.sharing | FILE_SHARE_WRITE,
        )?
        .context("Не создан каталог Launcher")
    }

    fn directory_with_sharing(
        self: &Arc<Self>,
        name: &str,
        mode: u32,
        sharing: u32,
    ) -> Result<Option<Arc<Self>>> {
        let Some(file) = self.relative(name, FILE_LIST_DIRECTORY, sharing, mode, true)? else {
            return Ok(None);
        };
        let path = final_path(&file)?;
        ensure!(
            path.parent() == Some(self.path.as_path()),
            "Папка вне каталога приложения"
        );
        Ok(Some(Arc::new(Self {
            path,
            file,
            sharing: self.sharing,
            _parent: Some(self.clone()),
        })))
    }

    pub fn read(&self, name: &str) -> Result<Option<File>> {
        self.relative(name, FILE_READ_DATA, FILE_SHARE_READ, nt::FILE_OPEN, false)
    }

    pub fn bytes(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        let Some(mut f) = self.relative(
            name,
            FILE_READ_DATA,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            nt::FILE_OPEN,
            false,
        )?
        else {
            return Ok(None);
        };
        let n = f.metadata()?.len();
        ensure!(n <= limit, "Слишком большой файл {name}");
        let mut bytes = vec![0; n as usize];
        f.read_exact(&mut bytes)?;
        Ok(Some(bytes))
    }

    pub fn create(&self, name: &str) -> Result<File> {
        self.relative(
            name,
            FILE_READ_DATA | FILE_WRITE_DATA | DELETE,
            0,
            nt::FILE_CREATE,
            false,
        )?
        .context("Не удалось создать файл")
    }

    pub fn partial(&self, name: &str) -> Result<File> {
        self.relative(
            name,
            FILE_READ_DATA | FILE_WRITE_DATA | DELETE,
            0,
            nt::FILE_OPEN_IF,
            false,
        )?
        .context("Не удалось открыть временный файл")
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        if let Some(f) = self.relative(name, DELETE, 0, nt::FILE_OPEN, false)? {
            discard(&f)?;
        }
        Ok(())
    }

    pub fn write_atomic(&self, name: &str, bytes: &[u8]) -> Result<()> {
        self.copy_atomic(name, bytes)
    }

    pub fn copy_atomic(&self, name: &str, mut source: impl Read) -> Result<()> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let tmp = format!(
            ".lmhost-{}-{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let mut f = self.create(&tmp)?;
        let result = (|| {
            io::copy(&mut source, &mut f)?;
            f.flush()?;
            f.sync_all()?;
            // Inspect the destination before replacing its directory entry. Never truncate a link.
            drop(self.read(name)?);
            rename_leaf(&f, name)
        })();
        if result.is_err() {
            let _ = discard(&f);
        }
        result
    }

    pub fn personal(self: &Arc<Self>) -> Result<Arc<Self>> {
        self.child("Minecraft")?.child("Personal")
    }
}

fn is_reparse(path: &Path) -> Result<bool> {
    use std::os::windows::fs::MetadataExt;
    Ok(std::fs::symlink_metadata(path)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

pub fn discard(file: &File) -> Result<()> {
    let value = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the OS only consumes the fixed-size disposition structure.
    check(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&value as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    })?;
    Ok(())
}

fn rename_leaf(file: &File, name: &str) -> Result<()> {
    let name: Vec<_> = name.encode_utf16().collect();
    let size = offset_of!(nt::FILE_RENAME_INFORMATION, FileName) + name.len() * 2;
    let mut buffer = vec![
        0_u64;
        size.max(size_of::<nt::FILE_RENAME_INFORMATION>())
            .div_ceil(8)
    ];
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: aligned backing storage holds the counted leaf name. Null RootDirectory
    // makes this a same-directory rename through the original file handle.
    unsafe {
        let rename = buffer.as_mut_ptr().cast::<nt::FILE_RENAME_INFORMATION>();
        (*rename).Anonymous.ReplaceIfExists = true;
        (*rename).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*rename).FileName).cast(),
            name.len(),
        );
        nt_status(nt::NtSetInformationFile(
            file.as_raw_handle(),
            &mut io,
            rename.cast(),
            size as u32,
            nt::FileRenameInformation,
        ))?;
    }
    Ok(())
}

pub(crate) struct Mutex(OwnedHandle);
pub(crate) struct Guard<'a>(&'a Mutex, std::marker::PhantomData<*mut ()>);
impl Mutex {
    pub fn new(name: &str) -> Result<Self> {
        // SAFETY: nul-terminated object name, default security descriptor.
        let raw = unsafe { CreateMutexW(null(), 0, wide(name).as_ptr()) };
        ensure!(!raw.is_null(), "{}", io::Error::last_os_error());
        // SAFETY: the new handle is owned exactly once.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }

    pub fn lock(&self, timeout: u32) -> Result<Option<Guard<'_>>> {
        // SAFETY: the mutex remains alive throughout the wait and the guard is !Send.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), timeout) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Guard(self, std::marker::PhantomData))),
            WAIT_TIMEOUT => Ok(None),
            _ => bail!(io::Error::last_os_error()),
        }
    }
}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        // SAFETY: this guard represents an acquired mutex on this thread.
        unsafe {
            ReleaseMutex(self.0.0.as_raw_handle());
        }
    }
}

pub fn process(pid: u32) -> Result<(OwnedHandle, u64)> {
    // SAFETY: read-only limited process access, no handle inheritance.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    ensure!(!raw.is_null(), "Процесс не найден");
    // SAFETY: OpenProcess returned one owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut born = FILETIME::default();
    // SAFETY: all four output structures are writable, handle is still owned.
    check(unsafe {
        GetProcessTimes(
            raw,
            &mut born,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
    })?;
    Ok((
        handle,
        ((born.dwHighDateTime as u64) << 32) | born.dwLowDateTime as u64,
    ))
}
