//! Each instance gets exactly one saves junction. World folders themselves are ordinary directories.
use super::*;
use std::{
    cmp::Ordering,
    fs::{File, OpenOptions},
};

pub fn canonical_build(name: &str) -> &str {
    let trimmed = name.trim().trim_matches(['\\', '/']);
    if trimmed.eq_ignore_ascii_case("TerraFirma Rebirth") {
        "TerraFirma Rebirth 2"
    } else {
        trimmed
    }
}
pub fn belongs(recorded: &str, selected: &str) -> bool {
    let a = canonical_build(recorded);
    let b = canonical_build(selected);
    a.is_empty() || b.is_empty() || a.to_lowercase() == b.to_lowercase()
}
pub fn for_build(minecraft: &Path, build: &str) -> io::Result<PathBuf> {
    let name = canonical_build(build);
    let root = minecraft.join("Worlds");
    guard(minecraft, &root)?;
    if name.is_empty() {
        return Ok(root);
    }
    if !valid_leaf(name) {
        return Err(invalid("Недопустимое имя сборки"));
    }
    checked_join(&root, name)
}
pub(crate) fn compare_names(a: &str, b: &str) -> Ordering {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{CompareStringEx, NORM_IGNORECASE};
        let left: Vec<_> = a.encode_utf16().collect();
        let right: Vec<_> = b.encode_utf16().collect();
        // SAFETY: valid UTF-16 slices with explicit lengths, system user locale.
        let order = unsafe {
            CompareStringEx(
                std::ptr::null(),
                NORM_IGNORECASE,
                left.as_ptr(),
                left.len() as i32,
                right.as_ptr(),
                right.len() as i32,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if order != 0 {
            return order.cmp(&2);
        }
    }
    a.to_lowercase().cmp(&b.to_lowercase())
}
pub(crate) fn world(path: &Path) -> io::Result<bool> {
    Ok(checked(path)?.is_some_and(|m| m.is_dir())
        && checked(&path.join("level.dat"))?.is_some_and(|m| m.is_file()))
}
fn candidate(path: &Path) -> bool {
    path.file_name().is_some_and(|n| {
        !n.to_string_lossy()
            .to_ascii_lowercase()
            .contains(".backup-")
    }) && fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !is_link(&m))
}
pub(crate) fn direct_worlds(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for p in children(dir)? {
        if candidate(&p) && world(&p)? {
            result.push(p)
        }
    }
    result.sort();
    Ok(result)
}
pub(crate) fn enumerate(minecraft: &Path) -> io::Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for p in children(&for_build(minecraft, "")?)? {
        if !candidate(&p) {
            continue;
        }
        if world(&p)? {
            result.push(p)
        } else {
            result.extend(direct_worlds(&p)?)
        }
    }
    result.sort();
    Ok(result)
}
/// UI discovery only. An unreadable entry may hide itself, never its siblings.
/// Mutations and transfers require the complete scan in enumerate().
pub(super) fn display_paths(minecraft: &Path) -> io::Result<Vec<PathBuf>> {
    fn visit(
        minecraft: &Path,
        dir: &Path,
        allow_builds: bool,
        paths: &mut Vec<PathBuf>,
    ) -> io::Result<()> {
        guard(minecraft, dir)?;
        if checked(dir)?.is_none() {
            return Ok(());
        }
        for entry in fs::read_dir(dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if filename(&path).is_err() || !candidate(&path) {
                continue;
            }
            match world(&path) {
                Ok(true) => paths.push(path),
                Ok(false) if allow_builds => {
                    // Never descend on error (including a linked level.dat).
                    let _ = visit(minecraft, &path, false, paths);
                }
                _ => {}
            }
        }
        Ok(())
    }

    let mut paths = Vec::new();
    visit(minecraft, &minecraft.join("Worlds"), true, &mut paths)?;
    paths.sort();
    Ok(paths)
}
fn migrate(minecraft: &Path) -> io::Result<()> {
    for p in direct_worlds(&for_build(minecraft, "")?)? {
        let Ok(Some(m)) = read_metadata(&p) else {
            continue;
        };
        if !valid_leaf(canonical_build(&m.build_relative_path)) {
            continue;
        }
        let dest = for_build(minecraft, &m.build_relative_path)?;
        if world(&dest)? {
            continue;
        }
        let Ok(lock) = lock_closed(&p) else { continue };
        fs::create_dir_all(&dest)?;
        let target = dest.join(filename(&p)?);
        if checked(&target)?.is_none() {
            drop(lock);
            rename_new(&p, &target)?
        }
    }
    Ok(())
}
fn prune_empty(path: &Path) -> io::Result<bool> {
    let Some(m) = checked(path)? else {
        return Ok(true);
    };
    if !m.is_dir() {
        return Ok(false);
    }
    let mut dirs = vec![path.to_owned()];
    let mut i = 0;
    while i < dirs.len() {
        for child in children(&dirs[i])? {
            let m = fs::symlink_metadata(&child)?;
            if !m.is_dir() || is_link(&m) {
                return Ok(false);
            }
            dirs.push(child);
        }
        i += 1;
    }
    for dir in dirs.iter().rev() {
        fs::remove_dir(dir)?
    }
    Ok(true)
}
pub fn adopt(destination: &Path, game_dir: &Path) -> io::Result<usize> {
    let saves = game_dir.join("saves");
    match fs::symlink_metadata(&saves) {
        Ok(m) if is_link(&m) || !m.is_dir() => return Ok(0),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
        _ => {}
    }
    checked(destination)?;
    fs::create_dir_all(destination)?;
    let mut moved = 0;
    for old in direct_worlds(&saves)? {
        let Ok(lock) = lock_closed(&old) else {
            continue;
        };
        let name = filename(&old)?;
        prune_empty(&destination.join(name))?;
        let mut target = None;
        for n in 0..=999 {
            let p = if n == 0 {
                destination.join(name)
            } else {
                destination.join(format!("{name} ({n})"))
            };
            if checked(&p)?.is_none() {
                target = Some(p);
                break;
            }
        }
        let target = target.ok_or_else(|| invalid("Нет свободного имени для переноса мира"))?;
        drop(lock);
        rename_new(&old, &target)?;
        moved += 1;
    }
    Ok(moved)
}
#[cfg(windows)]
pub fn create_junction(link: &Path, target: &Path) -> io::Result<()> {
    junction::create(target, link)
}
#[cfg(not(windows))]
pub fn create_junction(link: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

fn unlink(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        fs::remove_dir(path)
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(path)
    }
}
pub fn prepare(minecraft: &Path, game_dir: &Path, build: &str) -> io::Result<()> {
    if canonical_build(build).is_empty() {
        return Err(invalid("Не указана сборка для saves"));
    }
    guard(minecraft, game_dir)?;
    let destination = for_build(minecraft, build)?;
    fs::create_dir_all(&destination)?;
    migrate(minecraft)?;
    if world(&destination)? {
        return Err(invalid("Имя папки сборки занято миром"));
    }
    fs::create_dir_all(game_dir)?;
    let saves = game_dir.join("saves");
    if let Ok(m) = fs::symlink_metadata(&saves) {
        if is_link(&m) {
            if fs::canonicalize(&saves)
                .ok()
                .is_some_and(|dest| fs::canonicalize(&destination).is_ok_and(|d| d == dest))
            {
                return Ok(());
            }
            unlink(&saves)?;
        } else {
            adopt(&destination, game_dir)?;
            for p in children(&saves)? {
                let m = fs::symlink_metadata(&p)?;
                if m.is_dir() && is_link(&m) {
                    unlink(&p)?
                } else if m.is_dir() {
                    prune_empty(&p)?;
                }
            }
            if !prune_empty(&saves)? {
                // Respect a real saves directory containing unrelated personal
                // files. Minecraft can create saves there and adopt() collects
                // them after the game closes. Never start with a locked save.
                if saves.is_dir() && direct_worlds(&saves)?.is_empty() {
                    return Ok(());
                }
                return Err(invalid(
                    "В saves остались открытые миры. Закройте их в Minecraft.",
                ));
            }
        }
    }
    create_junction(&saves, &fs::canonicalize(destination)?)?;
    Ok(())
}
/// Drop historical empty shells only. Neither an unrelated file nor a
/// reparse point qualifies as an empty directory, even deep in the tree.
pub fn cleanup_placeholders(minecraft: &Path) -> io::Result<()> {
    for path in enumerate(minecraft)? {
        let Ok(_lock) = lock_closed(&path) else {
            continue;
        };
        for name in ["datapacks", "EnderStorage"] {
            let _ = prune_empty(&path.join(name));
        }
    }
    for build in children(&for_build(minecraft, "")?)? {
        if !candidate(&build) || world(&build)? {
            continue;
        }
        for path in children(&build)? {
            if candidate(&path) && !world(&path)? {
                let _ = prune_empty(&path);
            }
        }
    }
    Ok(())
}
#[derive(Clone, Debug, PartialEq)]
enum Filter {
    All,
    Selected(PathBuf),
    Build(String),
}
#[derive(Clone, Debug, PartialEq)]
pub struct RemovalPlan {
    root: PathBuf,
    filter: Filter,
    targets: Vec<PathBuf>,
}

/// Probe the whole world before removing its first file. Do not hold one
/// handle per region or keep ordinary files open on non-POSIX volumes.
#[cfg(windows)]
fn check_world_deletion(root: &Path, world: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    guard(root, world)?;
    let mut pending = vec![world.to_owned()];
    while let Some(path) = pending.pop() {
        // No data access. The existing session.lock lease denies reads and
        // writes while sharing DELETE, and must stay held during this check.
        let handle = OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let meta = handle.metadata()?;
        if is_link(&meta) {
            return Err(invalid("Обнаружена ссылка в папке мира"));
        }
        if meta.is_dir() {
            pending.extend(children(&path)?);
        }
    }
    Ok(())
}

/// On older filesystems an open session.lock can remain delete-pending
/// and prevent removal of its parent even when sharing DELETE.
#[cfg(windows)]
fn can_unlink_open_file(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Storage::FileSystem::GetVolumeInformationByHandleW,
        System::SystemServices::FILE_SUPPORTS_POSIX_UNLINK_RENAME,
    };

    let mut flags = 0;
    // SAFETY: the lease owns the live handle. Only flags has an output
    // buffer. No volume names or serial numbers are requested.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    };
    ok != 0 && flags & FILE_SUPPORTS_POSIX_UNLINK_RENAME != 0
}

impl RemovalPlan {
    pub fn new(minecraft: &Path, selected: Option<&Path>) -> io::Result<Self> {
        Self::collect(
            minecraft,
            selected.map_or(Filter::All, |p| Filter::Selected(p.to_owned())),
        )
    }
    pub fn for_build(minecraft: &Path, build: &str) -> io::Result<Self> {
        if canonical_build(build).is_empty() {
            return Err(invalid("Не указана сборка"));
        }
        Self::collect(minecraft, Filter::Build(build.to_owned()))
    }
    fn collect(root: &Path, filter: Filter) -> io::Result<Self> {
        let mut targets = Vec::new();
        for path in enumerate(root)? {
            let keep = match &filter {
                Filter::All => true,
                Filter::Selected(p) => *p == path,
                Filter::Build(b) => {
                    let in_build = path.parent() == Some(for_build(root, b)?.as_path());
                    let flat = path.parent() == Some(root.join("Worlds").as_path());
                    if !in_build && !flat {
                        continue;
                    }
                    match read_metadata(&path) {
                        Ok(Some(m)) if !m.build_relative_path.trim().is_empty() => {
                            belongs(&m.build_relative_path, b)
                        }
                        Ok(_) => in_build,
                        Err(_) => false,
                    }
                }
            };
            if keep {
                targets.push(path)
            }
        }
        Ok(Self {
            root: root.to_owned(),
            filter,
            targets,
        })
    }
    pub fn targets(&self) -> &[PathBuf] {
        &self.targets
    }
    pub fn remove(&self) -> io::Result<Vec<PathBuf>> {
        let path = checked_join(&self.root, "Launcher/.shared-runtime.lock")?;
        fs::create_dir_all(self.root.join("Launcher"))?;
        let mut options = OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        let lease = options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        lease.try_lock().map_err(io::Error::from)?;
        self.remove_under_lease()
    }
    /// Used by pack removal that already holds the shared runtime lease.
    pub fn remove_under_lease(&self) -> io::Result<Vec<PathBuf>> {
        if *self != Self::collect(&self.root, self.filter.clone())? {
            return Err(invalid("Список миров изменился"));
        }
        let locks: Vec<Option<File>> = self
            .targets
            .iter()
            .map(|p| lock_closed(p))
            .collect::<io::Result<_>>()?;
        let mut kept = Vec::new();
        let root = self.root.join("Worlds");
        for (p, lock) in self.targets.iter().zip(locks) {
            #[cfg(windows)]
            if check_world_deletion(&root, p).is_err() {
                kept.push(p.clone());
                continue;
            }
            #[cfg(windows)]
            let lock = lock.filter(can_unlink_open_file);
            if remove_tree(&root, p).is_err() {
                kept.push(p.clone());
                continue;
            }
            drop(lock);
            if let Some(parent) = p.parent()
                && parent != root
            {
                let _ = fs::remove_dir(parent);
            }
        }
        Ok(kept)
    }
}
