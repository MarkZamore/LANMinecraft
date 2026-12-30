//! Cleanup authority is a verified published source and its receipt, never
//! the directory name or the presence of a mods folder.
use super::*;
use std::{
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    sync::{LazyLock, Weak},
    time::Duration,
};
use tokio::sync::RwLock;

const OVERLAY: &str = ".portable-pack-launcher-state.json";
const OWNER: &str = ".pack-sync-plan-owner";
const SYNC: &[u8] = b"LANMinecraft.PackSync download plan v1\n";
const TRANSFER: &[u8] = b"LANMinecraft.PackTransfer stage v1\n";
const DAY: Duration = Duration::from_secs(86400);

// This process may briefly own the very file lock that Play is about to
// acquire. Only our background cleanup takes a writer. Two launches still
// compete for the real exclusive OS lock, with no retry on a sharing error.
fn priority(path: &Path) -> Arc<RwLock<()>> {
    type Gates = HashMap<PathBuf, Weak<RwLock<()>>>;
    static GATES: LazyLock<Mutex<Gates>> = LazyLock::new(Mutex::default);
    let mut gates = GATES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(gate) = gates.get(path).and_then(Weak::upgrade) {
        return gate;
    }
    gates.retain(|_, gate| gate.strong_count() != 0);
    let gate = Arc::new(RwLock::new(()));
    gates.insert(path.to_owned(), Arc::downgrade(&gate));
    gate
}

/// Background cleanup must acquire this before opening its exclusive file
/// and release it after that handle closes. Never queue behind the player.
pub fn try_maintenance(path: &Path) -> Result<impl Send + Sync + use<>> {
    priority(path)
        .try_write_owned()
        .context("Обслуживание отложено на время запуска игры")
}

/// Hold until the foreground operation has acquired its own file handle.
pub async fn launch_priority(path: &Path, cancel: &AtomicBool) -> Result<impl Send + Sync + use<>> {
    check(cancel)?;
    let gate = priority(path);
    if let Ok(guard) = gate.clone().try_read_owned() {
        return Ok(guard);
    }
    let ready = gate.read_owned();
    tokio::pin!(ready);
    loop {
        tokio::select! {
            guard = &mut ready => {
                check(cancel)?;
                return Ok(guard);
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => check(cancel)?,
        }
    }
}

/// Non-blocking exclusive pack lease used by background maintenance.
pub fn maintenance_lease(mc: &Path, name: &str) -> Result<impl Send + Sync + use<>> {
    folder(name)?;
    let library = Library::new(mc.parent().context("Нет корня Minecraft")?)?;
    ensure!(library.minecraft == mc);
    library.cleanup_lease(name)
}

#[tokio::test]
async fn play_priority_waits_for_own_cleanup_only_and_respects_cancellation() -> Result<()> {
    use tokio::time::timeout;
    let exe = std::env::current_exe()?;
    let stage = Stage::new(exe.parent().unwrap())?;
    let library = Library::new(&stage.0)?;
    let cancel = AtomicBool::new(false);
    let maintenance = maintenance_lease(&library.minecraft, "Сборка")?;
    let next = library.play_lease("сборка", &cancel);
    tokio::pin!(next);
    assert!(futures_util::poll!(&mut next).is_pending());
    let other = timeout(
        Duration::from_secs(2),
        library.play_lease("Вторая", &cancel),
    )
    .await??;
    drop(maintenance);
    let play = timeout(Duration::from_secs(2), next).await??;
    assert!(library.cleanup_lease("Сборка").is_err());
    assert!(
        timeout(
            Duration::from_secs(2),
            library.play_lease("Сборка", &cancel)
        )
        .await?
        .is_err()
    );
    drop((other, play));
    let _cleanup = library.cleanup_lease("Сборка")?;
    let aborted = library.play_lease("Сборка", &cancel);
    tokio::pin!(aborted);
    assert!(futures_util::poll!(&mut aborted).is_pending());
    cancel.store(true, Ordering::Release);
    assert!(timeout(Duration::from_secs(2), aborted).await?.is_err());
    Ok(())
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
    fn cleanup_lease(&self, name: &str) -> Result<impl Send + Sync + use<>> {
        let path = self.lease_path(name)?;
        let guard = try_maintenance(&path)?;
        // Fields drop in declaration order. Close the OS handle before waking Play.
        Ok((Lease::new(&path)?, guard))
    }

    pub(super) async fn play_lease(&self, name: &str, cancel: &AtomicBool) -> Result<Lease> {
        let path = self.lease_path(name)?;
        let _guard = launch_priority(&path, cancel).await?;
        Lease::new(&path)
    }

    pub fn maintain(&self, catalog: &Catalog, cancel: &AtomicBool) -> Result<Vec<String>> {
        self.maintain_with_progress(catalog, cancel, |_| {})
    }
    pub fn maintain_with_progress(
        &self,
        catalog: &Catalog,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u8),
    ) -> Result<Vec<String>> {
        let roots = ["Launcher", "Personal/Temp"];
        let total = catalog.packs.len() + roots.len();
        let mut done = 0;
        let mut advance = || {
            done += 1;
            progress((done * 100 / total) as u8);
        };
        let mut warnings = vec![];
        for entry in &catalog.packs {
            check(cancel)?;
            let path = &entry.relative_path;
            if let Err(err) = self.maintain_one(catalog, entry, cancel) {
                check(cancel)?;
                warnings.push(format!("{path}: {err:#}"));
            }
            advance();
        }
        for root in roots {
            check(cancel)?;
            if let Err(err) = abandoned(&self.dir(root)?, root == "Launcher", cancel) {
                warnings.push(format!("{root}: {err:#}"));
            }
            advance();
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
        let _lease = self.cleanup_lease(name)?;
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
        let Some((r, mut files)) = Receipt::read_indexed(&root)? else {
            return Ok(());
        };
        if r.revision.trim().is_empty() || !r.files.contains_key(DESCRIPTOR) {
            return Ok(());
        }
        Descriptor::from_dir(&root)?;
        let overlay = under(&root, OVERLAY)?;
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
                dirs.insert(&f[..i]);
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
                if ["resourcepacks", "texturepacks", "shaderpacks"]
                    .iter()
                    .any(|dir| part.eq_ignore_ascii_case(dir))
                {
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
                let key = rel.to_uppercase();
                let keep = files.contains(&key) || dirs.contains(key.as_str());
                // Windows returns the file type with the directory enumeration.
                // Only skip non-mutating work. A directory replacing an owned
                // file still needs traversal, even if its name is in the receipt.
                if keep && item.file_type().is_ok_and(|kind| kind.is_file()) {
                    continue;
                }
                let Ok(file) = under(&root, &rel) else {
                    continue;
                };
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
