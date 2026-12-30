//! Per-player, revisioned WaypointStoreService format.
use crate::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

const STORE: &str = ".minecraft-portable-waypoints";
const MAX: u64 = 8 << 20;
pub const FTB: &str = "ftb-chunks";
pub const XAERO: &str = "xaero-minimap";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Snapshot {
    pub provider_id: String,
    pub format_version: String,
    pub mod_version: String,
    pub world_context_id: String,
    pub files: Vec<SnapshotFile>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotFile {
    pub relative_path: String,
    #[serde(with = "inline")]
    pub content: Vec<u8>,
}
mod inline {
    use super::*;
    pub fn serialize<S: serde::Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD.decode(s).map_err(serde::de::Error::custom)
    }
}
impl Snapshot {
    pub fn digest(&self) -> String {
        fn append(d: &mut Sha256, b: &[u8]) {
            d.update((b.len() as u64).to_be_bytes());
            d.update(b)
        }
        let mut d = Sha256::new();
        for s in [
            &self.provider_id,
            &self.format_version,
            &self.world_context_id,
        ] {
            append(&mut d, s.as_bytes())
        }
        let mut files = self.files.iter().collect::<Vec<_>>();
        files.sort_by(|a, b| {
            a.relative_path
                .encode_utf16()
                .cmp(b.relative_path.encode_utf16())
        });
        for f in files {
            append(&mut d, f.relative_path.as_bytes());
            append(&mut d, &f.content)
        }
        format!("{:x}", d.finalize())
    }
    pub fn validate(&self) -> io::Result<()> {
        let bad = || invalid("Неизвестный или повреждённый формат точек карты");
        if self.files.len() > 512
            || self
                .files
                .iter()
                .map(|f| f.content.len() as u64)
                .sum::<u64>()
                > MAX
        {
            return Err(bad());
        }
        if (self.provider_id == FTB
            && (self.format_version != "ftb-waypoints-json-1"
                || Uuid::parse_str(&self.world_context_id).is_err()))
            || (self.provider_id == XAERO
                && (self.format_version != "xaero-waypoints-text-1"
                    || self.world_context_id.parse::<i32>().is_err()))
        {
            return Err(bad());
        }
        let mut paths = HashSet::new();
        for file in &self.files {
            if !file.relative_path.split('/').all(valid_leaf)
                || !paths.insert(file.relative_path.to_lowercase())
            {
                return Err(bad());
            }
            let name = filename(Path::new(&file.relative_path))?.to_ascii_lowercase();
            if self.provider_id == FTB {
                let v: serde_json::Value = serde_json::from_slice(&file.content)?;
                if name != "waypoints.json" || !v.get("waypoints").is_some_and(|v| v.is_array()) {
                    return Err(bad());
                }
            } else if self.provider_id == XAERO {
                if !name.ends_with(".txt")
                    || !(name == "waypoints.txt" || name.starts_with("waypoints_"))
                {
                    return Err(bad());
                }
                for line in std::str::from_utf8(&file.content)
                    .map_err(|_| bad())?
                    .split(['\n', '\r'])
                {
                    let s = line.trim().to_ascii_lowercase();
                    if !s.is_empty()
                        && !["#", "waypoint:", "sets:", "slime_chunk_seed:"]
                            .iter()
                            .any(|p| s.starts_with(p))
                    {
                        return Err(bad());
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    world_id: String,
    updated_at_utc: String,
    #[serde(default)]
    players: BTreeMap<String, Player>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Player {
    player_uuid: String,
    last_known_name: String,
    providers: BTreeMap<String, Provider>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Provider {
    provider_id: String,
    format_version: String,
    mod_version: String,
    world_context_id: String,
    revision: u64,
    sha256: String,
    size_bytes: u64,
    saved_at_utc: String,
    revision_directory: String,
    files: Vec<Stored>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    relative_path: String,
    sha256: String,
    size_bytes: u64,
}
fn id(s: &str) -> io::Result<String> {
    Uuid::parse_str(s)
        .ok()
        .filter(|v| !v.is_nil())
        .map(|v| v.to_string())
        .ok_or_else(|| invalid("Неверный идентификатор карты"))
}
fn store(world: &Path) -> io::Result<PathBuf> {
    checked_join(world, STORE)
}
fn path(world: &Path) -> io::Result<PathBuf> {
    checked_join(&store(world)?, "manifest.json")
}
fn bad() -> io::Error {
    invalid("Не удалось проверить сохранённые точки карты")
}
impl Provider {
    fn snapshot(&self, world: &Path, player: &str, key: &str) -> io::Result<Snapshot> {
        if self.provider_id != key.to_ascii_lowercase()
            || key.is_empty()
            || !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            || self.files.len() > 512
            || self.revision == 0
            || self.size_bytes > MAX
            || !self.revision_directory.starts_with(&format!(
                "players/{}/{}/revisions/",
                id(player)?,
                self.provider_id
            ))
        {
            return Err(bad());
        }
        let dir = checked_join(&store(world)?, &self.revision_directory)?;
        let mut result = Snapshot {
            provider_id: self.provider_id.clone(),
            format_version: self.format_version.clone(),
            mod_version: self.mod_version.clone(),
            world_context_id: self.world_context_id.clone(),
            files: Vec::new(),
        };
        let mut left = self.size_bytes;
        for f in &self.files {
            left = left.checked_sub(f.size_bytes).ok_or_else(bad)?;
            let content = limited_read(&checked_join(&dir, &f.relative_path)?, f.size_bytes)?;
            if content.len() as u64 != f.size_bytes
                || !f
                    .sha256
                    .eq_ignore_ascii_case(&format!("{:x}", Sha256::digest(&content)))
            {
                return Err(bad());
            }
            result.files.push(SnapshotFile {
                relative_path: f.relative_path.clone(),
                content,
            });
        }
        if left != 0 || !result.digest().eq_ignore_ascii_case(&self.sha256) {
            return Err(bad());
        }
        result.validate()?;
        Ok(result)
    }
}
fn load(world: &Path, create: bool) -> io::Result<Manifest> {
    let world_id = id(&read_metadata(world)?.ok_or_else(bad)?.world_id)?;
    let file = path(world)?;
    if !file.is_file() && create {
        let m = Manifest {
            schema_version: SCHEMA_VERSION,
            world_id,
            updated_at_utc: now(),
            players: BTreeMap::new(),
        };
        json(&file, &m)?;
        return Ok(m);
    }
    let m: Manifest = read_json(&file)?;
    if !(1..=SCHEMA_VERSION).contains(&m.schema_version) || id(&m.world_id)? != world_id {
        return Err(bad());
    }
    for (key, player) in &m.players {
        if !key.eq_ignore_ascii_case(&id(&player.player_uuid)?) {
            return Err(bad());
        }
        for (kind, p) in &player.providers {
            p.snapshot(world, key, kind)?;
        }
    }
    Ok(m)
}
pub fn manifest_hash(world: &Path, create: bool) -> io::Result<String> {
    let _guard = WRITE_GATE.lock().map_err(|_| bad())?;
    load(world, create)?;
    hash(&path(world)?)
}
#[derive(Debug, Clone)]
pub struct Revision {
    pub number: u64,
    pub sha256: String,
    pub snapshot: Snapshot,
}
pub fn read_snapshot(world: &Path, player: &str, kind: &str) -> io::Result<Option<Revision>> {
    let _guard = WRITE_GATE.lock().map_err(|_| bad())?;
    if !path(world)?.is_file() {
        return Ok(None);
    }
    let m = load(world, false)?;
    let key = id(player)?;
    let Some(p) = m.players.get(&key).and_then(|p| p.providers.get(kind)) else {
        return Ok(None);
    };
    Ok(Some(Revision {
        number: p.revision,
        sha256: p.sha256.clone(),
        snapshot: p.snapshot(world, &key, kind)?,
    }))
}
static WRITE_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn save_snapshot(
    world: &Path,
    player: &str,
    name: &str,
    snapshot: &Snapshot,
    expected: Option<(u64, &str)>,
) -> io::Result<(bool, u64, String)> {
    let _guard = WRITE_GATE.lock().map_err(|_| bad())?;
    snapshot.validate()?;
    let kind = &snapshot.provider_id;
    if !matches!(kind.as_str(), FTB | XAERO) {
        return Err(bad());
    }
    let key = id(player)?;
    let mut m = load(world, true)?;
    let p = m.players.entry(key.clone()).or_default();
    p.player_uuid = key.clone();
    p.last_known_name = name.trim().into();
    let prev = p.providers.get(kind);
    let prior = prev.map_or(0, |v| v.revision);
    let old_hash = prev.map_or("", |v| v.sha256.as_str());
    if let Some((base, digest)) = expected
        && (base != prior || !digest.eq_ignore_ascii_case(old_hash))
    {
        return Ok((false, prior, old_hash.into()));
    }
    let digest = snapshot.digest();
    if digest.eq_ignore_ascii_case(old_hash) {
        if let Some(provider) = p.providers.get_mut(kind) {
            provider.mod_version = snapshot.mod_version.clone();
            provider.saved_at_utc = now();
        }
        m.updated_at_utc = now();
        json(&path(world)?, &m)?;
        return Ok((true, prior, digest));
    }
    let revision = prior.checked_add(1).ok_or_else(bad)?;
    let rel = format!(
        "players/{key}/{kind}/revisions/{revision:020}-{}",
        &digest[..12]
    );
    let base = store(world)?;
    let dir = checked_join(&base, &rel)?;
    let mut next = Provider {
        provider_id: kind.clone(),
        format_version: snapshot.format_version.clone(),
        mod_version: snapshot.mod_version.clone(),
        world_context_id: snapshot.world_context_id.clone(),
        revision,
        sha256: digest.clone(),
        revision_directory: rel,
        saved_at_utc: now(),
        ..Default::default()
    };
    fs::create_dir_all(&dir)?;
    for f in &snapshot.files {
        let dest = checked_join(&dir, &f.relative_path)?;
        atomic(&dest, &f.content)?;
        next.files.push(Stored {
            relative_path: f.relative_path.clone(),
            sha256: hash(&dest)?,
            size_bytes: f.content.len() as u64,
        });
        next.size_bytes += f.content.len() as u64;
    }
    next.snapshot(world, &key, kind)?;
    let old = p.providers.insert(kind.clone(), next);
    m.updated_at_utc = now();
    m.schema_version = SCHEMA_VERSION;
    json(&path(world)?, &m)?;
    if let Some(old) = old
        && let Ok(prev) = checked_join(&base, &old.revision_directory)
        && prev != dir
        && prev.parent() == dir.parent()
    {
        let _ = remove_tree(&base, &prev);
    }
    Ok((true, revision, digest))
}

mod native;
mod sync;
pub use sync::{Coordinator, advertisement, flush_hosted, receive, sync_remote};
pub(crate) use sync::{flush, flush_before_transfer, prepare};
#[cfg(test)]
mod tests;
