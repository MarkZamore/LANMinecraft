//! The on-disk format is shared with 558. Never trust a digest solely on
//! mtime and length. Only reuse a personal file's digest when a live memo
//! independently ties those bytes to an unchanged NTFS file and update number.
use super::*;
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, GetFileInformationByHandle,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{FSCTL_READ_FILE_USN_DATA, READ_FILE_USN_DATA, USN_RECORD_V2},
    },
};

const CACHE: &str = "Personal/pack-hashes.json";
static GATE: Mutex<()> = Mutex::new(());
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
struct Revision {
    volume: u32,
    file: u64,
    usn: i64,
}
#[derive(Default)]
pub(super) struct Memo {
    name: String,
    known: HashMap<String, (Revision, Stamp)>,
}

fn revision(file: &File) -> Option<Revision> {
    let mut record = [0u64; 128];
    let mut bytes = 0u32;
    let request = READ_FILE_USN_DATA {
        MinMajorVersion: 2,
        MaxMajorVersion: 2,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: read-only queries of a file opened by this call. A local,
    // 8-byte aligned buffer can hold the V2 prefix and a 255-unit filename.
    let entry = unsafe {
        let handle = file.as_raw_handle();
        if GetFileInformationByHandle(handle, &mut info) == 0
            || DeviceIoControl(
                handle,
                FSCTL_READ_FILE_USN_DATA,
                (&raw const request).cast(),
                std::mem::size_of_val(&request) as u32,
                record.as_mut_ptr().cast(),
                std::mem::size_of_val(&record) as u32,
                &mut bytes,
                std::ptr::null_mut(),
            ) == 0
            || (bytes as usize) < std::mem::size_of::<USN_RECORD_V2>()
        {
            return None;
        }
        record.as_ptr().cast::<USN_RECORD_V2>().read()
    };
    let id = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    if entry.MajorVersion != 2
        || entry.Usn <= 0
        || entry.FileReferenceNumber != id
        || entry.RecordLength > bytes
    {
        return None;
    }
    Some(Revision {
        volume: info.dwVolumeSerialNumber,
        file: id,
        usn: entry.Usn,
    })
}
fn identity(
    path: &Path,
    key: &str,
    old: &Value,
    previous: Option<&Memo>,
    current: &mut Memo,
    cancel: &AtomicBool,
    buffer: &mut [u8],
) -> Result<Stamp> {
    let mut f = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .with_context(|| path.display().to_string())?;
    let m = f.metadata()?;
    ensure!(m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0);
    let ticks = m.last_write_time() + 504911232000000000;
    let rev = previous.and_then(|_| revision(&f));
    let digest = if let Some((last, stamp)) = previous.and_then(|p| p.known.get(key))
        && rev == Some(*last)
        && stamp.size_bytes == m.len()
        && stamp.last_write_utc_ticks == ticks
        && old["sizeBytes"] == m.len()
        && old["lastWriteUtcTicks"] == ticks
        && old["sha256"] == stamp.sha256
    {
        stamp.sha256.clone()
    } else {
        let mut hasher = Sha256::new();
        loop {
            check(cancel)?;
            let n = f.read(buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
        }
        format!("{:x}", hasher.finalize())
    };
    let stamp = Stamp {
        size_bytes: m.len(),
        sha256: digest,
        last_write_utc_ticks: ticks,
    };
    if let Some(id) = rev
        && current.known.len() < 32768
    {
        current.known.insert(key.to_owned(), (id, stamp.clone()));
    }
    Ok(stamp)
}

fn read_cache(path: &Path) -> Result<Value> {
    if ordinary(path)? {
        match load::<Value>(path, 64 << 20) {
            Ok(v) if v["schemaVersion"] == 2 && v["packs"].is_object() => return Ok(v),
            Err(e) if !e.is::<serde_json::Error>() => return Err(e),
            _ => {}
        }
    }
    Ok(json!({"schemaVersion":2,"packs":{}}))
}
fn store(path: &Path, data: &Value) -> Result<()> {
    fs::create_dir_all(path.parent().context("Нет каталога хешей")?)?;
    write_atomic(path, &serde_json::to_vec(data)?)
}

impl Library {
    pub(super) fn forget_hashes(&self, names: &[String]) -> Result<()> {
        let path = self.dir(CACHE)?;
        let _guard = GATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut cache = read_cache(&path)?;
        let entries = cache["packs"].as_object_mut().unwrap();
        let n = entries.len();
        entries.retain(|name, _| !contains(names, name));
        if entries.len() != n {
            store(&path, &cache)?;
        }
        let mut memo = self.hashes.lock().unwrap_or_else(|e| e.into_inner());
        if contains(names, &memo.name) {
            *memo = Memo::default();
        }
        Ok(())
    }
    pub(super) fn compatibility_hash(
        &self,
        path: &str,
        receipt: Option<&Receipt>,
        cancel: &AtomicBool,
    ) -> Result<String> {
        let root = self.pack(path)?;
        let pending = under(&root, PENDING)?;
        let cache_path = self.dir(CACHE)?;
        let _guard = GATE.lock().unwrap_or_else(|e| e.into_inner());
        check(cancel)?;
        ensure!(!pending.try_exists()?, "Обновление сборки не завершено.");
        let mut cache = read_cache(&cache_path)?;
        let folder_key = path.to_lowercase();
        let previous = &cache["packs"][&folder_key]["files"];
        let mut memo = self.hashes.lock().unwrap_or_else(|e| e.into_inner());
        let mut current = Memo {
            name: folder_key.clone(),
            ..Default::default()
        };
        let empty = Memo::default();
        let proofs = receipt.is_none().then_some(if memo.name == folder_key {
            &*memo
        } else {
            &empty
        });
        let files = match receipt {
            Some(r) => r
                .files
                .keys()
                .filter(|p| sync::include(p, true))
                .cloned()
                .collect(),
            None => walk(&root, |p| sync::include(p, false))?,
        };
        let mut lines = Vec::with_capacity(files.len());
        let mut buffer = vec![0; 128 * 1024];
        let mut entries = serde_json::Map::new();
        for file in files {
            check(cancel)?;
            let lower = file.to_lowercase();
            let key = sha(lower.as_bytes());
            let stamp = identity(
                &under(&root, &file)?,
                &key,
                &previous[&key],
                proofs,
                &mut current,
                cancel,
                &mut buffer,
            )?;
            lines.push(format!("{lower}|{}", stamp.sha256));
            ensure!(
                entries.insert(key, serde_json::to_value(&stamp)?).is_none(),
                "Неоднозначное имя файла {file}"
            );
        }
        lines.sort_by_cached_key(|s| s.to_uppercase().encode_utf16().collect::<Vec<_>>());
        let hash = sha(lines.join("\n").as_bytes());
        let row = json!({"hash":hash,"files":entries});
        check(cancel)?;
        ensure!(!pending.try_exists()?, "Началось обновление сборки.");
        if cache["packs"][&folder_key] != row {
            cache["packs"][folder_key] = row;
            store(&cache_path, &cache)?;
        }
        if receipt.is_none() {
            *memo = current
        }
        Ok(hash)
    }
}
