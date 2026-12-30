use super::*;
use std::os::windows::fs::OpenOptionsExt;
mod aliases;

const ROOTS: [&str; 6] = [
    "Packs",
    "Personal/Instances",
    "Worlds",
    "Launcher/Runtimes",
    "Personal/PackConflicts",
    "Launcher/PackRuntimes",
];
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    schema_version: u32,
    id: String,
    old: String,
    new: String,
    saves_junction: bool,
    roots: Vec<usize>,
}

// read_link queries the reparse record even if its target has just moved.
fn expected_saves(link: &Path, old: &Path, new: &Path) -> Result<()> {
    let target = fs::read_link(link)?;
    let text = |p: &Path| {
        p.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_uppercase()
    };
    ensure!(
        text(&target) == text(old) || text(&target) == text(new),
        "Посторонняя ссылка saves."
    );
    Ok(())
}

fn rekey(settings: &mut Value, old: &str, new: &str) -> Result<bool> {
    let before = settings.clone();
    let selected = settings["clientRelativePath"]
        .as_str()
        .is_some_and(|s| eq(s, old));
    if selected {
        settings["clientRelativePath"] = json!(new);
    }
    for k in ["addedPackRelativePaths", "hiddenPackRelativePaths"] {
        if let Some(list) = settings.get_mut(k).and_then(Value::as_array_mut) {
            let mut seen = HashSet::new();
            for v in &mut *list {
                if v.as_str().is_some_and(|s| eq(s, old)) {
                    *v = json!(new);
                }
            }
            list.retain(|v| v.as_str().is_none_or(|s| seen.insert(s.to_uppercase())));
        }
    }
    if selected
        && !settings["hiddenPackRelativePaths"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str().is_some_and(|s| eq(s, new))))
        && let Some(list) = settings
            .get_mut("addedPackRelativePaths")
            .and_then(Value::as_array_mut)
        && !list.iter().any(|v| v.as_str().is_some_and(|s| eq(s, new)))
    {
        list.push(json!(new));
    }
    if let Some(memory) = settings
        .get_mut("memoryByPack")
        .and_then(Value::as_object_mut)
        && let Some(old_key) = memory.keys().find(|s| eq(s, old)).cloned()
    {
        let value = memory.remove(&old_key).unwrap();
        if let Some(v) = memory.iter().find(|(k, _)| eq(k, new)).map(|(_, v)| v) {
            ensure!(
                *v == value,
                "Для {new} и {old} заданы разные настройки памяти."
            );
        } else {
            memory.insert(new.into(), value);
        }
    }
    if let Some(s) = settings["selectedWorldRelativePath"].as_str()
        && let Some(i) = s.find(['\\', '/'])
        && eq(old, &s[..i])
    {
        settings["selectedWorldRelativePath"] = json!(format!("{new}{}", &s[i..]));
    }
    Ok(*settings != before)
}
fn check_locks(root: &Path, instance: bool) -> Result<()> {
    for path in walk(root, |s| {
        !(instance && eq(s, "saves") && directory_link(&root.join(s)))
    })? {
        if eq(path.rsplit('/').next().unwrap_or_default(), "session.lock") {
            File::options()
                .read(true)
                .share_mode(0)
                .open(under(root, &path)?)
                .context("Закройте мир перед изменением сборки")?;
        }
    }
    Ok(())
}
fn worlds_under(root: &Path, old: &str) -> Result<Vec<(PathBuf, String)>> {
    let mut worlds = Vec::new();
    if !root.is_dir() {
        return Ok(worlds);
    }
    for item in fs::read_dir(root)? {
        let item = item?;
        if !item.file_type()?.is_dir()
            || !ordinary(&item.path())?
            || !under(&item.path(), "level.dat")?.exists()
        {
            continue;
        }
        if let Some(m) = lm_worlds::read_metadata(&item.path())?
            && eq(&m.build_relative_path, old)
        {
            worlds.push((item.path(), m.build_name));
        }
    }
    Ok(worlds)
}

impl Library {
    pub fn rename_packs(&self, catalog: &Catalog) -> Result<()> {
        let _lease = Lease::new(&self.dir("Launcher/.shared-runtime.lock")?)?;
        for e in &catalog.packs {
            for pending in [true, false] {
                for old in &e.legacy_relative_paths {
                    folder(old)?;
                    if eq(old, &e.relative_path) {
                        continue;
                    }
                    let file = self.dir(&format!(
                        "Personal/PackRenames/{}.json",
                        sha(format!("{}|{old}", e.storage_id()).as_bytes()).to_uppercase()
                    ))?;
                    if file.exists() != pending {
                        continue;
                    }
                    let mut target = e.clone();
                    let journal = if pending {
                        let journal: Journal = load(&file, 64 * 1024)?;
                        ensure!(
                            journal.schema_version == 1
                                && journal.id == e.storage_id()
                                && journal.old == *old
                                && (journal.new == e.relative_path
                                    || contains(&e.legacy_relative_paths, &journal.new))
                                && !eq(old, &journal.new)
                        );
                        let mut seen = HashSet::new();
                        ensure!(
                            journal
                                .roots
                                .iter()
                                .all(|&i| i < ROOTS.len() && seen.insert(i))
                        );
                        target.relative_path.clone_from(&journal.new);
                        Some(journal)
                    } else {
                        None
                    };
                    self.rename_alias(&target, old, &file, journal)?;
                }
            }
        }
        Ok(())
    }
    fn rename_alias(
        &self,
        e: &CatalogEntry,
        old: &str,
        file: &Path,
        pending: Option<Journal>,
    ) -> Result<()> {
        let new = &e.relative_path;
        folder(new)?;
        let settings_path = self.dir("Personal/settings.json")?;
        let original = if settings_path.exists() {
            Some(read(&settings_path, LIMIT)?)
        } else {
            None
        };
        let mut settings: Value = match &original {
            Some(b) => parse(b)?,
            None => json!({}),
        };
        let changed = rekey(&mut settings, old, new)?;
        let mut flat = worlds_under(&self.dir("Worlds")?, old)?;
        let roots: Vec<_> = ROOTS.iter().map(|s| self.dir(s)).collect::<Result<_>>()?;
        let mut present = Vec::new();
        for (idx, root) in roots.iter().enumerate() {
            let before = under(root, old)?;
            if before.exists() {
                ensure!(before.is_dir());
                present.push(idx);
            }
        }
        if pending.is_none() && present.is_empty() && !changed && flat.is_empty() {
            return Ok(());
        }
        let _a = self.lease(old)?;
        let _b = self.lease(new)?;
        self.stopped(old)?;
        self.stopped(new)?;
        let before = under(&roots[2], old)?;
        let after = under(&roots[2], new)?;
        let mut linked = false;
        for (idx, root) in roots.iter().enumerate() {
            let from = under(root, old)?;
            let to = under(root, new)?;
            ensure!(
                !to.exists() || (!from.exists() && (pending.is_some() || present.is_empty())),
                "Путь {new} уже занят."
            );
            for item in [from, to] {
                if !item.is_dir() {
                    continue;
                }
                if idx == 1 {
                    let saves = item.join("saves");
                    if directory_link(&saves) {
                        expected_saves(&saves, &before, &after)?;
                        linked = true;
                    }
                }
                check_locks(&item, idx == 1)?;
            }
        }
        for (world, _) in &flat {
            check_locks(world, false)?;
        }
        let journal = match pending {
            Some(j) => j,
            None => {
                let j = Journal {
                    schema_version: 1,
                    id: e.storage_id().into(),
                    old: old.into(),
                    new: new.into(),
                    saves_junction: linked,
                    roots: present,
                };
                save(file, &j)?;
                j
            }
        };
        for &idx in &journal.roots {
            let from = under(&roots[idx], old)?;
            let to = under(&roots[idx], new)?;
            if from.is_dir() {
                ensure!(!to.exists());
                fs::rename(&from, &to)?;
            } else {
                ensure!(to.is_dir(), "Нет данных для завершения переименования.");
            }
        }
        let game = self.instance(new)?;
        let saves = game.join("saves");
        if journal.saves_junction {
            if directory_link(&saves) {
                expected_saves(&saves, &before, &after)?;
                fs::remove_dir(&saves)?;
            }
            fs::create_dir_all(&after)?;
            junction::create(&after, &saves)?;
        } else if ordinary(&saves)? {
            flat.extend(worlds_under(&saves, old)?);
        }
        flat.extend(worlds_under(&after, old)?);
        for (world, name) in flat {
            lm_worlds::rebind_build(&world, old, new, if eq(&name, old) { new } else { &name })?;
        }
        let state = under(&game, INSTANCE)?;
        if state.is_file() {
            let mut s: Value = load(&state, 64 << 20)?;
            if s["packRelativePath"].as_str().is_some_and(|s| eq(s, old)) {
                s["packRelativePath"] = json!(new);
                save(&state, &s)?;
            }
        }
        let marker = under(&self.pack(new)?, MARKER)?;
        if marker.is_file()
            && let Ok(s) = load::<Source>(&marker, 65536)
            && e.legacy_sources
                .iter()
                .any(|item| eq(&s.key(), &item.key()))
        {
            let mut json = serde_json::to_value(&e.source)?;
            json["schemaVersion"] = json!(1);
            save(&marker, &json)?;
        }
        if changed {
            ensure!(
                original == fs::read(&settings_path).ok(),
                "Настройки изменились во время переноса."
            );
            save(&settings_path, &settings)?;
        }
        self.forget_hashes(&[old.into()])?;
        fs::remove_file(file)?;
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub struct RemovalPlan {
    names: Vec<String>,
    with_worlds: bool,
    folders: Vec<PathBuf>,
    world_plans: Vec<lm_worlds::RemovalPlan>,
    java: lm_runtime::JavaRemoval,
}
impl RemovalPlan {
    pub fn new(library: &Library, names: &[String], with_worlds: bool) -> Result<Self> {
        let mut folders = Vec::new();
        let mut plans = Vec::new();
        let mut names = names.to_vec();
        names.sort_by_cached_key(|s| s.to_uppercase());
        names.dedup_by(|a, b| eq(a, b));
        ensure!(!names.is_empty(), "Выберите хотя бы одну сборку.");
        for name in &names {
            folder(name)?;
            ensure!(
                !name.starts_with('.') && library.pack(name)?.is_dir(),
                "Сборка не установлена."
            );
            library.stopped(name)?;
            for root in [
                "Packs",
                "Personal/Instances",
                "Launcher/Runtimes",
                "Launcher/PackRuntimes",
                "Personal/PackConflicts",
                "Personal/WaypointConflicts",
                "Personal/Temp/RuntimeDownloads",
                "Personal/Temp/Java",
            ] {
                let p = library.dir(&format!("{root}/{name}"))?;
                if p.is_dir() {
                    folders.push(p);
                }
            }
            // Previous and current aliases can point at the same canonical
            // world directory. Count and remove an approved world only once.
            let plan = lm_worlds::RemovalPlan::for_build(&library.minecraft, name)?;
            if !plans
                .iter()
                .any(|p: &lm_worlds::RemovalPlan| p.targets() == plan.targets())
            {
                plans.push(plan);
            }
        }
        Ok(Self {
            java: lm_runtime::JavaRemoval::plan(&library.minecraft, &names)?,
            names,
            with_worlds,
            folders,
            world_plans: plans,
        })
    }
    pub fn worlds(&self) -> usize {
        self.world_plans.iter().map(|p| p.targets().len()).sum()
    }
    pub fn directories(&self) -> &[PathBuf] {
        &self.folders
    }
    pub fn java_majors(&self) -> Vec<u32> {
        self.java.majors()
    }
    pub fn remove(&self, library: &Library) -> Result<Vec<PathBuf>> {
        let _lease = Lease::new(&library.dir("Launcher/.shared-runtime.lock")?)?;
        let _packs: Vec<_> = self
            .names
            .iter()
            .map(|name| library.lease(name))
            .collect::<Result<_>>()?;
        ensure!(
            *self == Self::new(library, &self.names, self.with_worlds)?,
            "Состав сборок изменился. Подтвердите удаление ещё раз."
        );
        let mut kept = Vec::new();
        for name in &self.names {
            let dir = library.instance(name)?;
            let saves = dir.join("saves");
            if saves.is_dir() && !junction::exists(&saves)? {
                ensure!(
                    !self.with_worlds,
                    "Найдены неперенесённые миры в saves. Сначала запустите сборку."
                );
                lm_worlds::saves::prepare(&library.minecraft, &dir, name)?;
            }
        }
        if self.with_worlds {
            for plan in &self.world_plans {
                for p in plan.targets() {
                    check_locks(p, false)?;
                }
            }
            for plan in &self.world_plans {
                kept.extend(plan.remove_under_lease()?);
            }
        }
        let instances = library.dir("Personal/Instances")?;
        for target in &self.folders {
            if target.parent() == Some(&instances) {
                let saves = target.join("saves");
                if directory_link(&saves) {
                    fs::remove_dir(&saves)?;
                }
                ensure!(!saves.exists(), "Миры ещё не перенесены.");
            }
            if remove_plain_tree(&library.minecraft, target).is_err() {
                kept.push(target.clone());
            }
        }
        if kept.is_empty() {
            kept.extend(self.java.remove_under_lease(&library.minecraft)?);
        }
        if library.forget_hashes(&self.names).is_err() {
            kept.push(library.minecraft.join("Personal/pack-hashes.json"));
        }
        Ok(kept)
    }
}
