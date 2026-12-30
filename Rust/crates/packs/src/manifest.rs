use super::*;
use std::os::windows::fs::MetadataExt;

pub(crate) const DESCRIPTOR: &str = "portable-pack.json";
pub(crate) const MARKER: &str = "portable-pack-source.json";
pub(crate) const PENDING: &str = ".portable-pack-apply.json";
pub(crate) const RECEIPT: &str = ".portable-pack-sync.json";
pub(crate) const INSTANCE: &str = ".portable-instance.json";
pub(crate) const LIMIT: u64 = 8 * 1024 * 1024;

pub fn service(path: &str) -> bool {
    [
        MARKER,
        PENDING,
        RECEIPT,
        INSTANCE,
        ".portable-pack-launcher-state.json",
        "launcher-runtime",
    ]
    .iter()
    .any(|v| v.eq_ignore_ascii_case(path))
        || path.to_ascii_lowercase().starts_with(".pack-sync-stage")
}
pub(crate) fn payload(path: &str) -> Result<()> {
    relative(path)?;
    ensure!(!service(top(path)), "Служебный путь в манифесте: {path}");
    Ok(())
}
pub(crate) fn top(path: &str) -> &str {
    path.split_once('/').map_or(path, |(a, _)| a)
}
pub(crate) fn valid_hex(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    pub schema_version: u32,
    pub minecraft_version: String,
    pub loader: Loader,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_major_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_jar: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve_world_settings_on_share: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Loader {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}
impl Descriptor {
    pub fn from_dir(root: &Path) -> Result<Self> {
        let mut d = load::<Self>(&under(root, DESCRIPTOR)?, LIMIT)?;
        d.loader.kind = d.loader.kind.trim().to_ascii_lowercase();
        d.minecraft_version = d.minecraft_version.trim().to_owned();
        d.loader.version = d.loader.version.map(|s| s.trim().to_owned());
        d.client_jar = d.client_jar.map(|s| s.trim().to_owned());
        let valid = |v: &str| {
            segment(v)
                && v.len() <= 128
                && !v.contains(char::is_whitespace)
                && !v.eq_ignore_ascii_case("latest")
        };
        ensure!(
            d.schema_version == 1 && valid(&d.minecraft_version) && d.java_major_version != Some(0),
            "Не поддерживается portable-pack.json."
        );
        ensure!(
            matches!(
                d.loader.kind.as_str(),
                "vanilla" | "forge" | "neoforge" | "fabric" | "legacyfabric" | "quilt"
            ),
            "Сборка не поддерживается. Требуется Minecraft Java Edition."
        );
        if d.loader.kind == "vanilla" {
            ensure!(d.loader.version.as_deref().is_none_or(str::is_empty));
        } else {
            ensure!(
                d.loader.version.as_deref().is_some_and(valid),
                "Не задана точная версия загрузчика."
            );
        }
        if let Some(client) = &d.client_jar {
            ensure!(
                client.is_empty()
                    || (segment(client) && client.to_ascii_lowercase().ends_with(".jar")),
                "Недопустимый clientJar."
            );
        }
        Ok(d)
    }
    pub fn hash(&self) -> String {
        let mut s = format!(
            "1\n{}\n{}\n{}\n{}",
            self.minecraft_version,
            self.loader.kind,
            self.loader.version.as_deref().unwrap_or(""),
            self.client_jar.as_deref().unwrap_or("")
        );
        if let Some(java) = self.java_major_version {
            s.push_str(&format!("\njavaMajorVersion={java}"));
        }
        if self.preserve_world_settings_on_share {
            s.push_str("\npreserveWorldSettingsOnShare=true");
        }
        sha(s.as_bytes())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackFile {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}
impl PackFile {
    pub(crate) fn validate(&self) -> Result<()> {
        Self::validate_fields(&self.path, &self.sha256, self.size_bytes)
    }
    fn validate_fields(path: &str, hash: &str, size: u64) -> Result<()> {
        payload(path)?;
        ensure!(valid_hex(hash) && size <= i64::MAX as u64);
        Ok(())
    }
    pub(crate) fn matches(&self, root: &Path) -> Result<bool> {
        let path = under(root, &self.path)?;
        let (file, meta) = match open_payload(&path) {
            Ok(opened) => opened,
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        Ok(meta.len() == self.size_bytes
            && digest_payload(file, meta.len())?.eq_ignore_ascii_case(&self.sha256))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Asset {
    pub name: String,
    pub kind: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub covers: Vec<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bundle {
    pub name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub revision: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Manifest {
    pub schema_version: u32,
    pub minecraft_version: Option<String>,
    #[serde(default)]
    pub required_launcher_features: Option<Vec<String>>,
    #[serde(default)]
    pub revision: String,
    pub files: Vec<PackFile>,
    pub assets: Vec<Asset>,
    #[serde(default)]
    pub legacy_files: Vec<PackFile>,
    pub library: Option<Bundle>,
    pub mod_count: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct Incompatible;
impl std::error::Error for Incompatible {}
impl std::fmt::Display for Incompatible {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Сборка требует другой формат или неизвестную функцию. Обновите лаунчер и повторите «Играть».")
    }
}
pub(crate) fn features(items: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    for item in items {
        if !seen.insert(item)
            || !matches!(
                item.as_str(),
                "local-ai-native-v1"
                    | "local-ai-recipe-v1"
                    | "local-ai-blob-urls-v1"
                    | "curated-mod-list-v1"
                    | "launch-context-v1"
                    | "private-identity-asm-v1"
                    | "registry-player-skins-v1"
                    | "legacy-fabric-runtime-v1"
                    | "legacy-player-profiles-v1"
                    | "legacy-steam-v1"
                    | "minecraft-26-world-layout-v1"
                    | "runtime-library-sources-v1"
                    | "steam-native-publication-metadata-v1"
                    | "preserve-steam-world-settings-v1"
            )
        {
            return Err(Incompatible.into());
        }
    }
    Ok(())
}
impl Manifest {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= LIMIT as usize);
        let raw: Value = parse(bytes)?;
        match (
            raw["schemaVersion"].as_u64(),
            raw.get("requiredLauncherFeatures"),
        ) {
            (Some(1), None) => {}
            (Some(2), Some(Value::Array(a))) if !a.is_empty() && a.iter().all(Value::is_string) => {
            }
            _ => return Err(Incompatible.into()),
        }
        let m: Self = serde_json::from_value(raw)?;
        features(m.required_launcher_features.as_deref().unwrap_or_default())?;
        ensure!(matches!(m.schema_version, 1 | 2) && !m.files.is_empty() && !m.assets.is_empty());
        let mut files = HashMap::new();
        let mut seen = HashSet::new();
        for file in &m.files {
            file.validate()?;
            ensure!(
                seen.insert(file.path.to_uppercase()),
                "Повторяется файл {}",
                file.path
            );
            files.insert(file.path.as_str(), file);
        }
        for file in &m.files {
            for (at, _) in file.path.match_indices('/') {
                ensure!(
                    !seen.contains(&file.path[..at].to_uppercase()),
                    "Файл совпал с именем каталога"
                );
            }
        }
        for file in &m.legacy_files {
            file.validate()?;
        }
        let mut assets = HashSet::new();
        for a in &m.assets {
            ensure!(
                segment(&a.name)
                    && a.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && assets.insert(a.name.to_ascii_lowercase())
                    && valid_hex(&a.sha256)
                    && a.size_bytes <= i64::MAX as u64,
                "Неверный архив {}",
                a.name
            );
            ensure!(
                matches!(a.kind.as_str(), "zipRoot" | "jar")
                    && !a.covers.is_empty()
                    && (a.kind != "jar" || a.covers.len() == 1)
            );
            for path in &a.covers {
                let file = files
                    .remove(path.as_str())
                    .context("Файл отсутствует или указан дважды")?;
                if a.kind == "jar" {
                    ensure!(
                        file.size_bytes == a.size_bytes
                            && file.sha256.eq_ignore_ascii_case(&a.sha256)
                    );
                }
            }
        }
        ensure!(files.is_empty(), "Есть файлы без источника.");
        Ok(m)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Stamp {
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub last_write_utc_ticks: u64,
}
impl Stamp {
    pub(crate) fn for_file(path: &Path) -> Result<Self> {
        let (file, m) = open_payload(path)?;
        Ok(Self {
            size_bytes: m.len(),
            sha256: digest_payload(file, m.len())?,
            last_write_utc_ticks: m.last_write_time() + 504911232000000000,
        })
    }
    pub(crate) fn file(&self, name: &str) -> PackFile {
        PackFile {
            path: name.to_owned(),
            sha256: self.sha256.clone(),
            size_bytes: self.size_bytes,
        }
    }
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Receipt {
    pub schema_version: u32,
    pub revision: String,
    pub has_complete_launcher_paths: bool,
    pub files: BTreeMap<String, Stamp>,
    pub retired_files: Vec<PackFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_launcher_features: Option<Vec<String>>,
}
impl Receipt {
    pub fn read(root: &Path) -> Result<Option<Self>> {
        Ok(Self::read_indexed(root)?.map(|(receipt, _)| receipt))
    }
    /// Reuse the case-insensitive uniqueness check as the cleanup index.
    pub(crate) fn read_indexed(root: &Path) -> Result<Option<(Self, HashSet<String>)>> {
        let path = under(root, RECEIPT)?;
        if !ordinary(&path)? {
            return Ok(None);
        }
        let r: Self = load(&path, 64 * 1024 * 1024)?;
        ensure!(
            r.schema_version == 1 && !r.files.is_empty(),
            "Повреждена квитанция сборки"
        );
        features(r.required_launcher_features.as_deref().unwrap_or_default())?;
        let mut keys = HashSet::with_capacity(r.files.len());
        for (path, file) in &r.files {
            PackFile::validate_fields(path, &file.sha256, file.size_bytes)?;
            ensure!(keys.insert(path.to_uppercase()));
        }
        for f in &r.retired_files {
            f.validate()?;
        }
        Ok(Some((r, keys)))
    }
    pub fn verify(&self, root: &Path, cancel: &AtomicBool) -> Result<()> {
        ensure!(
            !under(root, PENDING)?.try_exists()? && self.files.contains_key(DESCRIPTOR),
            "Не завершено обновление сборки."
        );
        for (path, stamp) in &self.files {
            check(cancel)?;
            ensure!(
                stamp.file(path).matches(root)?,
                "Требуется восстановление файла {path}"
            );
        }
        Ok(())
    }
}
