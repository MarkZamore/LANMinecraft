use super::*;
use crate::{nbt::Nbt, transaction::Tx};
use lm_steam::{known_steam_id, legacy_name, legacy_steam_id, minecraft_uuid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Manifest {
    #[serde(default = "oldest")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_storage: Option<String>,
    current_holder_uuid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_holder_steam_id64: Option<String>,
    updated_at_utc: String,
    players: Vec<Player>,
    unassigned_files: Vec<ProfileFile>,
}
fn oldest() -> u32 {
    1
}
#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(default, rename_all = "camelCase")]
struct Player {
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_name: Option<String>,
    portable_uuid: String,
    minecraft_uuid: String,
    last_known_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    steam_id64: Option<String>,
    files: Vec<ProfileFile>,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
struct ProfileFile {
    path: String,
    size: u64,
    sha256: String,
}
fn bad() -> io::Error {
    invalid("Список профилей мира повреждён или относится к другой платформе")
}
fn parse(text: &str) -> io::Result<Uuid> {
    Uuid::parse_str(text).map_err(|_| bad())
}
fn legacy_matches(path: &str, name: &str) -> bool {
    path == format!("players/{name}.dat")
        || path == format!("players/{name}.dat_old")
        || path.starts_with(&format!("stats/{name}."))
        || path.starts_with(&format!("stats/stats_{name}_"))
}
pub(crate) fn read(world: &Path) -> io::Result<Option<Manifest>> {
    let file = world.join(PLAYERS);
    if checked(&file)?.is_none() {
        return Ok(None);
    }
    let m: Manifest = read_json(&file)?;
    if !(1..=SCHEMA_VERSION).contains(&m.schema_version)
        || !matches!(
            m.player_storage.as_deref(),
            None | Some("legacy-name-v1" | "uuid-v1" | "nested-uuid-v1")
        )
    {
        return Err(bad());
    }
    if m.player_storage.as_deref() == Some(PlayerStorage::Legacy.name()) {
        if let Some(s) = &m.current_holder_steam_id64
            && minecraft_uuid(s.parse().map_err(|_| bad())?) != m.current_holder_uuid.to_lowercase()
        {
            return Err(bad());
        }
        let mut seen = HashSet::new();
        for p in &m.players {
            let name = p.storage_name.as_deref().ok_or_else(bad)?;
            let steam = legacy_steam_id(name).ok_or_else(bad)?;
            if !seen.insert(name)
                || p.steam_id64
                    .as_deref()
                    .and_then(|s| s.parse::<SteamId>().ok())
                    != Some(steam)
                || !minecraft_uuid(steam).eq_ignore_ascii_case(&p.minecraft_uuid)
                || parse(&p.minecraft_uuid)? != parse(&p.portable_uuid)?
                || p.files.iter().any(|f| {
                    !legacy_matches(&f.path, name)
                        || !f.path.split('/').all(valid_leaf)
                        || f.path.matches('/').count() != 1
                })
            {
                return Err(bad());
            }
        }
    }
    Ok(Some(m))
}
fn inventory(world: &Path, storage: PlayerStorage) -> io::Result<Vec<ProfileFile>> {
    let dirs: &[&str] = match storage {
        PlayerStorage::Legacy => &["players", "stats"],
        PlayerStorage::Standard => &["playerdata", "stats", "advancements"],
        PlayerStorage::Nested => &["players/data", "players/stats", "players/advancements"],
    };
    let mut files = Vec::new();
    for dir in dirs {
        for p in children(&checked_join(world, dir)?)? {
            let Some(m) = checked(&p)? else {
                return Err(bad());
            };
            if !m.is_file() {
                continue;
            }
            let name = filename(&p)?;
            let path = format!("{dir}/{name}");
            if storage != PlayerStorage::Legacy {
                let Some((prefix, ext)) = name.split_once('.') else {
                    if Uuid::parse_str(name).is_ok() {
                        return Err(bad());
                    }
                    continue;
                };
                let Ok(id) = Uuid::parse_str(prefix) else {
                    continue;
                };
                if !id.to_string().eq_ignore_ascii_case(prefix) {
                    return Err(bad());
                }
                let data_file = (*dir == "players/data"
                    && matches!(ext.to_ascii_lowercase().as_str(), "dat" | "dat_old"))
                    || (*dir == "playerdata" && ext.eq_ignore_ascii_case("dat"));
                if data_file && Nbt::read(&p)?.root.uuid()? != id {
                    return Err(invalid(format!("UUID игрока не совпадает с именем {path}")));
                }
            } else if *dir == "players"
                && name
                    .strip_suffix(".dat")
                    .and_then(legacy_steam_id)
                    .is_some()
            {
                Nbt::read(&p)?;
            }
            files.push(ProfileFile {
                path,
                size: m.len(),
                sha256: hash(&p)?,
            })
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}
fn build(
    world: &Path,
    storage: PlayerStorage,
    holder: Option<&WorldContext>,
    old: Option<&Manifest>,
) -> io::Result<Manifest> {
    let mut files = inventory(world, storage)?;
    let mut players = BTreeMap::new();
    let mut unassigned = Vec::new();
    let legacy = storage == PlayerStorage::Legacy;
    let mut legacy_names = BTreeMap::new();
    if legacy {
        for f in &files {
            if let Some(name) = f
                .path
                .strip_prefix("players/")
                .and_then(|s| s.rsplit_once('.'))
                .map(|v| v.0)
                && let Some(id) = legacy_steam_id(name)
            {
                legacy_names.insert(name.to_owned(), id);
            }
        }
    }
    let holder_id = holder.map(WorldContext::minecraft_uuid);
    for f in files.drain(..) {
        let (uuid, steam) = if legacy {
            let Some((_, steam)) = legacy_names
                .iter()
                .find(|(name, _)| legacy_matches(&f.path, name))
            else {
                unassigned.push(f);
                continue;
            };
            (minecraft_uuid(*steam), Some(*steam))
        } else {
            let id = f
                .path
                .rsplit('/')
                .next()
                .and_then(|s| s.split_once('.'))
                .ok_or_else(bad)?
                .0
                .to_ascii_lowercase();
            let steam = known_steam_id(&id);
            (id, steam)
        };
        let mine = holder.filter(|_| holder_id.as_ref() == Some(&uuid));
        let previous = old.and_then(|m| {
            m.players
                .iter()
                .find(|p| p.minecraft_uuid.eq_ignore_ascii_case(&uuid))
        });
        let p = players.entry(uuid.clone()).or_insert_with(|| Player {
            storage_name: steam.filter(|_| legacy).map(legacy_name),
            portable_uuid: uuid.clone(),
            minecraft_uuid: uuid,
            last_known_name: mine
                .map(|v| v.identity_name.clone())
                .or_else(|| previous.map(|p| p.last_known_name.clone()))
                .unwrap_or_default(),
            steam_id64: steam
                .or_else(|| mine.map(|v| v.steam_id))
                .map(|v| v.to_string())
                .or_else(|| previous.and_then(|p| p.steam_id64.clone())),
            files: Vec::new(),
        });
        p.files.push(f);
    }
    Ok(Manifest {
        schema_version: SCHEMA_VERSION,
        player_storage: (storage != PlayerStorage::Standard).then(|| storage.name().into()),
        current_holder_uuid: holder_id.unwrap_or_default(),
        current_holder_steam_id64: holder.map(|v| v.steam_id.to_string()),
        updated_at_utc: now(),
        players: players.into_values().collect(),
        unassigned_files: unassigned,
    })
}
/// Compare both directions so unlisted saves and hidden foreign profiles fail verification.
pub fn validate_manifest(world: &Path) -> io::Result<()> {
    let m = read(world)?.ok_or_else(bad)?;
    let storage = profiles::resolve(world, None)?;
    if m.player_storage.as_deref().unwrap_or("uuid-v1") != storage.name() {
        return Err(bad());
    }
    if !m.current_holder_uuid.is_empty() {
        parse(&m.current_holder_uuid)?;
    }
    let expected = build(world, storage, None, None)?;
    let mut seen = HashSet::new();
    let mut index = BTreeMap::new();
    for p in &m.players {
        let id = parse(&p.minecraft_uuid)?;
        if parse(&p.portable_uuid)? != id
            || !seen.insert(id)
            || (storage != PlayerStorage::Legacy && p.storage_name.is_some())
        {
            return Err(bad());
        }
        for f in &p.files {
            if index.insert(f.path.clone(), (Some(id), f)).is_some() {
                return Err(bad());
            }
        }
    }
    for f in &m.unassigned_files {
        if index.insert(f.path.clone(), (None, f)).is_some() {
            return Err(bad());
        }
    }
    let mut check = |id: Option<Uuid>, f: &ProfileFile| -> io::Result<()> {
        let (owner, g) = index.remove(&f.path).ok_or_else(bad)?;
        if id != owner || g.size != f.size || !g.sha256.eq_ignore_ascii_case(&f.sha256) {
            return Err(bad());
        }
        Ok(())
    };
    for p in &expected.players {
        for f in &p.files {
            check(Some(parse(&p.minecraft_uuid)?), f)?
        }
    }
    for f in &expected.unassigned_files {
        check(None, f)?
    }
    if !index.is_empty() {
        return Err(bad());
    }
    Ok(())
}
pub(crate) fn update(
    minecraft: &Path,
    world: &Path,
    storage: PlayerStorage,
    holder: &WorldContext,
    tx: &mut Tx<'_>,
) -> io::Result<()> {
    let old = read(world)?;
    let dest = world.join(PLAYERS);
    if old
        .as_ref()
        .is_some_and(|m| m.schema_version < SCHEMA_VERSION)
    {
        let root = checked_join(minecraft, "Personal/Backups/Identity")?;
        static STAMP: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            let now = time::OffsetDateTime::now_utc();
            format!(
                "{:04}{:02}{:02}-{:02}{:02}{:02}",
                now.year(),
                u8::from(now.month()),
                now.day(),
                now.hour(),
                now.minute(),
                now.second()
            )
        });
        let date = STAMP.as_str();
        let backup = checked_join(
            &root,
            &format!("{date}/worlds/{}/{}", filename(world)?, PLAYERS),
        )?;
        if checked(&backup)?.is_none() {
            atomic(&backup, &limited_read(&dest, 32 << 20)?)?
        }
    }
    let m = build(world, storage, Some(holder), old.as_ref())?;
    tx.json(&dest, &m)?;
    validate_manifest(world)
}
