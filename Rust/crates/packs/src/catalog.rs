use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
mod card;
mod collate;
pub(crate) mod deferred;
pub(crate) mod launch;
mod memory;
mod tiles;
pub use card::*;
pub use memory::MemoryPreview;

const INDEX: &str =
    "https://raw.githubusercontent.com/MarkZamore/LANMinecraft/pack-catalog/catalog.json";
const SEED: &[u8] = include_bytes!("../../../../Program/LibrarySeed/catalog.json");
const INDEX_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Source {
    pub owner: String,
    pub repo: String,
    pub tag: String,
}
impl Source {
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.owner, self.repo, self.tag)
    }
    pub(crate) fn url(&self, name: &str) -> Result<String> {
        self.validate()?;
        ensure!(
            segment(name)
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        );
        Ok(format!(
            "https://github.com/{}/{}/releases/download/{}/{}",
            self.owner, self.repo, self.tag, name
        ))
    }
    pub(crate) fn validate(&self) -> Result<()> {
        for s in [&self.owner, &self.repo, &self.tag] {
            ensure!(
                (1..=100).contains(&s.len())
                    && !matches!(s.as_str(), "." | "..")
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
                "Неизвестный источник сборки"
            );
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub id: String,
    pub relative_path: String,
    pub source: Source,
    pub numbered_id: Option<String>,
    pub legacy_id: Option<String>,
    pub installation_path: Option<String>,
    pub compatibility_path: Option<String>,
    pub library_group: Option<String>,
    pub requirements_level: Option<String>,
    #[serde(default)]
    pub legacy_relative_paths: Vec<String>,
    #[serde(default)]
    pub legacy_sources: Vec<Source>,
}
impl CatalogEntry {
    // Group headings and order are applied directly from the live catalog.
    fn same_card(&self, other: &Self) -> bool {
        if self == other {
            return true;
        }
        let mut copy = self.clone();
        copy.library_group.clone_from(&other.library_group);
        copy == *other
    }
    pub fn storage_id(&self) -> &str {
        self.legacy_id.as_deref().unwrap_or(&self.id)
    }
    pub fn accepts_id(&self, id: &str) -> bool {
        eq(id, &self.id) || eq(id, self.storage_id())
    }
    fn normalize(&mut self, seed: &[CatalogEntry]) -> Result<()> {
        self.source.validate()?;
        folder(&self.relative_path)?;
        if let Some(number) = self.numbered_id.take() {
            let n = number.strip_prefix("minecraft-").context("Неверный ID")?;
            ensure!(
                self.legacy_id.is_none()
                    && !n.is_empty()
                    && !n.starts_with('0')
                    && n.bytes().all(|d| d.is_ascii_digit())
            );
            self.legacy_id = Some(std::mem::replace(&mut self.id, number));
        }
        ensure!(self.library_group.as_deref().is_none_or(|s| !s.is_empty()
            && s == s.trim()
            && s.encode_utf16().count() <= 80
            && !s.contains(char::is_control)));
        ensure!(matches!(
            self.requirements_level.as_deref(),
            None | Some("low" | "medium" | "high")
        ));
        if let Some(known) = seed
            .iter()
            .find(|entry| entry.accepts_id(&self.id) || entry.accepts_id(self.storage_id()))
        {
            ensure!(
                known.accepts_id(&self.id)
                    && self
                        .legacy_id
                        .as_deref()
                        .is_none_or(|old| eq(old, known.storage_id()))
            );
            self.id.clone_from(&known.id);
            self.legacy_id.clone_from(&known.legacy_id);
            if known
                .legacy_relative_paths
                .iter()
                .any(|path| eq(path, &self.relative_path))
                && self.installation_path.is_none()
            {
                self.installation_path = Some(known.relative_path.clone());
                for item in &known.legacy_relative_paths {
                    if !contains(&self.legacy_relative_paths, item) {
                        self.legacy_relative_paths.push(item.clone());
                    }
                }
                if known.legacy_sources.contains(&self.source) {
                    self.source.clone_from(&known.source);
                }
                for prior in &known.legacy_sources {
                    if !self.legacy_sources.contains(prior) {
                        self.legacy_sources.push(prior.clone());
                    }
                }
            }
        }
        // Historical public archive keys are retained across the folder change.
        if self.storage_id() == "terrafirma-rebirth"
            && eq(&self.relative_path, "TerraFirma Rebirth")
        {
            self.installation_path = Some("TerraFirma Rebirth 2".into());
            if self
                .source
                .key()
                .eq_ignore_ascii_case("MarkZamore/TerraFirma-Rebirth/pack-latest")
            {
                self.source.repo = "TerraFirma-Rebirth-2".into();
            }
        }
        if let Some(target) = self.installation_path.take() {
            folder(&target)?;
            let old = std::mem::replace(&mut self.relative_path, target);
            if !eq(&old, &self.relative_path) {
                self.compatibility_path = Some(old.clone());
                if !contains(&self.legacy_relative_paths, &old) {
                    self.legacy_relative_paths.push(old);
                }
            }
        }
        ensure!(
            self.legacy_relative_paths.len() <= 16
                && self.legacy_sources.len() <= 16
                && self
                    .compatibility_path
                    .as_ref()
                    .is_none_or(|path| contains(&self.legacy_relative_paths, path))
        );
        for s in &self.legacy_sources {
            s.validate()?
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub schema_version: u32,
    pub packs: Vec<CatalogEntry>,
    #[serde(skip)]
    pub online: bool,
    #[serde(skip)]
    pub refresh_status: String,
    #[serde(skip)]
    transport_offline: bool,
    #[serde(default, skip_serializing)]
    preview_hashes: Value,
    #[serde(default)]
    pub known_relative_paths: Vec<String>,
    #[serde(default)]
    pub source_history: Vec<CatalogEntry>,
    #[serde(default)]
    pub effective_sources: Vec<CatalogEntry>,
}

fn contents(raw: &[u8]) -> Result<Vec<u8>> {
    #[derive(Deserialize)]
    struct Response {
        encoding: String,
        content: String,
        size: u64,
    }
    let mut r: Response = serde_json::from_slice(raw)?;
    ensure!(
        r.encoding == "base64" && r.size <= INDEX_LIMIT,
        "Неизвестный формат ответа"
    );
    r.content.retain(|c| c != '\n' && c != '\r');
    let bytes = STANDARD.decode(r.content)?;
    ensure!(bytes.len() as u64 == r.size, "Неполный каталог");
    Ok(bytes)
}

impl Catalog {
    pub fn seed() -> Result<Self> {
        Self::decode(SEED, None, false)
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::decode(bytes, Some(&Self::seed()?), false)
    }
    pub(super) fn decode(bytes: &[u8], previous: Option<&Self>, cached: bool) -> Result<Self> {
        ensure!(bytes.len() <= INDEX_LIMIT as usize);
        let mut data: Self = parse(bytes)?;
        ensure!(
            data.schema_version == 1 && data.packs.len() <= 100,
            "Формат каталога не поддерживается"
        );
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        let mut urls = HashSet::new();
        let seed = if previous.is_some() {
            Self::seed()?.packs
        } else {
            vec![]
        };
        if !cached {
            data.known_relative_paths.clear();
            data.source_history.clear();
            data.effective_sources.clear();
        }
        data.known_relative_paths.retain(|v| folder(v).is_ok());
        if let Some(prior) = previous {
            for path in &prior.known_relative_paths {
                if !contains(&data.known_relative_paths, path) {
                    data.known_relative_paths.push(path.clone());
                }
            }
            if !cached {
                data.source_history.clone_from(&prior.source_history);
            }
        }
        for entry in &mut data.packs {
            entry.normalize(&seed)?;
            for key in std::iter::once(&entry.id).chain(entry.legacy_id.iter()) {
                ensure!(
                    !key.is_empty()
                        && key.len() <= 100
                        && key.trim() == key
                        && ids.insert(key.to_lowercase()),
                    "Повтор ID сборки"
                );
            }
            ensure!(
                urls.insert(entry.source.key().to_ascii_lowercase()),
                "Повтор источника сборки"
            );
            for path in std::iter::once(&entry.relative_path).chain(&entry.legacy_relative_paths) {
                folder(path)?;
                ensure!(names.insert(path.to_uppercase()), "Повтор пути сборки");
                if !contains(&data.known_relative_paths, path) {
                    data.known_relative_paths.push(path.clone());
                }
            }
            if !cached
                && let Some(old) = previous.and_then(|p| p.find(&entry.relative_path))
                && entry.accepts_id(&old.id)
                && old.source != entry.source
            {
                data.source_history.push(old.clone());
            }
        }
        data.source_history
            .retain(|e| e.source.validate().is_ok() && folder(&e.relative_path).is_ok());
        let mut counts = HashMap::new();
        let mut seen = HashSet::new();
        data.source_history.reverse();
        data.source_history.retain(|e| {
            let identity = (
                e.storage_id().to_lowercase(),
                e.relative_path.to_lowercase(),
            );
            if !seen.insert((identity.clone(), e.source.key())) {
                return false;
            }
            let ct = counts.entry(identity).or_insert(0);
            *ct += 1;
            *ct <= 16
        });
        data.source_history.truncate(1600);
        data.source_history.reverse();
        data.effective_sources.clone_from(&data.packs);
        Ok(data)
    }
    pub fn find(&self, path: &str) -> Option<&CatalogEntry> {
        self.packs.iter().find(|p| eq(&p.relative_path, path))
    }
    pub fn known(&self, path: &str) -> bool {
        contains(&self.known_relative_paths, path)
    }
    pub fn retired(&self, path: &str) -> bool {
        self.known(path) && self.find(path).is_none()
    }
    pub fn personal(&self, path: &str) -> bool {
        !self.packs.iter().any(|entry| {
            eq(path, &entry.relative_path) || contains(&entry.legacy_relative_paths, path)
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Membership {
    pub added_pack_relative_paths: Option<Vec<String>>,
    pub hidden_pack_relative_paths: Vec<String>,
    pub client_relative_path: String,
}
impl Membership {
    pub fn contains(&self, path: &str) -> bool {
        !contains(&self.hidden_pack_relative_paths, path)
            && self
                .added_pack_relative_paths
                .as_ref()
                .is_some_and(|v| contains(v, path))
    }
    pub fn add(&mut self, path: &str) -> bool {
        if self.contains(path) || folder(path).is_err() {
            return false;
        }
        self.hidden_pack_relative_paths.retain(|v| !eq(v, path));
        let added = self.added_pack_relative_paths.get_or_insert_default();
        if !contains(added, path) {
            added.push(path.to_owned());
        }
        true
    }
    pub fn remove(&mut self, path: &str) -> bool {
        if folder(path).is_err() || contains(&self.hidden_pack_relative_paths, path) {
            return false;
        }
        self.added_pack_relative_paths
            .get_or_insert_default()
            .retain(|v| !eq(v, path));
        self.hidden_pack_relative_paths.push(path.to_owned());
        true
    }
}
#[derive(Debug, Clone)]
pub struct Build {
    pub name: String,
    pub relative_path: String,
    pub installed: bool,
    pub personal: bool,
}

#[derive(Serialize, Deserialize)]
struct Cache {
    entry: CatalogEntry,
    manifest: String,
    bundle: String,
}

/// A decoded, checksum-verified card already submitted to the window.
/// Never used as authority for an installation or a game launch.
#[derive(Serialize, Deserialize)]
pub struct PreviewStamp {
    entry: CatalogEntry,
    manifest_digest: String,
}

impl PreviewStamp {
    fn matches(&self, entry: &CatalogEntry, raw: &str) -> bool {
        self.entry.same_card(entry) && self.manifest_digest == sha(raw.as_bytes())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewHeader {
    revision: String,
    library: Bundle,
    #[serde(default)]
    mod_count: Value,
}

impl Library {
    pub fn cached_catalog(&self) -> Result<Catalog> {
        let seed = Catalog::seed()?;
        let file = self.library("catalog.json")?;
        if let Ok(bytes) = read(&file, INDEX_LIMIT)
            && let Ok(data) = Catalog::decode(&bytes, Some(&seed), true)
        {
            return Ok(data);
        }
        Ok(seed)
    }
    pub async fn refresh_catalog(&self, http: &Http) -> Result<Catalog> {
        self.refresh_catalog_with_cancel(http, &AtomicBool::new(false))
            .await
    }
    pub async fn refresh_catalog_with_cancel(
        &self,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<Catalog> {
        self.refresh_snapshot(self.cached_catalog()?, http, cancel)
            .await
    }
    pub async fn refresh_snapshot(
        &self,
        previous: Catalog,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<Catalog> {
        let mut previous = previous;
        let mut failures = Vec::new();
        let mut transport_offline = true;
        // Query the branch through Contents first. Raw CDN responses can lag
        // behind a branch update. Keep raw access for API quotas and outages.
        let api = format!(
            "https://api.github.com/repos/MarkZamore/LANMinecraft/contents/catalog.json?ref=pack-catalog&cache={}",
            Uuid::new_v4().simple()
        );
        for (name, url, seconds) in [("GitHub API", api, 5), ("GitHub Raw", fresh(INDEX), 10)] {
            check(cancel)?;
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(seconds),
                http.get(&url, INDEX_LIMIT * 2, cancel),
            )
            .await;
            check(cancel)?;
            let result = response
                .context("тайм-аут")
                .and_then(|r| r)
                .and_then(|raw| {
                    let bytes = if name == "GitHub API" {
                        contents(&raw)?
                    } else {
                        raw
                    };
                    let data = Catalog::decode(&bytes, Some(&previous), false)?;
                    Ok((data, sha(&bytes)))
                });
            match result {
                Ok((mut data, digest)) => {
                    data.online = true;
                    let state = if previous.packs == data.packs {
                        "состав и порядок не изменились"
                    } else {
                        "каталог обновлён"
                    };
                    data.refresh_status = format!(
                        "{name}, {state}, сборок {}, SHA256 {digest}",
                        data.packs.len()
                    );
                    if let Err(err) = self.save_catalog(&data) {
                        data.refresh_status
                            .push_str(&format!(", ошибка сохранения кеша: {err:#}"));
                    }
                    if !failures.is_empty() {
                        data.refresh_status
                            .push_str(&format!(", основной источник: {}", failures.join(", ")));
                    }
                    return Ok(data);
                }
                Err(err) => {
                    transport_offline &= matches!(
                        lm_io::HttpFailure::classify(&err),
                        Some(lm_io::HttpFailure::Transport)
                    ) || err.is::<tokio::time::error::Elapsed>();
                    failures.push(format!(
                        "{name}: {}",
                        format!("{err:#}").split('?').next().unwrap_or_default()
                    ));
                }
            }
        }
        previous.online = false;
        previous.transport_offline = transport_offline;
        previous.refresh_status = format!(
            "локальный кеш или встроенный каталог, {}",
            failures.join(", ")
        );
        Ok(previous)
    }
    fn cache(&self, source: &Source) -> Result<PathBuf> {
        self.library(&format!("{}.json", sha(source.key().as_bytes())))
    }
    fn seed_name(entry: &CatalogEntry) -> Result<String> {
        let id = entry.storage_id();
        ensure!(
            id.len() <= 80
                && id
                    .bytes()
                    .all(|v| v.is_ascii_alphanumeric() || b"-_".contains(&v))
        );
        Ok(format!("LibrarySeed/{id}.zip"))
    }
    fn seed_path(&self, entry: &CatalogEntry) -> Result<PathBuf> {
        under(
            self.assets
                .as_deref()
                .context("Ресурсы библиотеки отсутствуют")?,
            &Self::seed_name(entry)?,
        )
    }
    fn seed_card(&self, entry: &CatalogEntry) -> Result<Card> {
        if let Some(get) = self.embedded {
            return Card::decode(entry, get(&Self::seed_name(entry)?)?, None, None, None);
        }
        Card::decode(
            entry,
            &read(&self.seed_path(entry)?, LIMIT)?,
            None,
            None,
            None,
        )
    }
    fn cached_bundle(&self, entry: &CatalogEntry) -> Result<(Card, Option<PreviewStamp>)> {
        let mut src = entry.source.clone();
        if !self.cache(&src)?.exists()
            && entry.storage_id() == "terrafirma-rebirth"
            && eq(&src.key(), "MarkZamore/TerraFirma-Rebirth-2/pack-latest")
        {
            src.repo = "TerraFirma-Rebirth".into();
        }
        let cache: Cache = load(&self.cache(&src)?, 3 * LIMIT)?;
        ensure!(entry.accepts_id(&cache.entry.id) && eq(&cache.entry.source.key(), &src.key()));
        let bytes = STANDARD.decode(&cache.bundle)?;
        // Library metadata may predate the current installation schema. It
        // authorizes only the matching card, never a launch or file change.
        let header: PreviewHeader = parse(cache.manifest.as_bytes())?;
        let rev = &header.revision;
        ensure!(
            !rev.is_empty() && rev == &header.library.revision && header.library.matches(&bytes)
        );
        let count = header
            .mod_count
            .as_u64()
            .and_then(|n| usize::try_from(n).ok());
        let card = Card::decode(entry, &bytes, Some(rev), count, self.seed_path(entry).ok())?;
        let stamp = cache.entry.same_card(entry).then(|| PreviewStamp {
            entry: cache.entry,
            manifest_digest: sha(cache.manifest.as_bytes()),
        });
        Ok((card, stamp))
    }
    pub fn cached_preview(&self, entry: &CatalogEntry) -> Result<(Card, Option<PreviewStamp>)> {
        self.cached_bundle(entry)
            .or_else(|_| self.seed_card(entry).map(|card| (card, None)))
    }
    pub fn cached_card(&self, entry: &CatalogEntry) -> Result<Card> {
        self.cached_preview(entry).map(|(card, _)| card)
    }
    pub async fn card(&self, entry: &CatalogEntry, http: &Http) -> Result<Card> {
        self.card_with_cancel(entry, http, &AtomicBool::new(false))
            .await
    }
    pub async fn card_with_cancel(
        &self,
        entry: &CatalogEntry,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<Card> {
        self.refresh_card(entry, http, cancel, None)
            .await?
            .context("Нет карточки")
    }
    pub async fn refresh_card(
        &self,
        entry: &CatalogEntry,
        http: &Http,
        cancel: &AtomicBool,
        shown: Option<&PreviewStamp>,
    ) -> Result<Option<Card>> {
        let result = async {
            let (raw, manifest) = self.startup_manifest(&entry.source, http, cancel).await?;
            let bundle = manifest.library.as_ref().context("Нет карточки")?;
            bundle.validate(&manifest.revision)?;
            if shown.is_some_and(|stamp| stamp.matches(entry, &raw)) {
                return Ok(None);
            }
            let path = self.cache(&entry.source)?;
            let cached = load::<Cache>(&path, 3 * LIMIT)
                .ok()
                .and_then(|c| STANDARD.decode(c.bundle).ok())
                .filter(|bytes| bundle.matches(bytes));
            let bytes = match cached {
                Some(bytes) => bytes,
                None => {
                    http.get(&entry.source.url(&bundle.name)?, LIMIT, cancel)
                        .await?
                }
            };
            let card = Card::verified(entry, &manifest, &bytes)?;
            check(cancel)?;
            self.save_bundle(entry, raw, bytes)?;
            Ok(Some(card))
        }
        .await;
        check(cancel)?;
        result.or_else(|error: anyhow::Error| self.cached_card(entry).map(Some).map_err(|_| error))
    }
    pub fn source(&self, catalog: &Catalog, path: &str) -> Result<Option<Source>> {
        if catalog.retired(path) {
            return Ok(None);
        }
        let active = catalog.find(path);
        let marker = under(&self.pack(path)?, MARKER)?;
        if !marker.try_exists()? {
            return Ok(active.map(|e| e.source.clone()));
        }
        let Ok(data) = load::<Value>(&marker, 64 * 1024) else {
            return Ok(None);
        };
        let Ok(source) = serde_json::from_value::<Source>(data.clone()) else {
            return Ok(None);
        };
        if data["schemaVersion"] != 1 || source.validate().is_err() {
            return Ok(None);
        }
        if let Some(entry) = active
            && (entry
                .legacy_sources
                .iter()
                .any(|s| eq(&s.key(), &source.key()))
                || catalog.source_history.iter().any(|s| {
                    entry.accepts_id(&s.id)
                        && eq(&s.relative_path, path)
                        && eq(&s.source.key(), &source.key())
                })
                || (entry.storage_id() == "all-the-mods-10"
                    && eq(&entry.source.owner, &source.owner)
                    && !eq(&entry.source.repo, &source.repo))
                || (entry.storage_id() == "terrafirma-rebirth"
                    && eq(&source.key(), "MarkZamore/TerraFirma-Rebirth/pack-latest")))
        {
            return Ok(Some(entry.source.clone()));
        }
        Ok(Some(source))
    }
    pub fn builds(&self, catalog: &Catalog, membership: &Membership) -> Result<Vec<Build>> {
        let root = self.dir("Packs")?;
        let mut builds = Vec::new();
        if root.is_dir() {
            for item in fs::read_dir(root)? {
                let item = item?;
                let name = item.file_name().to_string_lossy().into_owned();
                if folder(&name).is_err()
                    || name.starts_with('.')
                    || !item.file_type()?.is_dir()
                    || ordinary(&item.path()).is_err()
                    || contains(&membership.hidden_pack_relative_paths, &name)
                {
                    continue;
                }
                let dir = item.path();
                let has = dir.join(DESCRIPTOR).is_file();
                if !(has || dir.join("mods").is_dir())
                    || (catalog.retired(&name) && (!has || !dir.join(RECEIPT).is_file()))
                {
                    continue;
                }
                if catalog.find(&name).is_some()
                    && membership.added_pack_relative_paths.is_some()
                    && !membership.contains(&name)
                {
                    continue;
                }
                let display = catalog
                    .find(&name)
                    .map_or_else(|| name.clone(), |e| e.relative_path.clone());
                builds.push(Build {
                    name: display,
                    relative_path: name.clone(),
                    installed: true,
                    personal: catalog.personal(&name),
                });
            }
        }
        for entry in &catalog.packs {
            let name = &entry.relative_path;
            if (membership.contains(name)
                || (membership.added_pack_relative_paths.is_none()
                    && eq(name, &membership.client_relative_path)
                    && !contains(&membership.hidden_pack_relative_paths, name)))
                && !builds.iter().any(|b| eq(name, &b.relative_path))
            {
                builds.push(Build {
                    name: format!("{name}*"),
                    relative_path: name.clone(),
                    installed: false,
                    personal: false,
                });
            }
        }
        builds.sort_by(|a, b| compare(&a.name, &b.name));
        Ok(builds)
    }
}

#[test]
fn preview_reuse_requires_identical_source_metadata_and_manifest() -> Result<()> {
    let mut entry = Catalog::seed()?.packs.remove(0);
    let proof = PreviewStamp {
        entry: entry.clone(),
        manifest_digest: sha(b"first"),
    };
    assert!(proof.matches(&entry, "first"));
    assert!(!proof.matches(&entry, "changed"));
    entry.library_group = Some("Другая группа".into());
    // The launcher applies group changes directly even without a new bundle.
    assert!(proof.matches(&entry, "first"));
    entry.requirements_level = Some(
        if entry.requirements_level.as_deref() == Some("low") {
            "high"
        } else {
            "low"
        }
        .into(),
    );
    assert!(!proof.matches(&entry, "first"));
    entry = proof.entry.clone();
    entry.source.repo.push_str("-new");
    assert!(!proof.matches(&entry, "first"));
    Ok(())
}

#[test]
fn contents_checks_encoding_length_and_replaces_offline_catalog() -> Result<()> {
    let old = Catalog::seed()?;
    let empty = br#"{"schemaVersion":1,"packs":[]}"#;
    let raw = STANDARD.encode(empty);
    let response = |size: usize| {
        serde_json::to_vec(&json!({"size":size,"encoding":"base64","content":format!("{raw}\n")}))
            .unwrap()
    };
    assert!(contents(&response(0)).is_err());
    assert!(contents(b"{}").is_err());
    let next = Catalog::decode(&contents(&response(empty.len()))?, Some(&old), false)?;
    assert!(next.packs.is_empty() && next.effective_sources.is_empty());
    let recovered = Catalog::decode(SEED, Some(&next), false)?;
    assert_eq!(recovered.packs, old.packs);
    Ok(())
}
