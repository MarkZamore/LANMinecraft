use super::*;
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Card {
    pub name: String,
    pub version_label: String,
    pub description: String,
    pub summary: String,
    pub mods_title: String,
    pub requirements: String,
    pub display_mod_count: usize,
    pub mod_count: usize,
    #[serde(skip)]
    pub preview: Vec<u8>,
    #[serde(skip)]
    pub mods: Vec<ModNode>,
    #[serde(skip)]
    pub libraries: Vec<ModNode>,
    #[serde(skip)]
    pub groups: Vec<Group>,
}
#[derive(Debug, Clone)]
pub struct ModNode {
    pub id: String,
    pub name: String,
    pub version: String,
    pub website_url: Option<String>,
    pub children: Vec<ModNode>,
}
#[derive(Debug, Clone)]
pub struct Group {
    pub title: String,
    pub mods: Vec<ModNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    name: String,
    #[serde(default)]
    version: String,
    website_url: Option<String>,
    website_available: Option<bool>,
    parent_id: Option<String>,
    #[serde(default)]
    is_library: bool,
    is_loaded_mod: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Section {
    title: String,
    mod_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    schema_version: u32,
    id: String,
    relative_path: String,
    name: String,
    minecraft_version: String,
    loader: Option<String>,
    #[serde(default)]
    revision: String,
    #[serde(default)]
    summary: String,
    description: String,
    mods_title: Option<String>,
    visible_mod_ids: Option<Vec<String>>,
    base_mod_ids: Option<Vec<String>>,
    mod_count_scope: Option<String>,
    mod_groups: Option<Vec<Section>>,
    #[serde(default)]
    mods: Vec<Row>,
}

pub fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    use windows_sys::Win32::Globalization::{CompareStringEx, NORM_IGNORECASE};
    if let Some(result) = collate::icu(a, b) {
        return result;
    }
    let left: Vec<u16> = a.encode_utf16().collect();
    let right: Vec<u16> = b.encode_utf16().collect();
    // SAFETY: The API uses the supplied counted UTF-16 slices and user locale.
    let order = unsafe {
        CompareStringEx(
            std::ptr::null(),
            NORM_IGNORECASE,
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    if order == 0 {
        a.to_lowercase().cmp(&b.to_lowercase())
    } else {
        order.cmp(&2)
    }
}
impl Bundle {
    pub(super) fn validate(&self, revision: &str) -> Result<()> {
        ensure!(
            self.revision == revision
                && valid_hex(&self.sha256)
                && (1..=LIMIT).contains(&self.size_bytes)
                && self.name == format!("library-{}.zip", self.sha256.to_ascii_lowercase()),
            "Неверная ревизия карточки"
        );
        Ok(())
    }
    pub(super) fn matches(&self, bytes: &[u8]) -> bool {
        self.size_bytes == bytes.len() as u64 && sha(bytes).eq_ignore_ascii_case(&self.sha256)
    }
}
impl Card {
    pub(crate) fn verified(entry: &CatalogEntry, m: &Manifest, bytes: &[u8]) -> Result<Self> {
        let b = m.library.as_ref().context("Отсутствует карточка")?;
        b.validate(&m.revision)?;
        ensure!(b.matches(bytes), "Повреждено описание сборки");
        Self::decode(entry, bytes, Some(&m.revision), m.mod_count, None)
    }
    pub(crate) fn decode(
        entry: &CatalogEntry,
        bytes: &[u8],
        revision: Option<&str>,
        published: Option<usize>,
        seed: Option<PathBuf>,
    ) -> Result<Self> {
        ensure!(bytes.len() <= LIMIT as usize);
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
        ensure!(zip.len() == 2);
        let mut extract = |name: &str| -> Result<Vec<u8>> {
            let f = zip.by_name(name)?;
            ensure!(f.size() <= LIMIT && f.is_file());
            let mut data = Vec::new();
            f.take(LIMIT + 1).read_to_end(&mut data)?;
            ensure!(data.len() <= LIMIT as usize);
            Ok(data)
        };
        let mut c: Content = parse(&extract("library.json")?)?;
        if c.mods
            .iter()
            .any(|item| item.website_url.is_none() && item.website_available != Some(false))
            && let Some(path) = seed
            && let Ok(seed) = read_seed(&path)
            && entry.accepts_id(&seed.id)
        {
            let pages: HashMap<_, _> = seed
                .mods
                .into_iter()
                .filter(|m| m.website_available != Some(false))
                .filter_map(|m| Some((m.id, m.website_url?)))
                .collect();
            for item in &mut c.mods {
                if item.website_url.is_none() && item.website_available != Some(false) {
                    item.website_url = pages.get(&item.id).cloned();
                }
            }
        }
        let preview = extract("preview.jpg")?;
        ensure!(
            preview.starts_with(&[0xff, 0xd8]) || preview.starts_with(b"\x89PNG"),
            "Повреждено изображение"
        );
        if entry.storage_id() == "terrafirma-rebirth"
            && entry.relative_path == "TerraFirma Rebirth 2"
            && c.relative_path == "TerraFirma Rebirth"
        {
            if c.name == c.relative_path {
                c.name.clone_from(&entry.relative_path)
            }
            c.relative_path.clone_from(&entry.relative_path);
        }
        ensure!(
            c.schema_version == 1
                && entry.accepts_id(&c.id)
                && (eq(&c.relative_path, &entry.relative_path)
                    || contains(&entry.legacy_relative_paths, &c.relative_path))
                && revision.is_none_or(|v| v == c.revision)
                && !c.name.trim().is_empty()
                && c.name.encode_utf16().count() <= 120
                && !c.minecraft_version.trim().is_empty()
                && !c.description.trim().is_empty()
                && c.description.encode_utf16().count() <= 32000
                && c.summary.encode_utf16().count() <= 1000
                && c.mods.len() <= 10000,
            "Неверное описание сборки {}",
            entry.id
        );
        let title = c.mods_title.unwrap_or_else(|| "Моды".into());
        ensure!(!title.trim().is_empty() && title.encode_utf16().count() <= 120);
        let mut index = HashMap::new();
        for item in &c.mods {
            ensure!(
                !item.id.trim().is_empty()
                    && !item.name.trim().is_empty()
                    && item.name.encode_utf16().count() <= 256
                    && index.insert(&item.id, item).is_none(),
                "Некорректный список модов"
            );
            if let Some(raw) = &item.website_url {
                let url = Url::parse(raw)?;
                ensure!(
                    raw.len() <= 2048
                        && url.scheme() == "https"
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                );
            }
        }
        let mut excluded = HashSet::new();
        for id in c.base_mod_ids.as_deref().unwrap_or_default() {
            ensure!(!id.trim().is_empty() && excluded.insert(id) && excluded.len() <= 10000);
        }
        let mut visible = HashSet::new();
        for id in c.visible_mod_ids.as_deref().unwrap_or_default() {
            ensure!(
                !excluded.contains(id)
                    && visible.insert(id)
                    && index
                        .get(id)
                        .is_some_and(|m| !m.is_library && m.is_loaded_mod != Some(false))
            );
        }
        let shown = |id: &String| c.visible_mod_ids.is_none() || visible.contains(id);
        let mut children: HashMap<&String, Vec<&Row>> = HashMap::new();
        let mut roots = vec![];
        let mut libs = vec![];
        for item in &c.mods {
            let mut parent = item.parent_id.as_ref();
            let mut depth = 1;
            while let Some(id) = parent {
                depth += 1;
                let owner = index.get(id).context("Неизвестный родитель аддона")?;
                ensure!(
                    depth <= 16 && !owner.is_library,
                    "Цикл или слишком глубокое дерево модов"
                );
                parent = owner.parent_id.as_ref()
            }
            if !shown(&item.id) {
                continue;
            }
            if item.is_library {
                libs.push(node(item, &HashMap::new()));
            } else if let Some(parent) = item.parent_id.as_ref().filter(|id| shown(id)) {
                children.entry(parent).or_default().push(item);
            } else {
                roots.push(item)
            }
        }
        for items in children.values_mut() {
            items.sort_by(|a, b| compare(&a.name, &b.name));
        }
        roots.sort_by(|a, b| compare(&a.name, &b.name));
        let mods: Vec<_> = roots.iter().map(|m| node(m, &children)).collect();
        let libraries = group_libraries(libs);
        let mut groups = vec![];
        if let Some(sections) = c.mod_groups {
            ensure!(sections.len() <= 100);
            let mut used = HashSet::new();
            let mut names = HashSet::new();
            for section in sections {
                ensure!(
                    !section.title.trim().is_empty()
                        && section.title.encode_utf16().count() <= 120
                        && names.insert(section.title.clone())
                );
                let mut ids = HashSet::new();
                for id in section.mod_ids {
                    ensure!(
                        used.insert(id.clone()) && ids.insert(id),
                        "Мод указан в нескольких группах."
                    );
                }
                let matched: Vec<_> = mods
                    .iter()
                    .filter(|m| ids.contains(&m.id))
                    .cloned()
                    .collect();
                ensure!(matched.len() == ids.len(), "Неизвестный мод в группе");
                if !matched.is_empty() {
                    groups.push(Group {
                        title: section.title,
                        mods: matched,
                    });
                }
            }
            ensure!(used.len() == mods.len(), "Неполная группировка модов.");
        }
        let all = match c.mod_count_scope.as_deref() {
            None | Some("visible") => false,
            Some("all") => true,
            _ => bail!("Неверный способ подсчёта модов"),
        };
        let display_mod_count = c
            .mods
            .iter()
            .filter(|m| !m.is_library && (all || shown(&m.id)))
            .count();
        let mod_count = c
            .mods
            .iter()
            .filter(|m| m.is_loaded_mod != Some(false))
            .count();
        let mut version_label = format!("Minecraft {}", c.minecraft_version);
        let loader = match c.loader.unwrap_or_default().to_lowercase().as_str() {
            "forge" => " Forge",
            "neoforge" => " NeoForge",
            "fabric" => " Fabric",
            "legacyfabric" => " Legacy Fabric",
            "quilt" => " Quilt",
            _ => "",
        };
        let word = match (display_mod_count % 100, display_mod_count % 10) {
            (11..=14, _) => "модов",
            (_, 1) => "мод",
            (_, 2..=4) => "мода",
            _ => "модов",
        };
        version_label.push_str(&format!("{loader} ({display_mod_count} {word})"));
        let requirements = entry.requirements_level.clone().unwrap_or_else(|| {
            let n = published.unwrap_or(mod_count);
            let old = c
                .minecraft_version
                .strip_prefix("1.")
                .and_then(|s| s.split('.').next()?.parse::<u32>().ok())
                .is_some_and(|v| v < 13);
            let calendar = c
                .minecraft_version
                .split('.')
                .next()
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|v| v >= 26);
            let heap = (if old { 1.0 } else { 2.0 } + n as f64 * 9.383 / 1024.0).round();
            if n >= 350 || heap >= 7.0 {
                "high"
            } else if calendar || heap >= 4.0 {
                "medium"
            } else {
                "low"
            }
            .to_string()
        });
        Ok(Self {
            name: c.name,
            version_label,
            description: c
                .description
                .lines()
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" "),
            summary: c.summary,
            mods_title: title,
            requirements,
            display_mod_count,
            mod_count,
            preview,
            mods,
            libraries,
            groups,
        })
    }
}
fn read_seed(path: &Path) -> Result<Content> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(read(path, LIMIT)?))?;
    let mut bytes = Vec::new();
    zip.by_name("library.json")?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT);
    parse(&bytes)
}
fn node(row: &Row, children: &HashMap<&String, Vec<&Row>>) -> ModNode {
    ModNode {
        id: row.id.clone(),
        name: row.name.clone(),
        version: row.version.clone(),
        website_url: row
            .website_url
            .clone()
            .filter(|_| row.website_available != Some(false)),
        children: children
            .get(&row.id)
            .into_iter()
            .flatten()
            .map(|m| node(m, children))
            .collect(),
    }
}
fn group_libraries(mut libs: Vec<ModNode>) -> Vec<ModNode> {
    libs.sort_by(|a, b| compare(&a.name, &b.name));
    let mut result = vec![];
    let mut projects: BTreeMap<String, Vec<ModNode>> = BTreeMap::new();
    for n in libs {
        if let Some(link) = &n.website_url {
            projects.entry(link.clone()).or_default().push(n);
        } else {
            result.push(n);
        }
    }
    let key = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_uppercase()
    };
    for (url, mut modules) in projects {
        if modules.len() == 1 {
            result.append(&mut modules);
            continue;
        }
        let label = url
            .split('/')
            .rev()
            .find(|p| p.starts_with(char::is_alphabetic))
            .unwrap_or(&url)
            .to_string();
        let project = key(&label);
        let unique = |by_name: bool| {
            let mut matches = modules
                .iter()
                .enumerate()
                .filter(|(_, m)| key(if by_name { &m.name } else { &m.id }) == project);
            let (index, _) = matches.next()?;
            matches.next().is_none().then_some(index)
        };
        let mut root = if let Some(i) = unique(true).or_else(|| unique(false)) {
            modules.remove(i)
        } else {
            ModNode {
                id: url.clone(),
                name: label,
                version: String::new(),
                website_url: Some(url),
                children: vec![],
            }
        };
        root.children = modules;
        result.push(root);
    }
    result.sort_by(|a, b| compare(&a.name, &b.name));
    result
}
