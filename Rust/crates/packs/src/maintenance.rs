//! Cleanup authority is a verified published source and its receipt, never
//! the directory name or the presence of a mods folder.
use super::*;
use std::{
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    time::Duration,
};

const OVERLAY: &str = ".portable-pack-launcher-state.json";
const OWNER: &str = ".pack-sync-plan-owner";
const SYNC: &[u8] = b"LANMinecraft.PackSync download plan v1\n";
const TRANSFER: &[u8] = b"LANMinecraft.PackTransfer stage v1\n";
const DAY: Duration = Duration::from_secs(86400);

/// Non-blocking exclusive pack lease used by background maintenance.
pub fn maintenance_lease(mc: &Path, name: &str) -> Result<impl Send + Sync + use<>> {
    folder(name)?;
    let library = Library::new(mc.parent().context("Нет корня Minecraft")?)?;
    ensure!(library.minecraft == mc);
    library.lease(name)
}

/// A registered publisher and an intact inventory are both required. Call
/// while holding the pack lease, and recheck before any long-running cleanup.
pub fn published_pack(mc: &Path, catalog: &Catalog, name: &str) -> Result<bool> {
    folder(name)?;
    let library = Library::new(mc.parent().context("Нет корня Minecraft")?)?;
    ensure!(library.minecraft == mc);
    let Some(entry) = catalog.find(name) else {
        return Ok(false);
    };
    let root = library.pack(name)?;
    if !root.is_dir() || under(&root, PENDING)?.exists() || !under(&root, MARKER)?.is_file() {
        return Ok(false);
    }
    let Some(source) = library.source(catalog, name)? else {
        return Ok(false);
    };
    if !eq(&source.key(), &entry.source.key()) {
        return Ok(false);
    }
    let Some(receipt) = Receipt::read(&root)? else {
        return Ok(false);
    };
    Ok(!receipt.revision.trim().is_empty()
        && receipt.files.contains_key(DESCRIPTOR)
        && Descriptor::from_dir(&root).is_ok())
}

fn older(path: &Path, age: Duration) -> bool {
    path.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|d| d >= age)
}

pub(super) struct DownloadStage {
    _owner: File,
    pub stage: Stage,
}
impl DownloadStage {
    pub fn new(library: &Library) -> Result<Self> {
        let stage = Stage::new(&library.dir("Personal/Temp")?)?;
        let mut owner = File::options()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(under(&stage.0, OWNER)?)?;
        owner.write_all(SYNC)?;
        owner.sync_all()?;
        Ok(Self {
            _owner: owner,
            stage,
        })
    }
}
fn abandoned(root: &Path, launcher: bool, cancel: &AtomicBool) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    for item in fs::read_dir(root)? {
        check(cancel)?;
        let item = item?;
        let n = item.file_name();
        let Some(suffix) = n
            .to_str()
            .and_then(|s| s.strip_prefix(".pack-sync-stage-plan-"))
        else {
            continue;
        };
        let path = item.path();
        if suffix.len() != 32
            || Uuid::parse_str(suffix).is_err()
            || !item.file_type()?.is_dir()
            || !ordinary(&path)?
            || !older(&path, DAY)
        {
            continue;
        }
        let marker = under(&path, OWNER)?;
        let Ok(mut f) = File::options().read(true).share_mode(4).open(&marker) else {
            continue;
        };
        if f.metadata()?.len() > 128 {
            continue;
        }
        let mut bytes = vec![];
        f.read_to_end(&mut bytes)?;
        if bytes != SYNC && (!launcher || bytes != TRANSFER) {
            continue;
        }
        for entry in fs::read_dir(&path)? {
            check(cancel)?;
            let entry = entry?.path();
            if entry != marker {
                remove_plain_tree(&path, &entry)?;
            }
        }
        fs::remove_file(marker)?;
        drop(f);
        fs::remove_dir(path)?;
    }
    Ok(())
}

fn fingerprint(path: &Path) -> Result<Value> {
    let meta = path.metadata()?;
    Ok(
        json!({"creationTimeTicks":meta.creation_time()+504911232000000000u64,
        "writeTimeTicks":meta.last_write_time()+504911232000000000u64,"length":meta.len()}),
    )
}

// Only recognize 558's conflict directory names. A user's own named copies
// must never count against the five automatic backups.
fn prune_conflicts(base: &Path, checkpoint: impl Fn() -> Result<()>) -> Result<()> {
    if !base.is_dir() {
        return Ok(());
    }
    let mut snapshots = Vec::new();
    for item in fs::read_dir(base)? {
        let item = item?;
        let name = item.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.len() == 23
            && s.bytes().enumerate().all(|(i, b)| {
                if i == 8 || i == 15 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
            && item.file_type()?.is_dir()
            && ordinary(&item.path())?
        {
            snapshots.push(item.path());
        }
    }
    snapshots.sort_unstable();
    for old in snapshots.into_iter().rev().skip(5) {
        checkpoint()?;
        remove_plain_tree(base, &old)?;
    }
    Ok(())
}
impl Library {
    pub fn maintain(&self, catalog: &Catalog, cancel: &AtomicBool) -> Result<Vec<String>> {
        let mut warnings = vec![];
        for entry in &catalog.packs {
            check(cancel)?;
            let path = &entry.relative_path;
            if let Err(err) = self.maintain_one(catalog, entry, cancel) {
                check(cancel)?;
                warnings.push(format!("{path}: {err:#}"));
            }
        }
        for root in ["Launcher", "Personal/Temp"] {
            check(cancel)?;
            if let Err(err) = abandoned(&self.dir(root)?, root == "Launcher", cancel) {
                warnings.push(err.to_string());
            }
        }
        check(cancel)?;
        Ok(warnings)
    }
    fn maintain_one(
        &self,
        catalog: &Catalog,
        entry: &CatalogEntry,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let name = &entry.relative_path;
        let root = self.pack(name)?;
        if !root.is_dir() || under(&root, PENDING)?.exists() || !under(&root, MARKER)?.is_file() {
            return Ok(());
        }
        let _lease = self.lease(name)?;
        self.stopped(name)?;
        let marker = under(&root, MARKER)?;
        let receipt_file = under(&root, RECEIPT)?;
        if !receipt_file.is_file() || !under(&root, DESCRIPTOR)?.is_file() {
            return Ok(());
        }
        // Keep the source and receipt read-only until the last mutation.
        let _marker = File::options().share_mode(1).read(true).open(&marker)?;
        let _state = File::options()
            .share_mode(1)
            .read(true)
            .open(&receipt_file)?;
        if marker.metadata()?.len() > 4096 || receipt_file.metadata()?.len() > 32 << 20 {
            return Ok(());
        }
        let Some(source) = self.source(catalog, name)? else {
            return Ok(());
        };
        if !eq(&source.key(), &entry.source.key()) {
            return Ok(());
        }
        let Some(r) = Receipt::read(&root)? else {
            return Ok(());
        };
        if r.revision.trim().is_empty() || !r.files.contains_key(DESCRIPTOR) {
            return Ok(());
        }
        Descriptor::from_dir(&root)?;
        let overlay = under(&root, OVERLAY)?;
        let mut files: HashSet<_> = r.files.keys().map(|s| s.to_uppercase()).collect();
        let mut launcher = r.has_complete_launcher_paths;
        let overlay_exists = overlay.exists();
        let _overlay = if overlay_exists {
            let guard = File::options().share_mode(1).read(true).open(&overlay)?;
            launcher = false;
            if let Ok(data) = load::<Value>(&overlay, LIMIT)
                && data["schemaVersion"] == 1
                && serde_json::from_value::<Source>(data["source"].clone())
                    .is_ok_and(|s| eq(&s.key(), &source.key()))
                && let Some(assets) = data["files"].as_array()
            {
                if data["syncState"] == fingerprint(&receipt_file)? {
                    let mut added = HashSet::new();
                    for v in assets {
                        let path = v.as_str().context("Не удалось прочитать список файлов")?;
                        payload(path)?;
                        ensure!(path.starts_with("launcher/") && added.insert(path.to_uppercase()));
                    }
                    files.extend(added);
                    launcher = true;
                } else {
                    launcher = r.has_complete_launcher_paths;
                }
            }
            Some(guard)
        } else {
            None
        };
        let mut dirs = HashSet::new();
        for f in &files {
            for (i, _) in f.match_indices('/') {
                dirs.insert(f[..i].to_owned());
            }
        }
        let mut stack = vec![String::new()];
        let mut empty = vec![];
        let pending = under(&root, PENDING)?;
        let checkpoint = || -> Result<()> {
            check(cancel)?;
            ensure!(
                !pending.try_exists()? && overlay.try_exists()? == overlay_exists,
                "Началось обновление сборки."
            );
            self.stopped(name)
        };
        while let Some(prefix) = stack.pop() {
            let dir = if prefix.is_empty() {
                root.clone()
            } else {
                under(&root, &prefix)?
            };
            for item in fs::read_dir(dir)? {
                check(cancel)?;
                let item = item?;
                let part = item.file_name().to_string_lossy().into_owned();
                if matches!(
                    part.to_ascii_lowercase().as_str(),
                    "resourcepacks" | "texturepacks" | "shaderpacks"
                ) {
                    continue;
                }
                if prefix.is_empty()
                    && (instance::private(&part)
                        || eq(&part, DESCRIPTOR)
                        || !launcher && eq(&part, "launcher"))
                {
                    continue;
                }
                let rel = if prefix.is_empty() {
                    part
                } else {
                    format!("{prefix}/{part}")
                };
                let Ok(file) = under(&root, &rel) else {
                    continue;
                };
                let key = rel.to_uppercase();
                let keep = dirs.contains(&key) || files.contains(&key);
                if file.is_dir() {
                    if !keep && !eq(&rel, "mods") {
                        empty.push(rel.clone());
                    }
                    stack.push(rel);
                } else if !keep {
                    checkpoint()?;
                    fs::remove_file(under(&root, &rel)?)?;
                }
            }
        }
        for rel in empty.iter().rev() {
            checkpoint()?;
            let _ = fs::remove_dir(under(&root, rel)?);
        }
        checkpoint()?;
        abandoned(&root, false, cancel)?;
        self.migrate_archives(name, &r, cancel)?;
        checkpoint()?;
        prune_conflicts(
            &self.dir(&format!("Personal/PackConflicts/{name}"))?,
            checkpoint,
        )?;
        Ok(())
    }
}
