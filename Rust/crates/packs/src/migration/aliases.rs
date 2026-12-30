//! Data compatibility for the one pre-catalog rename in 558. No pack is
//! added to the library, and no content or game rules are selected here.
use super::*;
#[cfg(test)]
mod tests;

const OLD: &str = "TerraFirma Rebirth";
const NEW: &str = "TerraFirma Rebirth 2";
const DIRECTORIES: [&str; 5] = [
    "Packs",
    "Personal/Instances",
    "Worlds",
    "Launcher/PackRuntimes",
    "Launcher/Runtimes",
];
const PENDING_RENAME: &str = "Personal/.terrafirma-rename.pending";
// 558 keeps Personal/PackRenames. Its generic journals use SHA256 filenames.
const LINK_RECOVERY: &str = "Personal/PackRenames/terrafirma-saves.json";
const SETTINGS: &str = "Personal/settings.json";
const RUNTIME: &str = ".portable-runtime.json";
const MAX_METADATA: u64 = 64 << 20;

fn is_name(s: &str, expected: &str) -> bool {
    eq(s.trim().trim_matches(['/', '\\']), expected)
}

fn rename(v: &mut Value) {
    if v.as_str().is_some_and(|s| is_name(s, OLD)) {
        *v = json!(NEW);
    }
}

fn settings(doc: &mut Value) -> Result<bool> {
    let fields = doc.as_object_mut().context("Неверный формат настроек")?;
    if fields.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("schemaVersion")
            && v.as_u64()
                .is_some_and(|n| n > u64::from(lm_io::PORTABLE_FORMAT))
    }) {
        return Ok(false);
    }
    let mut seen = HashSet::new();
    for (k, value) in fields {
        let key = k.to_ascii_lowercase();
        match key.as_str() {
            "schemaversion" => ensure!(value.as_u64().is_some(), "Неверная версия настроек"),
            "clientrelativepath" => rename(value),
            "addedpackrelativepaths" | "hiddenpackrelativepaths" => {
                if let Some(names) = value.as_array_mut() {
                    names.iter_mut().for_each(rename);
                }
            }
            "memorybypack" => {
                if let Some(map) = value.as_object_mut() {
                    let old: Vec<_> = map.keys().filter(|s| is_name(s, OLD)).cloned().collect();
                    for name in old {
                        let v = map.remove(&name).unwrap();
                        if !map.keys().any(|s| is_name(s, NEW)) {
                            map.insert(NEW.into(), v);
                        }
                    }
                }
            }
            "selectedworldrelativepath" => {
                if let Some(s) = value.as_str()
                    && let Some(i) = s.find(['/', '\\'])
                    && eq(&s[..i], OLD)
                {
                    *value = json!(format!("{NEW}{}", &s[i..]));
                }
            }
            _ => continue,
        }
        ensure!(seen.insert(key), "Повторяющееся поле {k}");
    }
    Ok(true)
}

fn source(doc: &mut Value) {
    if [
        ("owner", "MarkZamore"),
        ("repo", "TerraFirma-Rebirth"),
        ("tag", "pack-latest"),
    ]
    .into_iter()
    .all(|(k, expected)| doc[k].as_str().is_some_and(|v| eq(v, expected)))
    {
        doc["repo"] = json!("TerraFirma-Rebirth-2");
    }
}

fn runtime_path(value: &str) -> Option<String> {
    for folder in ["Runtimes", "PackRuntimes"] {
        for sep in ['/', '\\'] {
            let prefix = format!("{folder}{sep}{OLD}{sep}");
            if value.get(..prefix.len()).is_some_and(|v| eq(v, &prefix)) {
                return Some(format!("{folder}{sep}{NEW}{sep}{}", &value[prefix.len()..]));
            }
        }
    }
    None
}

fn runtime(doc: &mut Value) -> Result<()> {
    for k in ["javaPathRelativePath", "clientJarRelativePath"] {
        if let Some(new) = doc[k].as_str().and_then(runtime_path) {
            doc[k] = json!(new);
        }
    }
    if let Some(files) = doc.get_mut("files").and_then(Value::as_object_mut) {
        let key = |s: &str| s.replace('\\', "/").to_uppercase();
        let mut names: HashSet<_> = files.keys().map(|s| key(s)).collect();
        let changes: Vec<_> = files
            .keys()
            .filter_map(|s| runtime_path(s).map(|new| (s.clone(), new)))
            .collect();
        for (old, new) in changes {
            ensure!(
                names.insert(key(&new)),
                "Конфликт путей runtime при переименовании сборки."
            );
            let v = files.remove(&old).unwrap();
            files.insert(new, v);
        }
    }
    Ok(())
}

struct Edit {
    path: PathBuf,
    original: Vec<u8>,
    content: Vec<u8>,
}

impl Edit {
    fn plan(path: PathBuf, change: impl FnOnce(&mut Value) -> Result<()>) -> Result<Option<Self>> {
        if !ordinary(&path)? {
            return Ok(None);
        }
        let original = read(&path, MAX_METADATA)?;
        let doc: Value = parse(&original).with_context(|| path.display().to_string())?;
        ensure!(doc.is_object(), "Не удалось прочесть {}", path.display());
        let mut updated = doc.clone();
        change(&mut updated)?;
        if updated == doc {
            return Ok(None);
        }
        let content = serde_json::to_vec_pretty(&updated)?;
        Ok(Some(Self {
            path,
            original,
            content,
        }))
    }
    fn backup(&self, mc: &Path) -> Result<()> {
        let dir = under(mc, &format!("Personal/Backups/PackRenames/{NEW}"))?;
        let target = safe_join(&dir, self.path.strip_prefix(mc)?)?;
        if !ordinary(&target)? {
            write_atomic(&target, &self.original)?;
        } else {
            ensure!(target.is_file(), "Путь резервной копии занят.");
        }
        Ok(())
    }
    fn apply(self, mc: &Path, moves: &[(PathBuf, PathBuf)]) -> Result<()> {
        let target = moves
            .iter()
            .find_map(|(from, to)| {
                self.path
                    .strip_prefix(from)
                    .ok()
                    .map(|suffix| to.join(suffix))
            })
            .unwrap_or(self.path);
        let target = safe_join(mc, target.strip_prefix(mc)?)?;
        ensure!(
            read(&target, MAX_METADATA)? == self.original,
            "Данные изменились во время переименования: {}",
            target.display()
        );
        write_atomic(&target, &self.content)
    }
}

fn collect_worlds(root: &Path, flat: bool, edits: &mut Vec<Edit>) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    for item in fs::read_dir(root)? {
        let world = item?.path();
        if directory_link(&world) || !world.is_dir() || !under(&world, "level.dat")?.is_file() {
            continue;
        }
        let edit = Edit::plan(under(&world, lm_worlds::METADATA)?, |doc| {
            if doc["buildRelativePath"]
                .as_str()
                .is_some_and(|v| is_name(v, OLD))
            {
                doc["buildRelativePath"] = json!(NEW);
                doc["buildName"] = json!(NEW);
            }
            Ok(())
        });
        // A damaged flat world cannot be attributed to this installation.
        if flat && !matches!(edit, Ok(Some(_))) {
            continue;
        }
        edits.extend(edit?);
        let lock = under(&world, "session.lock")?;
        if lock.exists() {
            File::options()
                .read(true)
                .share_mode(0)
                .open(lock)
                .context("Закройте мир перед переименованием сборки.")?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    // Only direct children of saves are supported by the historical layout.
    child: Option<String>,
    suffix: String,
}

fn link_target(path: &Path) -> Result<String> {
    let raw = fs::read_link(path)?;
    let absolute = std::path::absolute(path.parent().unwrap().join(raw))?;
    Ok(absolute
        .to_str()
        .context("Некорректная ссылка сохранений")?
        .trim_start_matches(r"\\?\")
        .trim_end_matches('\\')
        .replace('\\', "/"))
}

fn slash(path: &Path) -> Result<String> {
    Ok(path
        .to_str()
        .context("Недопустимый путь")?
        .trim_start_matches(r"\\?\")
        .replace('\\', "/"))
}

impl Link {
    fn paths(&self, lib: &Library) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let mut path = lib.instance(NEW)?.join("saves");
        if let Some(leaf) = &self.child {
            ensure!(segment(leaf) && ordinary(&path)? && path.is_dir());
            path.push(leaf);
        } else {
            ensure!(self.suffix.is_empty());
        }
        let world = |name: &str| {
            let root = lib.dir(&format!("Worlds/{name}"))?;
            if self.suffix.is_empty() {
                Ok(root)
            } else {
                under(&root, &self.suffix)
            }
        };
        Ok((path, world(OLD)?, world(NEW)?))
    }
    fn repair(&self, lib: &Library) -> Result<()> {
        let (path, old, new) = self.paths(lib)?;
        ensure!(path.parent().unwrap().is_dir());
        if directory_link(&path) {
            let current = link_target(&path)?;
            if eq(&current, &slash(&new)?) {
                return Ok(());
            }
            ensure!(eq(&current, &slash(&old)?), "Ссылка сохранений изменилась.");
        } else {
            ensure!(!ordinary(&path)?, "Путь сохранений занят.");
        }
        fs::create_dir_all(&new)?;
        // Retain the mapping if interrupted between unlink and recreation.
        let journal = lib.dir(LINK_RECOVERY)?;
        save(&journal, self)?;
        if directory_link(&path) {
            ensure!(eq(&link_target(&path)?, &slash(&old)?));
            fs::remove_dir(&path)?;
        }
        junction::create(&new, &path)?;
        ensure!(eq(&link_target(&path)?, &slash(&new)?));
        fs::remove_file(journal)?;
        Ok(())
    }
}

fn plan_saves(lib: &Library, instance: &Path, edits: &mut Vec<Edit>) -> Result<Vec<Link>> {
    let saves = instance.join("saves");
    let old = lib.dir(&format!("Worlds/{OLD}"))?;
    let new = lib.dir(&format!("Worlds/{NEW}"))?;
    let whole = Link {
        child: None,
        suffix: String::new(),
    };
    if directory_link(&saves) {
        expected_saves(&saves, &old, &new)?;
        return Ok(if eq(&link_target(&saves)?, &slash(&old)?) {
            vec![whole]
        } else {
            vec![]
        });
    }
    if !ordinary(&saves)? {
        return Ok(if old.is_dir() || new.is_dir() {
            vec![whole]
        } else {
            vec![]
        });
    }
    ensure!(saves.is_dir(), "Путь saves занят файлом.");
    collect_worlds(&saves, false, edits)?;
    let mut links = vec![];
    let original = slash(&old)?;
    for item in fs::read_dir(&saves)? {
        let item = item?;
        if !directory_link(&item.path()) {
            continue;
        }
        let target = link_target(&item.path())?;
        let Some(prefix) = target.get(..original.len()) else {
            continue;
        };
        let rest = &target[original.len()..];
        if !eq(prefix, &original) || !(rest.is_empty() || rest.starts_with('/')) {
            continue;
        }
        let suffix = rest.trim_start_matches('/').to_owned();
        if !suffix.is_empty() {
            under(&old, &suffix)?;
            under(&new, &suffix)?;
        }
        let leaf = item
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Некорректное имя мира"))?;
        ensure!(segment(&leaf));
        links.push(Link {
            child: Some(leaf),
            suffix,
        });
    }
    Ok(links)
}

impl Library {
    /// Run before loading settings, even with an empty or offline catalog.
    pub fn migrate_legacy_aliases(&self) -> Result<()> {
        let journal = self.dir(PENDING_RENAME)?;
        let pending = ordinary(&journal)?;
        let roots = DIRECTORIES
            .iter()
            .map(|r| self.dir(r))
            .collect::<Result<Vec<_>>>()?;
        let has_old = roots
            .iter()
            .any(|r| fs::symlink_metadata(r.join(OLD)).is_ok());
        let mut future = false;
        let edit = Edit::plan(self.dir(SETTINGS)?, |doc| {
            future = !settings(doc)?;
            Ok(())
        });
        if future || (!pending && !has_old && !matches!(edit, Ok(Some(_)))) {
            return Ok(());
        }
        let settings = edit?;
        let _migration = Lease::new(&self.dir("Personal/.terrafirma-rename.lock")?)?;
        let _shared = Lease::new(&self.dir("Launcher/.shared-runtime.lock")?)?;
        let _old = self.lease(OLD)?;
        let _new = self.lease(NEW)?;
        self.stopped(OLD)?;
        self.stopped(NEW)?;
        if pending {
            let data = read(&journal, 1024)?;
            ensure!(
                std::str::from_utf8(&data)?
                    .trim_start_matches('\u{feff}')
                    .trim()
                    == NEW,
                "Неизвестный журнал переименования сборки."
            );
        }
        let mut edits = vec![];
        let mut moves = vec![];
        let mut links = vec![];
        for (idx, root) in roots.iter().enumerate() {
            let from = under(root, OLD)?;
            let to = under(root, NEW)?;
            let (a, b) = (ordinary(&from)?, ordinary(&to)?);
            ensure!(
                !(a && b) && (!a || from.is_dir()) && (!b || to.is_dir()),
                "Не удалось переименовать {OLD}: папки со старым и новым именем конфликтуют. Файлы сохранены."
            );
            if !a && !b {
                continue;
            }
            let current = if a { &from } else { &to };
            match idx {
                0 => edits.extend(Edit::plan(under(current, MARKER)?, |doc| {
                    source(doc);
                    Ok(())
                })?),
                1 => {
                    edits.extend(Edit::plan(under(current, INSTANCE)?, |doc| {
                        if let Some(v) = doc.get_mut("packRelativePath") {
                            rename(v);
                        }
                        Ok(())
                    })?);
                    links = plan_saves(self, current, &mut edits)?;
                }
                2 => collect_worlds(current, false, &mut edits)?,
                _ => edits.extend(Edit::plan(under(current, RUNTIME)?, runtime)?),
            }
            if a {
                moves.push((from, to));
            }
        }
        collect_worlds(&self.dir("Worlds")?, true, &mut edits)?;
        let recovery = self.dir(LINK_RECOVERY)?;
        let interrupted = ordinary(&recovery)?;
        if interrupted {
            ensure!(pending, "Нет журнала для восстановления ссылки.");
            let link: Link = load(&recovery, 8192)?;
            link.paths(self)?;
            links.retain(|l| l != &link);
            links.insert(0, link);
        }
        for edit in edits.iter().chain(&settings) {
            edit.backup(&self.minecraft)?;
        }
        if !pending {
            write_atomic(&journal, NEW.as_bytes())?;
        }
        for (from, to) in &moves {
            ensure!(ordinary(from)? && !ordinary(to)?);
            fs::rename(from, to)?;
        }
        for edit in edits {
            edit.apply(&self.minecraft, &moves)?;
        }
        for link in links {
            link.repair(self)?;
        }
        if interrupted && ordinary(&recovery)? {
            fs::remove_file(recovery)?;
        }
        if let Some(edit) = settings {
            edit.apply(&self.minecraft, &moves)?;
        }
        fs::remove_file(journal)?;
        Ok(())
    }
}
