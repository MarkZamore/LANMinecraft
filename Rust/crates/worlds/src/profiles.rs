use super::*;
use crate::{
    nbt::{BACKUP, Compound, Nbt, Tag},
    transaction::Tx,
};
use lm_steam::legacy_name;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const SETTINGS: &str = "data/minecraft/world_gen_settings.dat";
const POINTER: &str = "singleplayer_uuid";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerStorage {
    Legacy,
    Standard,
    Nested,
}
impl PlayerStorage {
    pub fn for_minecraft(version: &str) -> Self {
        if version == "1.6.4" {
            return Self::Legacy;
        }
        let mut v = version.split('.');
        if v.next() == Some("26")
            && matches!(v.next(), Some("1" | "2" | "3"))
            && v.all(|part| part.parse::<u32>().is_ok())
        {
            Self::Nested
        } else {
            Self::Standard
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Legacy => "legacy-name-v1",
            Self::Standard => "uuid-v1",
            Self::Nested => "nested-uuid-v1",
        }
    }
}
/// A pre-platform save can identify its format by the descriptor of the
/// build that owns it. Never infer 1.6.4 from a player whose UUID is missing.
pub(crate) fn record_pack_platform(
    root: &Path,
    world: &Path,
    m: &mut WorldMetadata,
) -> io::Result<()> {
    if !m.minecraft_version.is_empty() || !m.player_storage.is_empty() {
        return Ok(());
    }
    let mut build = m.build_relative_path.as_str();
    if build.is_empty()
        && let Some(parent) = world.parent()
        && parent.parent() == Some(root.join("Worlds").as_path())
    {
        build = filename(parent)?;
    }
    if !valid_leaf(build) {
        return Ok(());
    }
    let path = checked_join(root, &format!("Packs/{build}/portable-pack.json"))?;
    if !path.is_file() {
        return Ok(());
    }
    let descriptor: serde_json::Value = read_json(&path)?;
    let version = descriptor
        .get("minecraftVersion")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("В сборке не указана версия Minecraft"))?;
    m.record_platform(version)
}
pub(crate) fn resolve(world: &Path, version: Option<&str>) -> io::Result<PlayerStorage> {
    let mut m = read_metadata(world)?.unwrap_or_default();
    let nested = checked_join(world, SETTINGS)?.is_file();
    let storage = if let Some(version) = version {
        m.record_platform(version)?;
        PlayerStorage::for_minecraft(version)
    } else if !m.minecraft_version.is_empty() {
        let v = m.minecraft_version.clone();
        m.record_platform(&v)?;
        PlayerStorage::for_minecraft(&v)
    } else if !m.player_storage.is_empty() {
        return Err(invalid("Не указана платформа мира"));
    } else if nested {
        PlayerStorage::Nested
    } else {
        PlayerStorage::Standard
    };
    if nested && storage != PlayerStorage::Nested {
        return Err(invalid("Несовместимые файлы мира Minecraft 26"));
    }
    Ok(storage)
}
fn pointer(data: &Compound) -> io::Result<Option<Uuid>> {
    if data.get("Player").is_some() {
        return Err(invalid("В мире 26.1+ обнаружен старый профиль Data.Player"));
    }
    data.get_unique(POINTER)?
        .map(|v| v.as_uuid(true))
        .transpose()
}
pub fn read_level_player_uuid(world: &Path) -> io::Result<Option<Uuid>> {
    let level = Nbt::read(&checked_join(world, "level.dat")?)?;
    let Some(data) = level.root.group("Data")? else {
        return Ok(None);
    };
    match resolve(world, None)? {
        PlayerStorage::Nested => pointer(data),
        PlayerStorage::Legacy => Ok(None),
        PlayerStorage::Standard => data.group("Player")?.map(Compound::uuid).transpose(),
    }
}
fn nested_profile(world: &Path, id: Uuid) -> io::Result<bool> {
    let mut has = false;
    for ext in ["dat", "dat_old"] {
        let p = checked_join(world, &format!("players/data/{id}.{ext}"))?;
        if p.is_file() {
            if Nbt::read(&p)?.root.uuid()? != id {
                return Err(invalid("UUID сохранения не совпадает с игроком"));
            }
            has = true
        }
    }
    Ok(has)
}
fn validate(
    minecraft: &Path,
    world: &Path,
    c: &WorldContext,
    storage: PlayerStorage,
) -> io::Result<()> {
    guard(minecraft, world)?;
    for name in [
        "level.dat",
        "level.dat_old",
        BACKUP,
        METADATA,
        PLAYERS,
        "session.lock",
        SETTINGS,
    ] {
        checked_join(world, name)?;
    }
    for dir in [
        "players",
        "stats",
        "playerdata",
        "advancements",
        "players/data",
        "players/stats",
        "players/advancements",
    ] {
        for item in children(&checked_join(world, dir)?)? {
            checked(&item)?;
        }
    }
    let m = manifest::read(world)?;
    let level = Nbt::read(&world.join("level.dat"))?;
    let data = level
        .root
        .group("Data")?
        .ok_or_else(|| invalid("Нет Data в level.dat"))?;
    let id = Uuid::parse_str(&c.minecraft_uuid()).map_err(|_| invalid("Неверный UUID игрока"))?;
    match storage {
        PlayerStorage::Legacy => {
            if m.as_ref()
                .is_some_and(|m| m.player_storage.as_deref() != Some(storage.name()))
            {
                return Err(invalid("Список профилей не относится к 1.6.4"));
            }
            if let Some(meta) = read_metadata(world)?
                && !meta.legacy_host_steam_id64.is_empty()
            {
                meta.legacy_host_steam_id64
                    .parse::<SteamId>()
                    .map_err(invalid)?;
            }
            let path = world.join(format!("players/{}.dat", legacy_name(c.steam_id)));
            if path.is_file() {
                Nbt::read(&path)?;
            }
        }
        PlayerStorage::Standard => {
            if let Some(player) = data.group("Player")? {
                player.uuid()?;
            }
            let path = world.join(format!("playerdata/{id}.dat"));
            if path.is_file() && Nbt::read(&path)?.root.uuid()? != id {
                return Err(invalid("Повреждён персональный файл игрока"));
            }
        }
        PlayerStorage::Nested => {
            pointer(data)?;
            if Nbt::read(&world.join(SETTINGS))?
                .root
                .group("data")?
                .is_none()
            {
                return Err(invalid("Повреждены настройки генерации мира"));
            }
            nested_profile(world, id)?;
        }
    }
    Ok(())
}
fn write_nbt(tx: &mut Tx<'_>, path: &Path, nbt: &Nbt) -> io::Result<()> {
    let data = nbt.encode()?;
    if filename(path)? == "level.dat" {
        let old = limited_read(path, 256 << 20)?;
        if old == data {
            return Ok(());
        }
        tx.write(&path.with_file_name(BACKUP), &old)?;
    }
    tx.write(path, &data)?;
    if Nbt::read(path)? != *nbt {
        return Err(invalid("Ошибка проверки сохранённого профиля"));
    }
    Ok(())
}
fn restore_settings(world: &Path, data: &mut Compound) -> io::Result<bool> {
    if data.group("WorldGenSettings")?.is_some() {
        return Ok(true);
    }
    for donor in ["level.dat_old", BACKUP] {
        if let Ok(file) = Nbt::read(&world.join(donor))
            && let Ok(Some(other)) = file.root.group("Data")
            && let Ok(Some(settings)) = other.group("WorldGenSettings")
        {
            data.set("WorldGenSettings", Tag::Group(settings.clone()));
            return Ok(true);
        }
    }
    Ok(false)
}
fn export(tx: &mut Tx<'_>, path: &Path, player: &Compound) -> io::Result<()> {
    write_nbt(
        tx,
        path,
        &Nbt {
            name: Vec::new(),
            root: player.clone(),
        },
    )
}
fn prepare_one(
    minecraft: &Path,
    world: &Path,
    c: &WorldContext,
    storage: PlayerStorage,
    tx: &mut Tx<'_>,
    outgoing: bool,
    launch: bool,
) -> io::Result<()> {
    let original = read_metadata(world)?;
    let mut meta = original.clone().unwrap_or_default();
    let level_path = world.join("level.dat");
    let mut level = Nbt::read(&level_path)?;
    let data = level.root.ensure_group("Data")?;
    let id = Uuid::parse_str(&c.minecraft_uuid()).map_err(|_| invalid("Неверный UUID"))?;
    if launch {
        meta.record_platform(&c.minecraft_version)?;
        if original.is_none() {
            meta.build_relative_path = c.build_relative_path.clone();
            meta.build_name = c.build_name.clone();
            if meta.pack_hash.is_empty() {
                meta.pack_hash = c.pack_hash.clone()
            }
        }
        if original.as_ref() != Some(&meta) {
            tx.json(&world.join(METADATA), &meta)?;
        }
    }
    match storage {
        PlayerStorage::Standard => {
            if !outgoing && !restore_settings(world, data)? {
                return Ok(());
            }
            if let Some(player) = data.group("Player")? {
                let owner = player.uuid()?;
                export(tx, &world.join(format!("playerdata/{owner}.dat")), player)?;
            }
            let path = world.join(format!("playerdata/{id}.dat"));
            if !outgoing && path.is_file() {
                let player = Nbt::read(&path)?.root;
                if player.uuid()? != id {
                    return Err(invalid("Чужой UUID игрока"));
                }
                data.set("Player", Tag::Group(player));
            } else {
                data.remove("Player")
            }
        }
        PlayerStorage::Nested => {
            let current = pointer(data)?;
            let desired = (!outgoing && nested_profile(world, id)?).then_some(id);
            if current != desired {
                if let Some(id) = desired {
                    data.set(POINTER, Tag::uuid(id))
                } else {
                    data.remove(POINTER)
                }
            }
        }
        PlayerStorage::Legacy => {
            meta.record_platform("1.6.4")?;
            if let Some(player) = data.group("Player")? {
                let old = manifest::read(world)?;
                let steam = if !meta.legacy_host_steam_id64.is_empty() {
                    Some(meta.legacy_host_steam_id64.as_str())
                } else {
                    old.as_ref()
                        .and_then(|v| v.current_holder_steam_id64.as_deref())
                };
                let name = match steam {
                    Some(s) => legacy_name(s.parse().map_err(invalid)?),
                    None => format!("unassigned-{}", hash(&level_path)?),
                };
                export(tx, &world.join(format!("players/{name}.dat")), player)?;
            }
            let path = world.join(format!("players/{}.dat", legacy_name(c.steam_id)));
            if !outgoing && path.is_file() {
                data.set("Player", Tag::Group(Nbt::read(&path)?.root));
                meta.legacy_host_steam_id64 = c.steam_id.to_string()
            } else {
                data.remove("Player");
                meta.legacy_host_steam_id64.clear();
            }
        }
    }
    if storage == PlayerStorage::Legacy {
        tx.json(&world.join(METADATA), &meta)?
    }
    if level != Nbt::read(&level_path)? {
        write_nbt(tx, &level_path, &level)?
    }
    if launch && storage == PlayerStorage::Standard {
        apply_model_request(minecraft, world, c, tx)?;
    }
    manifest::update(minecraft, world, storage, c, tx)
}
pub(crate) fn prepare_all(
    minecraft: &Path,
    worlds: &[PathBuf],
    c: &WorldContext,
) -> io::Result<()> {
    if worlds.is_empty() {
        return Ok(());
    }
    let mut leases = Vec::new();
    let mut formats = Vec::new();
    for world in worlds {
        guard(minecraft, world)?;
        leases.push(lock_closed(world)?);
        let storage = resolve(world, Some(&c.minecraft_version))?;
        if read_metadata(world)?
            .is_some_and(|m| !saves::belongs(&m.build_relative_path, &c.build_relative_path))
        {
            return Err(invalid(format!(
                "Мир {} принадлежит другой сборке",
                world.display()
            )));
        }
        validate(minecraft, world, c, storage)?;
        formats.push(storage)
    }
    let mut tx = Tx::new(minecraft, "Prepare worlds for launch")?;
    for (world, storage) in worlds.iter().zip(formats) {
        prepare_one(minecraft, world, c, storage, &mut tx, false, true)?;
    }
    tx.commit()
}
pub(crate) fn prepare_transfer(
    minecraft: &Path,
    world: &Path,
    c: &WorldContext,
    outgoing: bool,
) -> io::Result<()> {
    guard(minecraft, world)?;
    let _lease = lock_closed(world)?;
    let storage = resolve(world, None)?;
    validate(minecraft, world, c, storage)?;
    let mut tx = Tx::new(minecraft, "Prepare world transfer")?;
    prepare_one(minecraft, world, c, storage, &mut tx, outgoing, false)?;
    tx.commit()
}
fn reset(player: &mut Compound) -> io::Result<bool> {
    let model = player
        .ensure_group("neoforge:attachments")?
        .ensure_group("yes_steve_model:model_id")?;
    if matches!(model.get("disabled"),Some(Tag::Value(1,v)) if v==&[1]) {
        return Ok(false);
    }
    model.set("disabled", Tag::Value(1, vec![1]));
    if !matches!(model.get("model_id"),Some(Tag::Value(8,v)) if v.len()>2 && &v[2..]!=b"disabled") {
        let id = Tag::Value(8, b"\0\x07default".to_vec());
        model.set("model_id", id.clone());
        model.set("select_texture", id);
    }
    Ok(true)
}
fn apply_model_request(
    minecraft: &Path,
    world: &Path,
    c: &WorldContext,
    tx: &mut Tx<'_>,
) -> io::Result<()> {
    let token = checked_join(
        minecraft,
        &format!(
            "Packs/{}/launcher/player-model-reset.txt",
            c.build_relative_path
        ),
    )?;
    if !token.is_file() {
        return Ok(());
    }
    let text = fs::read_to_string(&token)?;
    let digest = format!(
        "{:x}",
        Sha256::digest(text.trim_start_matches('\u{feff}').trim().as_bytes())
    );
    let marker = checked_join(world, ".player-model-reset")?;
    if marker.is_file() && fs::read_to_string(&marker)?.trim() == digest {
        return Ok(());
    }
    for p in children(&world.join("playerdata"))? {
        if p.is_file() && filename(&p)?.ends_with(".dat") {
            let mut file = Nbt::read(&p)?;
            if reset(&mut file.root)? {
                write_nbt(tx, &p, &file)?
            }
        }
    }
    let path = world.join("level.dat");
    let mut file = Nbt::read(&path)?;
    let data = file.root.ensure_group("Data")?;
    if data.group("Player")?.is_some() && reset(data.ensure_group("Player")?)? {
        write_nbt(tx, &path, &file)?
    }
    tx.write(&marker, format!("{digest}\r\n").as_bytes())
}
