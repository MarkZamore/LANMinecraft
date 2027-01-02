use base64::{Engine, engine::general_purpose::STANDARD};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt, fs, io, path::Path, str::FromStr};
use uuid::Uuid;

pub(crate) const BASE: u64 = 76_561_197_960_265_728;
const NAMESPACE: u128 = 0x3b26fe30_fc0f_44d9_8a9e_08c3bde54df1;

// Existing quest, team, home and inventory records are keyed by these three
// pre-Steam UUIDs. Do not assign new accounts through this table.
const EXISTING: [(u64, &str); 3] = [
    (76561198256236531, "06c83c9e-980b-47d5-b7be-23d2bb649068"),
    (76561198050776152, "f0f5ec1a-14f5-47b6-9e27-b860f62c14e5"),
    (76561198088743612, "a4c56fa5-a630-42a6-9223-d6abfe63b130"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SteamId(u64);

impl SteamId {
    pub fn new(value: u64) -> Option<Self> {
        (value > BASE && value <= BASE + u64::from(u32::MAX)).then_some(Self(value))
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl FromStr for SteamId {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse().ok().and_then(Self::new))
            .flatten()
            .ok_or("Некорректный SteamID64")
    }
}

impl fmt::Display for SteamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub fn known_steam_id(uuid: &str) -> Option<SteamId> {
    let uuid = Uuid::parse_str(uuid.trim()).ok()?.to_string();
    EXISTING
        .iter()
        .find(|(_, u)| *u == uuid)
        .and_then(|&(id, _)| SteamId::new(id))
}

fn name_uuid(digest: &[u8], version: u8) -> String {
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | (version << 4);
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

pub fn minecraft_uuid(id: SteamId) -> String {
    if let Some((_, uuid)) = EXISTING.iter().find(|(v, _)| *v == id.0) {
        return uuid.to_string();
    }
    let digest = Sha1::new()
        .chain_update(NAMESPACE.to_be_bytes())
        .chain_update(format!("steam:{id}"))
        .finalize();
    name_uuid(&digest, 5)
}

/// java.util.UUID.nameUUIDFromBytes used by the e4steam tunnel.
pub fn tunnel_uuid(id: SteamId) -> String {
    name_uuid(&Md5::digest(format!("e4steam:steam-identity:v1:{id}")), 3)
}

pub fn legacy_name(id: SteamId) -> String {
    let mut value = id.0;
    let mut digits = ['0'; 14];
    digits[0] = 's';
    for ch in digits[1..].iter_mut().rev() {
        *ch = b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize] as char;
        value /= 36;
    }
    digits.into_iter().collect()
}

pub fn legacy_steam_id(name: &str) -> Option<SteamId> {
    let id = SteamId::new(u64::from_str_radix(name.strip_prefix('s')?, 36).ok()?)?;
    (name == legacy_name(id)).then_some(id)
}

/// Local Java session value only. Do not log it or use it as Steam authentication.
pub fn session_token(id: SteamId, nickname: &str) -> String {
    let input = format!(
        "MinecraftPortableLocalSession:v2|{}|{id}|{}",
        minecraft_uuid(id),
        nickname.trim()
    );
    format!("{:x}", Sha256::digest(input))[..40].to_owned()
}

fn valid_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub fn nickname_from_persona(persona: &str) -> String {
    let filtered: String = persona
        .chars()
        .filter(|c| valid_char(*c))
        .take(16)
        .collect();
    if filtered.len() >= 3 {
        filtered
    } else {
        String::new()
    }
}

pub fn valid_nickname(name: &str) -> bool {
    (3..=16).contains(&name.len()) && name.chars().all(valid_char)
}

/// Preserve previously saved Unicode nicknames, including join controls.
pub fn valid_saved_nickname(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.encode_utf16().count()<=16 &&
        !name.chars().any(|c| c.is_control() || matches!(c,
            '\u{ad}'|'\u{600}'..='\u{605}'|'\u{61c}'|'\u{6dd}'|'\u{70f}'|'\u{890}'|'\u{891}'|'\u{8e2}'|
            '\u{180e}'|'\u{200b}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{2064}'|
            '\u{2066}'..='\u{206f}'|'\u{feff}'|'\u{fff9}'..='\u{fffb}'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: SteamId,
    pub persona: String,
    pub uuid: String,
}

impl Account {
    pub fn new(id: SteamId, persona: String) -> Self {
        Self {
            id,
            persona,
            uuid: minecraft_uuid(id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Friend {
    pub id: SteamId,
    pub persona: String,
    pub in_shared_app: bool,
}

/// Account identifiers are supplied by authenticated Steam connections.
/// The registries describe how Java presents profiles, never authorize peers.
#[derive(Default)]
pub struct IdentityRegistry(BTreeMap<SteamId, String>);

impl IdentityRegistry {
    pub fn remember(&mut self, id: SteamId, name: &str) {
        if valid_saved_nickname(name) {
            self.0.insert(id, name.trim().to_owned());
        }
    }

    fn contents(&self) -> (String, String) {
        let mut names = BTreeMap::new();
        let mut legacy = Vec::new();
        for (&id, name) in &self.0 {
            let uuid = minecraft_uuid(id);
            legacy.push(format!(
                "{id}|{}|{}|{uuid}",
                legacy_name(id),
                STANDARD.encode(name)
            ));
            if !name.contains('|') {
                names
                    .entry(name.encode_utf16().collect::<Vec<_>>())
                    .and_modify(|entry| *entry = None)
                    .or_insert_with(|| Some(format!("{name}|{uuid}|{}", tunnel_uuid(id))));
            }
        }
        (
            names
                .into_values()
                .flatten()
                .collect::<Vec<_>>()
                .join("\r\n"),
            legacy.join("\n"),
        )
    }

    pub fn write(&self, personal: &Path) -> io::Result<()> {
        let (modern, legacy) = self.contents();
        replace_registry(personal, "legacy-identity-profiles.properties", &legacy)?;
        replace_registry(personal, "identity-profiles.properties", &modern)
    }
}

pub(crate) fn ordinary_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let linked = meta.is_symlink();
    if !meta.is_dir() || linked {
        return Err(io::Error::other("Небезопасный путь к каталогу"));
    }
    Ok(())
}

pub(crate) fn replace_registry(personal: &Path, name: &str, body: &str) -> io::Result<()> {
    ordinary_dir(personal)?;
    let target = lm_io::safe_join(personal, Path::new(name)).map_err(io::Error::other)?;
    match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.is_file() || meta.is_symlink() => {
            return Err(io::Error::other("Неверный путь реестра"));
        }
        Ok(_) if body.is_empty() => return fs::remove_file(&target),
        Ok(meta) if meta.len() == body.len() as u64 && fs::read(&target)? == body.as_bytes() => {
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && body.is_empty() => return Ok(()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    lm_io::write_atomic(&target, body.as_bytes()).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_558_session_and_uuid() {
        let id = " 76561198000000001 ".parse().unwrap();
        assert_eq!(minecraft_uuid(id), "6ed27e4a-4a65-58a0-86d5-7e1c41f1701c");
        assert_eq!(tunnel_uuid(id), "ba089697-3518-39be-975e-9b80d0248411");
        assert_eq!(legacy_name(id), "s00kxuogt5na4h");
        assert_eq!(legacy_steam_id("s00kxuogt5na4h"), Some(id));
        assert_eq!(
            format!("{:X}", Sha256::digest(session_token(id, "Bridge_test"))),
            "B5E6439070B930BC80D1EABCEB8959FD1DD733BC55EE72A24D570F2C5F86FE43"
        );
    }

    #[test]
    fn preserve_existing_inventories() {
        for (id, uuid) in EXISTING {
            let id = SteamId::new(id).unwrap();
            assert_eq!(minecraft_uuid(id), uuid);
            assert_eq!(known_steam_id(uuid), Some(id));
            assert_eq!(legacy_steam_id(&legacy_name(id)), Some(id));
        }
        let known = SteamId::new(76561198256236531).unwrap();
        assert_eq!(tunnel_uuid(known), "eedf749f-0e25-39a2-8a84-60146b6343a0");
    }

    #[test]
    fn legacy_registry_preserves_keys_and_encodes_delimiters_on_rename() {
        for value in [BASE + 1, 76561198000000001, BASE + u32::MAX as u64] {
            let id = SteamId::new(value).unwrap();
            let key = legacy_name(id);
            assert_eq!(key.len(), 14);
            assert!(valid_nickname(&key));
            assert_eq!(legacy_steam_id(&key), Some(id));
        }
        for invalid in ["szzzzzzzzzzzzz", "s0000000000000"] {
            assert_eq!(legacy_steam_id(invalid), None);
        }

        let first = SteamId::new(BASE + 1).unwrap();
        let second = SteamId::new(BASE + 2).unwrap();
        let mut registry = IdentityRegistry::default();
        registry.remember(first, "SameName");
        registry.remember(second, "SameName");
        assert!(registry.contents().0.is_empty());
        for name in ["Renamed", "Игрок", "Игрок|друг", "Old Name"] {
            registry.remember(first, name);
            let (modern, legacy) = registry.contents();
            assert_eq!(legacy.lines().count(), 2);
            for (line, (id, display)) in legacy.lines().zip([(first, name), (second, "SameName")]) {
                let fields: Vec<_> = line.split('|').collect();
                assert_eq!(fields.len(), 4);
                assert_eq!(fields[0], id.to_string());
                assert_eq!(fields[1], legacy_name(id));
                assert_eq!(STANDARD.decode(fields[2]).unwrap(), display.as_bytes());
                assert_eq!(fields[3], minecraft_uuid(id));
            }
            assert_eq!(modern.contains(&minecraft_uuid(first)), !name.contains('|'));
            assert!(modern.contains(&minecraft_uuid(second)));
        }
    }

    #[test]
    fn reject_non_individuals_and_ambiguous_names() {
        for invalid in [
            "0",
            "+76561198000000001",
            "76561197960265728",
            "103582791429521408",
            "../76561198000000001",
        ] {
            assert!(invalid.parse::<SteamId>().is_err());
        }
        let mut reg = IdentityRegistry::default();
        reg.remember(SteamId::new(BASE + 1).unwrap(), "Oscar");
        reg.remember(SteamId::new(BASE + 2).unwrap(), "Oscar");
        let (modern, legacy) = reg.contents();
        assert!(modern.is_empty());
        assert_eq!(legacy.lines().count(), 2);
        assert_eq!(
            nickname_from_persona(" User_Name 12345😀"),
            "User_Name12345"
        );
        assert!(!valid_nickname("Мир"));
        assert!(valid_saved_nickname("Мир"));
    }
}
