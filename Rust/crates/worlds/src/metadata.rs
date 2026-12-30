use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct WorldMetadata {
    pub schema_version: u32,
    pub world_id: String,
    pub build_name: String,
    pub build_relative_path: String,
    pub pack_hash: String,
    pub minecraft_version: String,
    pub player_storage: String,
    pub legacy_host_steam_id64: String,
    pub created_at_utc: String,
    pub marked_by: String,
    pub owner_identity_id: String,
    pub owner_steam_id64: String,
    pub owner_identity_name: String,
    pub current_holder_identity_id: String,
    pub current_holder_steam_id64: String,
    pub current_holder_identity_name: String,
    pub last_successful_transfer_utc: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Default for WorldMetadata {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            world_id: Uuid::new_v4().to_string(),
            build_name: "неизвестно".into(),
            build_relative_path: String::new(),
            pack_hash: String::new(),
            minecraft_version: String::new(),
            player_storage: String::new(),
            legacy_host_steam_id64: String::new(),
            created_at_utc: now(),
            marked_by: "LANMinecraft.exe".into(),
            owner_identity_id: String::new(),
            owner_steam_id64: String::new(),
            owner_identity_name: String::new(),
            current_holder_identity_id: String::new(),
            current_holder_steam_id64: String::new(),
            current_holder_identity_name: String::new(),
            last_successful_transfer_utc: None,
            extra: Map::new(),
        }
    }
}
impl WorldMetadata {
    pub(crate) fn bind(&mut self, c: &WorldContext, transferred: bool) {
        self.schema_version = SCHEMA_VERSION;
        self.world_id = Uuid::parse_str(&self.world_id)
            .ok()
            .filter(|id| !id.is_nil())
            .unwrap_or_else(Uuid::new_v4)
            .to_string();
        let id = c.minecraft_uuid();
        if self.owner_identity_id.trim().is_empty() {
            self.owner_identity_id = id.clone()
        }
        let own = self.owner_identity_id.eq_ignore_ascii_case(&id);
        if own {
            self.owner_identity_name = c.identity_name.clone()
        }
        if self.owner_steam_id64.trim().is_empty() {
            self.owner_steam_id64 = if own {
                c.steam_id.to_string()
            } else {
                lm_steam::known_steam_id(&self.owner_identity_id)
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            };
        }
        self.current_holder_identity_id = id;
        self.current_holder_identity_name = c.identity_name.clone();
        self.current_holder_steam_id64 = c.steam_id.to_string();
        if transferred {
            self.last_successful_transfer_utc = Some(now())
        }
    }
    pub(crate) fn record_platform(&mut self, version: &str) -> io::Result<()> {
        let storage = PlayerStorage::for_minecraft(version);
        if (!self.minecraft_version.is_empty()
            && PlayerStorage::for_minecraft(&self.minecraft_version) != storage)
            || (!self.player_storage.is_empty()
                && (self.minecraft_version.is_empty()
                    || (self.player_storage != storage.name()
                        && !(self.player_storage == "uuid-v1"
                            && storage == PlayerStorage::Nested))))
        {
            return Err(invalid(
                "Формат игроков мира несовместим с выбранной версией Minecraft",
            ));
        }
        self.minecraft_version = version.to_owned();
        self.player_storage = storage.name().into();
        self.schema_version = SCHEMA_VERSION;
        Ok(())
    }
}
pub fn read_metadata(world: &Path) -> io::Result<Option<WorldMetadata>> {
    checked(world)?;
    let file = world.join(METADATA);
    if checked(&file)?.is_none() {
        return Ok(None);
    }
    let mut value: Value = read_json(&file)?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| invalid("Повреждены метаданные мира"))?;
    // Older JsonSerializer clients may have used PascalCase.
    static TEMPLATE: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
        serde_json::to_value(WorldMetadata::default()).expect("метаданные сериализуются в JSON")
    });
    if let Some(fields) = TEMPLATE.as_object() {
        for field in fields.keys() {
            let mut keys = object
                .keys()
                .filter(|name| name.eq_ignore_ascii_case(field));
            let Some(key) = keys.next().cloned() else {
                continue;
            };
            if keys.next().is_some() {
                return Err(invalid("Дублирующиеся поля метаданных мира"));
            }
            if &key != field
                && let Some(v) = object.remove(&key)
            {
                object.insert(field.clone(), v);
            }
        }
    }
    object
        .entry("worldId")
        .or_insert_with(|| Value::String(String::new()));
    let metadata: WorldMetadata = serde_json::from_value(value)?;
    if !(1..=SCHEMA_VERSION).contains(&metadata.schema_version) {
        return Err(invalid(
            "Неизвестный формат метаданных мира. Обновите лаунчер.",
        ));
    }
    Ok(Some(metadata))
}
pub fn rebind_build(world: &Path, old: &str, new: &str, name: &str) -> io::Result<bool> {
    if !valid_leaf(new) {
        return Err(invalid("Некорректная папка сборки"));
    }
    let _guard = lock_closed(world)?;
    let Some(mut m) = read_metadata(world)? else {
        return Ok(false);
    };
    if !m
        .build_relative_path
        .trim()
        .trim_matches(['\\', '/'])
        .eq_ignore_ascii_case(old.trim().trim_matches(['\\', '/']))
    {
        return Ok(false);
    }
    m.build_relative_path = new.to_owned();
    m.build_name = name.to_owned();
    json(&world.join(METADATA), &m)?;
    Ok(true)
}
