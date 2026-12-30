use crate::{
    Cancelled, Notify, Progress,
    native::{Dir, Mutex, bytes_hash, discard, file_hash},
    packet::{self, Entry, Pin},
    transport::{download, notify},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
};

const PINS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/desktop.json"));

#[derive(Debug)]
pub(super) struct TransferFailure;

impl std::fmt::Display for TransferFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Не удалось загрузить компонент")
    }
}

pub(super) fn cancel_partial(root: &Path, stage: &str) -> Result<()> {
    let kind = match stage {
        "Загружаем оформление" => "assets",
        "Загружаем библиотеку Steam" => "steam-native",
        _ => return Ok(()),
    };
    let root = Dir::root(root)?;
    let id = bytes_hash(
        &root
            .path
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let pins: [Pin; 2] = serde_json::from_slice(PINS)?;
    let pin = pins
        .iter()
        .find(|p| p.kind == kind)
        .context("Не найден компонент")?;
    let mutex = Mutex::new(&format!(
        r"Local\LANMinecraft.Bootstrap.{id}.{kind}.{}",
        pin.sha256
    ))?;
    if let Some(_guard) = mutex.lock(0)? {
        root.child("Minecraft")?
            .launcher_directory()?
            .child("Bootstrap")?
            .child(kind)?
            .remove(&format!("{}.part", pin.sha256))?;
    }
    Ok(())
}

/// Keep this value alive while UI resources or the Steam SDK are in use.
/// Read guards prohibit mutation and deletion until the entire set is released.
#[derive(Debug)]
pub struct Prepared {
    pub assets: PathBuf,
    pub background: PathBuf,
    pub steam_dll: PathBuf,
    _guards: Guards,
}

#[derive(Default)]
struct Guards {
    directories: Vec<Arc<Dir>>,
    files: Vec<File>,
}
impl std::fmt::Debug for Guards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guards")
            .field("files", &self.files.len())
            .field("dirs", &self.directories.len())
            .finish()
    }
}

pub fn prepare(root: &Path, mut progress: impl FnMut(Progress) -> bool) -> Result<Prepared> {
    prepare_with(root, &mut progress, &mut download)
}

type Fetch<'a> = dyn FnMut(&str, &mut File, u64, &'static str, &mut Notify<'_>) -> Result<()> + 'a;

fn prepare_with(root: &Path, progress: &mut Notify<'_>, fetch: &mut Fetch<'_>) -> Result<Prepared> {
    let root = Dir::root(root)?;
    let bootstrap = root
        .child("Minecraft")?
        .launcher_directory()?
        .child("Bootstrap")?;
    let pins: [Pin; 2] = serde_json::from_slice(PINS)?;
    for pin in &pins {
        pin.validate()?
    }
    let root_bytes: Vec<_> = root
        .path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    let root_id = bytes_hash(&root_bytes);
    let mut guards = Guards::default();
    let mut paths = Vec::new();
    for pin in &pins {
        let mutex = Mutex::new(&format!(
            r"Local\LANMinecraft.Bootstrap.{root_id}.{}.{}",
            pin.kind, pin.sha256
        ))?;
        let _lock = loop {
            if let Some(guard) = mutex.lock(100)? {
                break guard;
            }
            notify(progress, "Ожидаем завершения другой подготовки", 0, 0)?;
        };
        let parent = bootstrap.child(&pin.kind)?;
        let marker = format!("LMDESK01\n{}\n{}\n", pin.kind, pin.sha256);
        guards.files.push(materialize(
            &parent,
            &format!("{}.lease", pin.sha256),
            marker.as_bytes(),
        )?);
        let dir = parent.child(&pin.sha256)?;
        let manifest = format!("{}.manifest", pin.sha256);
        if !reuse(pin, &parent, &manifest, &dir, &mut guards)? {
            let bytes = acquire(pin, &parent, progress, fetch)?;
            notify(progress, "Проверяем и подготавливаем файлы", 0, 0)?;
            let entries = packet::parse(pin, &bytes, true)?;
            let dirs = inventory(&dir, &entries)?;
            for entry in &entries {
                notify(progress, "Проверяем и подготавливаем файлы", 0, 0)?;
                let (parent, name) = location(&dirs, &entry.name)?;
                guards.files.push(materialize(
                    parent,
                    name,
                    &bytes[entry.offset..entry.offset + entry.size],
                )?);
            }
            guards.files.push(materialize(
                &parent,
                &manifest,
                &bytes[..pin.manifest_size_bytes],
            )?);
            guards.directories.extend(dirs.into_values());
        }
        paths.push(dir.path.join(&pin.entry_path));
    }
    let [background, steam_dll]: [PathBuf; 2] = paths
        .try_into()
        .map_err(|_| anyhow::anyhow!("Неполный набор компонентов"))?;
    Ok(Prepared {
        assets: background
            .parent()
            .context("Нет каталога оформления")?
            .to_owned(),
        background,
        steam_dll,
        _guards: guards,
    })
}

fn materialize(parent: &Dir, name: &str, bytes: &[u8]) -> Result<File> {
    let sha = bytes_hash(bytes);
    if let Some(file) = parent.read(name)?
        && file.metadata()?.len() == bytes.len() as u64
        && file_hash(&file)? == sha
    {
        return Ok(file);
    }
    parent.write_atomic(name, bytes)?;
    let file = parent.read(name)?.context("Не удалось открыть компонент")?;
    ensure!(file_hash(&file)? == sha, "Повреждение при записи {name}");
    Ok(file)
}

type Directories = BTreeMap<String, Arc<Dir>>;
fn inventory(root: &Arc<Dir>, entries: &[Entry]) -> Result<Directories> {
    let mut dirs = BTreeMap::from([(String::new(), root.clone())]);
    let mut allowed = BTreeSet::new();
    for entry in entries {
        let mut prefix = String::new();
        for component in entry.name.split('/') {
            let parent = &dirs[&prefix];
            let path = if prefix.is_empty() {
                component.to_owned()
            } else {
                format!("{prefix}/{component}")
            };
            allowed.insert(path.clone());
            if path != entry.name && !dirs.contains_key(&path) {
                let directory = parent.child(component)?;
                dirs.insert(path.clone(), directory);
            }
            prefix = path;
        }
    }
    for (prefix, dir) in &dirs {
        for item in std::fs::read_dir(&dir.path)? {
            let entry = item?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Недопустимое имя файла"))?;
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if allowed.contains(&path) {
                continue;
            }
            if name
                .strip_prefix(".lmhost-")
                .and_then(|s| s.strip_suffix(".tmp"))
                .is_some_and(|s| {
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
                })
            {
                dir.remove(&name)?;
            } else {
                anyhow::bail!("Посторонний файл в каталоге компонента {path}")
            }
        }
    }
    Ok(dirs)
}

fn location<'a, 'b>(dirs: &'a Directories, path: &'b str) -> Result<(&'a Dir, &'b str)> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    Ok((dirs.get(parent).context("Нет каталога")?.as_ref(), name))
}

fn reuse(pin: &Pin, parent: &Dir, name: &str, dir: &Arc<Dir>, guards: &mut Guards) -> Result<bool> {
    let Some(mut manifest) = parent.read(name)? else {
        return Ok(false);
    };
    if manifest.metadata()?.len() != pin.manifest_size_bytes as u64
        || file_hash(&manifest)? != pin.manifest_sha256
    {
        return Ok(false);
    }
    let mut bytes = Vec::with_capacity(pin.manifest_size_bytes);
    manifest.read_to_end(&mut bytes)?;
    let entries = packet::parse(pin, &bytes, false)?;
    let dirs = inventory(dir, &entries)?;
    let mut verified = vec![manifest];
    for entry in entries {
        let (folder, file) = location(&dirs, &entry.name)?;
        let Some(mut held) = folder.read(file)? else {
            return Ok(false);
        };
        if held.metadata()?.len() != entry.size as u64 {
            return Ok(false);
        }
        let mut sha = sha2::Sha256::default();
        std::io::copy(&mut held, &mut sha)?;
        use sha2::Digest;
        if sha.finalize()[..] != entry.hash {
            return Ok(false);
        }
        verified.push(held);
    }
    guards.files.extend(verified);
    guards.directories.extend(dirs.into_values());
    Ok(true)
}

fn acquire(
    pin: &Pin,
    parent: &Dir,
    progress: &mut Notify<'_>,
    fetch: &mut Fetch<'_>,
) -> Result<Vec<u8>> {
    let mut part = parent.partial(&format!("{}.part", pin.sha256))?;
    let stage = if pin.kind == "assets" {
        "Загружаем оформление"
    } else {
        "Загружаем библиотеку Steam"
    };
    let size = pin.size_bytes as u64;
    if part.metadata()?.len() == size && file_hash(&part)? != pin.sha256 {
        part.set_len(0)?
    }
    for route in [&pin.url, &pin.api_url] {
        match fetch(route, &mut part, size, stage, progress) {
            Err(err) if err.is::<Cancelled>() => {
                discard(&part)?;
                return Err(err);
            }
            Err(err) if route == &pin.api_url => return Err(err.context(TransferFailure)),
            Err(_) => continue,
            Ok(()) if part.metadata()?.len() == size && file_hash(&part)? == pin.sha256 => {
                let mut bytes = vec![0; pin.size_bytes];
                part.read_exact(&mut bytes)?;
                discard(&part)?;
                return Ok(bytes);
            }
            Ok(()) => part.set_len(0)?,
        }
    }
    Err(
        anyhow::anyhow!("Размер или контрольная сумма компонента не совпадает")
            .context(TransferFailure),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "self-update")]
    #[test]
    fn pinned_bootstrap_allows_launcher_checkpoints_only_outside_resources() -> Result<()> {
        use std::fs;
        let root = crate::playtime::fixture::Fixture::new();
        let launcher = Dir::root(&root.0)?
            .child("Minecraft")?
            .launcher_directory()?;
        let resources = launcher.child("Bootstrap")?;
        let path = launcher.path.join(".launcher-maintenance.utc");
        lm_io::write_atomic(&path, b"one")?;
        lm_io::write_atomic(&path, b"two")?;
        assert_eq!(fs::read(&path)?, b"two");
        fs::remove_file(path)?;
        assert!(fs::rename(&launcher.path, root.0.join("moved")).is_err());
        assert!(lm_io::write_atomic(&resources.path.join("unexpected"), b"x").is_err());
        Ok(())
    }

    #[test]
    fn production_pins_are_ordered_and_need_no_managed_runtime() -> Result<()> {
        let [assets, steam]: [Pin; 2] = serde_json::from_slice(PINS)?;
        for pin in [&assets, &steam] {
            pin.validate()?;
        }
        assert_eq!(assets.kind, "assets");
        assert_eq!(assets.entry_path, "Background.png");
        assert_eq!(steam.kind, "steam-native");
        assert_eq!(steam.entry_path, "steam_api64.dll");
        Ok(())
    }
}
