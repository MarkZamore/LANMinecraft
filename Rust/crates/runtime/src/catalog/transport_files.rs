//! Ownership rules for e4steam JARs in the prepared instance, never in Packs.
use super::*;
use sha2::{Digest, Sha256};
use std::{io, os::windows::io::AsRawHandle};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FileDispositionInfo,
    GetFileInformationByHandle, SetFileInformationByHandle,
};

const MAX_SIZE: u64 = 128 << 20;
pub(super) type History = BTreeSet<(String, u64, String)>;

fn token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
}

pub(super) fn validate_pin(row: &Value, historical: bool) -> Result<()> {
    let name = text(row, "fileName")?;
    let digest = text(row, "sha256")?;
    let source = text(row, "downloadUrl")?;
    let parts = source
        .strip_prefix("https://github.com/")
        .context("Неизвестный адрес e4steam")?
        .split('/')
        .collect::<Vec<_>>();
    ensure!(
        name.strip_prefix("e4steam-")
            .and_then(|s| s.strip_suffix(".jar"))
            .is_some_and(token)
            && row["sizeBytes"]
                .as_u64()
                .is_some_and(|n| (1..=MAX_SIZE).contains(&n))
            && digest.len() == 64
            && digest
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            && row
                .get("cacheFileId")
                .is_none_or(|id| id.as_i64().is_some_and(|n| n > 0))
            && parts.len() == 6
            && (parts[0] == "MarkZamore" || historical && parts[0] == "Kamilhik")
            && parts[1..4] == ["e4steam", "releases", "download"]
            && token(parts[4])
            && parts[4].len() <= 100
            && parts[4].as_bytes()[0].is_ascii_alphanumeric()
            && (historical || row["deliveryTag"] == parts[4])
            && parts[5] == name,
        "Недостоверное происхождение e4steam"
    );
    Ok(())
}

pub(super) fn history(steam: &Value) -> Result<History> {
    let mut pins = History::new();
    if let Some(values) = steam.get("history") {
        for row in values.as_array().context("Повреждена история e4steam")? {
            validate_pin(row, true)?;
            pins.insert((
                text(row, "fileName")?.to_ascii_lowercase(),
                row["sizeBytes"]
                    .as_u64()
                    .context("Неизвестный размер e4steam")?,
                text(row, "sha256")?.to_owned(),
            ));
            ensure!(pins.len() <= 1024, "Слишком длинная история e4steam");
        }
    }
    Ok(pins)
}

fn link_count(handle: &File) -> Result<u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: handle is borrowed for the call and info points to initialized, writable storage.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 && handle.metadata()?.is_file(),
        "Недопустимая ссылка в mods"
    );
    Ok(info.nNumberOfLinks)
}

/// Keep the exact verified object locked through publication. A path alone
/// could be rebound between a successful hash check and removal.
pub(super) struct Retired(File);

impl Retired {
    pub(super) fn open(path: &Path, name: &str, history: &History) -> Result<Self> {
        let mut handle = File::options()
            .access_mode(FILE_GENERIC_READ | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let size = handle.metadata()?.len();
        ensure!(
            size <= MAX_SIZE && link_count(&handle)? == 1,
            "Небезопасный файл {name}"
        );
        let mut hash = Sha256::new();
        io::copy(&mut handle, &mut hash)?;
        ensure!(
            history.contains(&(name.to_owned(), size, format!("{:x}", hash.finalize()))),
            "В папке mods есть несовместимый файл {name}"
        );
        Ok(Self(handle))
    }

    pub(super) fn remove(self) -> Result<()> {
        ensure!(
            link_count(&self.0)? == 1,
            "Изменена ссылка на старый файл Steam"
        );
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the exclusive handle has DELETE access and info lives through the call.
        if unsafe {
            SetFileInformationByHandle(
                self.0.as_raw_handle(),
                FileDispositionInfo,
                std::ptr::from_ref(&info).cast(),
                size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }
}

/// Synchronization normally owns this backup. Only preserve an unexpected
/// collision that is neither an original from Packs nor a known delivery.
pub(super) fn preserve(
    ctx: &Preparation<'_>,
    dest: &Path,
    name: &str,
    history: &History,
) -> Result<()> {
    if !dest.try_exists()? {
        return Ok(());
    }
    let handle = File::options()
        .read(true)
        .share_mode(1)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dest)?;
    let links = link_count(&handle)?;
    let data = read(dest, MAX_SIZE)?;
    let size = data.len() as u64;
    let hash = sha256(&data);
    let original = safe_join(&ctx.request.pack, &Path::new("mods").join(name))?;
    if matches(&original, Some(size), Some(&hash)) {
        // The instance may be a hard link to Packs. Atomic publication
        // replaces only the directory entry in Instances.
        return Ok(());
    }
    ensure!(links == 1, "Неизвестная жёсткая ссылка в mods");
    if history.contains(&(name.to_ascii_lowercase(), size, hash.clone())) {
        return Ok(());
    }
    let dir = safe_join(
        &ctx.request.minecraft,
        &Path::new("Personal/PackConflicts").join(ctx.request.name()?),
    )?;
    let rel = Path::new("mods-local").join(name);
    let now = chrono::Utc::now();
    let stamp = format!(
        "{}-{:07}",
        now.format("%Y%m%d-%H%M%S"),
        now.timestamp_subsec_nanos() / 100
    );
    let snapshot = safe_join(&dir, Path::new(&stamp))?;
    let _parents = lm_io::guard_parents(&snapshot)?;
    for item in fs::read_dir(&dir)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            let copy = safe_join(&item.path(), &rel)?;
            if matches(&copy, Some(size), Some(&hash)) && link_count(&File::open(copy)?)? == 1 {
                return Ok(());
            }
        }
    }
    fs::create_dir(&snapshot)?;
    let copy = safe_join(&snapshot, &rel)?;
    write_atomic(&copy, &data)?;
    ensure!(
        matches(&copy, Some(size), Some(&hash)),
        "Повреждена резервная копия {name}"
    );
    Ok(())
}
