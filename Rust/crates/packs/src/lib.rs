//! Portable Java Edition packs. The catalogue is a directory of publishers.
//! Only a fresh, individually validated manifest or an intact installation
//! receipt authorizes files for a launch.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use lm_io::{Http, safe_join, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod ai;
mod catalog;
mod controls;
mod files;
mod hashes;
mod infer;
mod instance;
mod maintenance;
mod manifest;
mod metadata;
mod migration;
#[cfg(all(test, reference_qa))]
mod replay;
#[cfg(test)]
mod replies;
mod sync;
#[cfg(test)]
mod tests;
pub mod transfer;
pub use catalog::*;
pub use controls::{Preset, PresetRequest, PresetStatus};
use files::*;
pub use maintenance::{launch_priority, maintenance_lease, published_pack, try_maintenance};
pub use manifest::*;
pub use migration::RemovalPlan;

type EmbeddedSeed = fn(&str) -> Result<&'static [u8]>;

#[derive(Clone)]
pub struct Library {
    minecraft: PathBuf,
    assets: Option<PathBuf>,
    embedded: Option<EmbeddedSeed>,
    deferred: catalog::deferred::Cache,
    steam: Arc<Value>,
    previews: Arc<Mutex<HashMap<String, Option<Preset>>>>,
    hashes: Arc<Mutex<hashes::Memo>>,
    metadata: Arc<metadata::Cache>,
    startup: catalog::launch::Requests,
}

#[derive(Debug, Clone)]
pub struct PreparedPack {
    pub pack_dir: PathBuf,
    pub instance_dir: PathBuf,
    pub hash: String,
    pub revision: Option<String>,
    pub descriptor: Descriptor,
    pub warning: Option<String>,
    pub source: Option<Source>,
    ai: Option<ai::Plan>,
    _lease: Arc<Lease>,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub message: String,
    pub fraction: Option<f64>,
    pub downloaded: u64,
    pub total: u64,
}

pub type Reporter<'a> = &'a (dyn Fn(Progress) + Send + Sync);

impl Library {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = std::path::absolute(root.as_ref())?;
        let minecraft = under(&root, "Minecraft")?;
        Ok(Self {
            minecraft,
            assets: None,
            embedded: None,
            deferred: Default::default(),
            steam: Arc::new(Value::Null),
            previews: Default::default(),
            hashes: Default::default(),
            metadata: Default::default(),
            startup: Default::default(),
        })
    }
    pub fn with_assets(mut self, assets: impl AsRef<Path>) -> Self {
        self.assets = Some(assets.as_ref().to_owned());
        self
    }
    pub fn with_steam_catalog(mut self, steam: Value) -> Self {
        self.steam = Arc::new(steam);
        self
    }
    fn dir(&self, path: &str) -> Result<PathBuf> {
        under(&self.minecraft, path)
    }
    fn pack(&self, path: &str) -> Result<PathBuf> {
        folder(path)?;
        self.dir(&format!("Packs/{path}"))
    }
    fn instance(&self, path: &str) -> Result<PathBuf> {
        folder(path)?;
        self.dir(&format!("Personal/Instances/{path}"))
    }
    fn library(&self, name: &str) -> Result<PathBuf> {
        self.dir(&format!("Launcher/Library/{name}"))
    }
    fn lease_path(&self, name: &str) -> Result<PathBuf> {
        folder(name)?;
        self.dir(&format!(
            "Personal/Temp/pack-{}.lock",
            sha(name.to_uppercase().as_bytes())
        ))
    }
    fn lease(&self, name: &str) -> Result<Lease> {
        Lease::new(&self.lease_path(name)?)
    }
}
fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "Операция отменена.");
    Ok(())
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn fresh(url: &str) -> String {
    format!("{url}?cache={}", Uuid::new_v4().simple())
}
fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if fs::metadata(path).is_ok_and(|m| m.len() == bytes.len() as u64) && fs::read(path)? == bytes {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(path, &bytes)
}
fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let f = File::open(path).with_context(|| path.display().to_string())?;
    ensure!(
        f.metadata()?.len() <= limit,
        "Превышен размер {}",
        path.display()
    );
    let mut buf = Vec::new();
    f.take(limit + 1).read_to_end(&mut buf)?;
    ensure!(
        buf.len() as u64 <= limit,
        "Превышен размер {}",
        path.display()
    );
    Ok(buf)
}
fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(
        bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes),
    )?)
}
fn load<T: serde::de::DeserializeOwned>(path: &Path, limit: u64) -> Result<T> {
    parse(&read(path, limit)?).with_context(|| format!("Не удалось прочесть {}", path.display()))
}
fn eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_uppercase() == b.to_uppercase()
}
fn contains(names: &[String], name: &str) -> bool {
    names.iter().any(|n| eq(n, name))
}
