use crate::{storage::*, *};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Write},
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

type Tick<'a> = dyn FnMut(u64, u64) -> io::Result<()> + 'a;
const BUFFER: usize = 1024 * 1024;
#[derive(Default, PartialEq)]
pub(super) struct Tree {
    files: Vec<(String, u64, SystemTime)>,
    empty_dirs: Vec<String>,
    length: u64,
}
fn add(left: u64, right: u64) -> io::Result<u64> {
    left.checked_add(right)
        .filter(|&v| v <= i64::MAX as u64)
        .ok_or_else(|| invalid("Неверный размер архива мира"))
}
pub(super) fn enough_space(folder: &Path, archive_size: u64, extracted: u64) -> io::Result<()> {
    let need = add(
        archive_size,
        if extracted == 0 {
            archive_size
        } else {
            extracted
        },
    )?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let path = fs::canonicalize(folder)?
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        let mut available = 0u64;
        // SAFETY: valid, NUL-terminated directory and writable u64 counter.
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if available < need {
            return Err(invalid(format!(
                "Для передачи мира требуется {} МБ, доступно {} МБ",
                (need >> 20) + 1,
                available >> 20
            )));
        }
    }
    #[cfg(not(windows))]
    let _ = (folder, need);
    Ok(())
}
fn enumerate(root: &Path, snapshot: bool, tick: &mut Tick<'_>) -> io::Result<Tree> {
    let mut tree = Tree::default();
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((p, prefix)) = pending.pop() {
        let paths = children(&p)?;
        if paths.is_empty() && !prefix.is_empty() {
            tree.empty_dirs.push(prefix.clone());
        }
        for path in paths {
            tick(0, 0)?;
            let name = filename(&path)?;
            if snapshot && name.eq_ignore_ascii_case("session.lock") {
                continue;
            }
            let key = format!("{prefix}{name}");
            let m = checked(&path)?.ok_or_else(|| invalid("Состав мира изменился"))?;
            if m.is_dir() {
                pending.push((path, format!("{key}/")))
            } else if m.is_file() {
                tree.length = add(tree.length, m.len())?;
                tree.files.push((key, m.len(), m.modified()?))
            } else {
                return Err(invalid("Необычный файл мира"));
            }
        }
    }
    // String.CompareOrdinal in 558 compares UTF-16 code units.
    tree.files
        .sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    tree.empty_dirs.sort();
    Ok(tree)
}
impl Tree {
    pub fn ensure_current(&self, root: &Path, tick: &mut Tick<'_>) -> io::Result<()> {
        if &enumerate(root, true, tick)? != self {
            return Err(invalid(
                "Состав или время записи мира изменились. Передача остановлена.",
            ));
        }
        Ok(())
    }
}
pub(super) fn snapshot(root: &Path, dest: &Path, tick: &mut Tick<'_>) -> io::Result<Tree> {
    let tree = enumerate(root, true, tick)?;
    fs::create_dir(dest)?;
    enough_space(dest, tree.length, 0)?;
    for rel in &tree.empty_dirs {
        fs::create_dir_all(checked_join(dest, rel.trim_end_matches('/'))?)?
    }
    let mut done = 0;
    let mut buf = vec![0; BUFFER];
    for (rel, size, modified) in &tree.files {
        let size = *size;
        let mut input = File::open(checked_join(root, rel)?)?;
        let output_path = checked_join(dest, rel)?;
        fs::create_dir_all(
            output_path
                .parent()
                .ok_or_else(|| invalid("Путь копии мира"))?,
        )?;
        let mut output = File::create_new(&output_path)?;
        let mut left = size;
        while left > 0 {
            let n = (left as usize).min(BUFFER);
            input.read_exact(&mut buf[..n])?;
            output.write_all(&buf[..n])?;
            left -= n as u64;
            done += n as u64;
            tick(done, tree.length)?;
        }
        let m = input.metadata()?;
        if m.len() != size || m.modified()? != *modified {
            return Err(invalid("Во время передачи мир изменился"));
        }
        output.set_modified(m.modified()?)?;
    }
    Ok(tree)
}
fn options(path: &str, size: u64, mtime: SystemTime) -> SimpleFileOptions {
    let ext = path
        .rsplit_once('.')
        .map(|v| v.1.to_ascii_lowercase())
        .unwrap_or_default();
    let compressed = matches!(
        ext.as_str(),
        "mca"
            | "mcc"
            | "dat"
            | "dat_old"
            | "nbt"
            | "schem"
            | "png"
            | "jpg"
            | "jpeg"
            | "zip"
            | "jar"
            | "gz"
            | "ogg"
    );
    let mut opts = SimpleFileOptions::default().large_file(size >= u32::MAX as u64);
    opts = if compressed {
        opts.compression_method(CompressionMethod::Stored)
    } else {
        opts.compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1))
    };
    let d = time::OffsetDateTime::from(mtime);
    if let Ok(t) = zip::DateTime::from_date_and_time(
        d.year() as u16,
        d.month().into(),
        d.day(),
        d.hour(),
        d.minute(),
        d.second(),
    ) {
        opts = opts.last_modified_time(t)
    }
    opts
}
pub(super) fn hash_tree(
    root: &Path,
    archive: Option<&Path>,
    tick: &mut Tick<'_>,
) -> io::Result<String> {
    let tree = enumerate(root, false, tick)?;
    let mut zip = archive
        .map(File::create_new)
        .transpose()?
        .map(ZipWriter::new);
    if let Some(z) = zip.as_mut() {
        for rel in tree.empty_dirs {
            z.add_directory(rel, SimpleFileOptions::default())?;
        }
    }
    let mut digest = Sha256::new();
    let mut buf = vec![0; BUFFER];
    let mut done = 0;
    for (rel, size, mtime) in tree.files {
        let mut f = File::open(checked_join(root, &rel)?)?;
        digest.update((rel.len() as u64).to_be_bytes());
        digest.update(rel.as_bytes());
        digest.update(size.to_be_bytes());
        if let Some(z) = zip.as_mut() {
            z.start_file(&rel, options(&rel, size, mtime))?
        }
        let mut left = size;
        while left > 0 {
            let n = BUFFER.min(left as usize);
            f.read_exact(&mut buf[..n])?;
            digest.update(&buf[..n]);
            if let Some(z) = zip.as_mut() {
                z.write_all(&buf[..n])?
            }
            left -= n as u64;
            done += n as u64;
            tick(done, tree.length)?;
        }
        if f.metadata()?.len() != size {
            return Err(invalid("Состав мира изменился"));
        }
    }
    if let Some(z) = zip {
        z.finish()?.sync_all()?
    }
    Ok(format!("{:x}", digest.finalize()))
}
fn reject() -> io::Error {
    invalid("Некорректное содержимое архива мира")
}
pub(super) fn extract(path: &Path, dest: &Path, tick: &mut Tick<'_>) -> io::Result<()> {
    let input = File::open(path)?;
    let mut archive = ZipArchive::new(input)?;
    let mut total = 0;
    let mut seen = HashSet::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        tick(0, 0)?;
        let name = entry.name()?;
        let rel = name.strip_suffix('/').unwrap_or(&name);
        if entry.is_symlink()
            || entry.encrypted()
            || !rel.split('/').all(valid_leaf)
            || !seen.insert(rel.to_lowercase())
            || (entry.is_dir() && entry.size() != 0)
            || entry.name_raw().contains(&0)
        {
            return Err(reject());
        }
        total = add(total, entry.size())?;
    }
    // The archive already consumes space. Budget only the additional files.
    enough_space(path.parent().ok_or_else(reject)?, 0, total)?;
    fs::create_dir(dest)?;
    let mut buf = vec![0; BUFFER];
    let mut done = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let p = checked_join(dest, entry.name()?.trim_end_matches('/'))?;
        if entry.is_dir() {
            fs::create_dir_all(p)?;
            continue;
        }
        fs::create_dir_all(p.parent().ok_or_else(reject)?)?;
        let mut f = File::create_new(&p)?;
        let mut left = entry.size();
        while left > 0 {
            let n = BUFFER.min(left as usize);
            entry.read_exact(&mut buf[..n])?;
            f.write_all(&buf[..n])?;
            done += n as u64;
            left -= n as u64;
            tick(done, total)?;
        }
        if entry.read(&mut buf[..1])? != 0 {
            return Err(reject());
        }
        if let Some(d) = entry.last_modified()
            && let Ok(month) = time::Month::try_from(d.month())
            && let Ok(date) = time::Date::from_calendar_date(d.year() as i32, month, d.day())
            && let Ok(t) = date.with_hms(d.hour(), d.minute(), d.second())
        {
            f.set_modified(t.assume_utc().into())?
        }
        f.sync_all()?;
    }
    if !saves::world(dest)? {
        return Err(invalid("В архиве нет level.dat"));
    }
    Ok(())
}
