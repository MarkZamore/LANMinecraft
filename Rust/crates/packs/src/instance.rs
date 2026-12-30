use super::*;
use regex::RegexSet;
use std::collections::BTreeSet;

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    schema_version: u32,
    pack_relative_path: String,
    mods_mode: String,
    files: BTreeMap<String, Stamp>,
    mod_files: BTreeMap<String, Stamp>,
    archives: BTreeMap<String, Stamp>,
    owned_files: Vec<String>,
    pack_revision: Option<String>,
}

pub(super) fn private(path: &str) -> bool {
    let name = top(path).to_ascii_lowercase();
    service(&name)
        || name.starts_with("xaerowaypoints_backup")
        || matches!(
            name.as_str(),
            ".mixin.out"
                | "blueprints"
                | "crash-reports"
                | "debug"
                | "downloads"
                | "dynamic-data-pack-cache"
                | "dynamic-resource-pack-cache"
                | "ftbbackups3"
                | "ldlib2"
                | "launcher-runtime"
                | "local"
                | "logs"
                | "moddata"
                | "moonlight-global-datapacks"
                | "saves"
                | "schematics"
                | "screenshots"
                | "stats"
                | "xaero"
                | "command_history.txt"
                | "observable_announce"
                | "options.txt"
                | "patchouli_data.json"
                | "servers.dat"
                | "servers.dat_old"
                | "usercache.json"
                | "usernamecache.json"
        )
}
fn included(path: &str, d: &Descriptor) -> bool {
    let p = path.to_lowercase();
    !private(&p)
        && !matches!(top(&p), DESCRIPTOR | "launcher")
        && !d.client_jar.as_ref().is_some_and(|c| eq(c, path))
        && p != "config/jei/world/server"
        && !p.starts_with("config/jei/world/server/")
}
pub(super) fn ensure_structure(root: &Path) -> Result<()> {
    for dir in ["mods", "shaderpacks", "resourcepacks"] {
        let path = under(root, dir)?;
        if !path.is_file() {
            fs::create_dir_all(path)?;
        }
    }
    Ok(())
}
fn archive(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.split_once('/').is_some_and(|(dir, name)| {
        matches!(dir, "shaderpacks" | "resourcepacks" | "texturepacks")
            && name.ends_with(".zip")
            && !name.contains('/')
    })
}
fn preserve_zip(
    root: &Path,
    name: &str,
    source: &Path,
    hash: &str,
    receipt: &Receipt,
) -> Result<String> {
    let stem: String = Path::new(name)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .chars()
        .take(100)
        .collect();
    for i in 0..10000 {
        let suffix = if i == 0 {
            String::new()
        } else {
            format!("-{i}")
        };
        let rel = format!("{}/{stem}.personal-{}{suffix}.zip", top(name), &hash[..12]);
        if receipt.files.contains_key(&rel)
            || receipt.retired_files.iter().any(|f| eq(&f.path, &rel))
        {
            continue;
        }
        let target = under(root, &rel)?;
        if target.exists() {
            if target.is_file() && hash_file(&target)? == hash {
                return Ok(rel);
            }
            continue;
        }
        replace_file(source, &target, false)?;
        ensure!(hash_file(&target)? == hash);
        return Ok(rel);
    }
    bail!("Не удалось сохранить личный архив {name}")
}
pub(super) fn preserve_archive(root: &Path, name: &str, old: &Receipt) -> Result<()> {
    if archive(name) {
        let path = under(root, name)?;
        if path.is_file() {
            let digest = hash_file(&path)?;
            if !old.files.get(name).is_some_and(|s| eq(&s.sha256, &digest))
                && !old
                    .retired_files
                    .iter()
                    .any(|f| eq(&f.path, name) && eq(&f.sha256, &digest))
            {
                preserve_zip(root, name, &path, &digest, old)?;
            }
        }
    }
    Ok(())
}
fn archive_paths(root: &Path) -> Result<Vec<String>> {
    let mut entries = Vec::new();
    for name in ["shaderpacks", "resourcepacks", "texturepacks"] {
        let path = under(root, name)?;
        if !path.is_dir() {
            continue;
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let rel = format!("{name}/{}", entry.file_name().to_string_lossy());
            if archive(&rel) && entry.file_type()?.is_file() {
                entries.push(rel)
            }
        }
    }
    Ok(entries)
}

fn owned(root: &Path, receipt: Option<&Receipt>) -> Result<RegexSet> {
    let rel = "launcher/pack-owned.txt";
    let path = under(root, rel)?;
    if !path.exists() || receipt.is_some_and(|r| !r.files.contains_key(rel)) {
        return Ok(RegexSet::empty());
    }
    let mut patterns = Vec::new();
    for row in std::str::from_utf8(&read(&path, 1024 * 1024)?)?
        .trim_start_matches('\u{feff}')
        .lines()
    {
        let row = row.trim().replace('\\', "/");
        if row.starts_with(['#', '/']) || row.contains("..") || matches!(&*row, "" | "**" | "*") {
            continue;
        }
        let mut pat = String::from("(?i)^");
        let mut chars = row.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '*' if chars.next_if_eq(&'*').is_some() => pat.push_str(".*"),
                '*' => pat.push_str("[^/]*"),
                '?' => pat.push_str("[^/]"),
                _ => pat.push_str(&regex::escape(&ch.to_string())),
            }
        }
        pat.push('$');
        patterns.push(pat);
    }
    Ok(RegexSet::new(patterns)?)
}

struct Backup {
    base: PathBuf,
    dir: PathBuf,
}
impl Backup {
    fn new(base: PathBuf) -> Result<Self> {
        // Keep 558's UTC name, including the 100 ns fraction used to order snapshots.
        let t = time::OffsetDateTime::now_utc();
        let snapshot = format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}-{:07}",
            t.year(),
            t.month() as u8,
            t.day(),
            t.hour(),
            t.minute(),
            t.second(),
            t.nanosecond() / 100
        );
        let dir = under(&base, &snapshot)?;
        ensure!(!dir.try_exists()?, "Снимок конфликтов уже существует");
        Ok(Self { base, dir })
    }
    fn store(&self, source: &Path, name: &str) -> Result<()> {
        let target = under(&self.dir, name)?;
        if self.base.is_dir() {
            let hash = hash_file(source)?;
            for dir in fs::read_dir(&self.base)? {
                let dir = dir?;
                if dir.file_type()?.is_dir() && ordinary(&dir.path())? {
                    let old = under(&dir.path(), name)?;
                    if old.is_file() && hash_file(&old)? == hash {
                        return Ok(());
                    }
                }
            }
        }
        replace_file(source, &target, false)?;
        Ok(())
    }
    fn destination(&self, game: &Path, name: &str) -> Result<PathBuf> {
        for (i, _) in name.match_indices('/') {
            let parent = under(game, &name[..i])?;
            if parent.is_file() {
                self.store(&parent, &format!("{}.user-file", &name[..i]))?;
                fs::remove_file(parent)?;
            }
        }
        let dest = under(game, name)?;
        if dest.is_dir() {
            let target = under(&self.dir, &format!("{name}.user-directory"))?;
            fs::create_dir_all(target.parent().unwrap())?;
            fs::rename(&dest, target)?;
        }
        Ok(dest)
    }
}

fn sync_archives(
    root: &Path,
    game: &Path,
    receipt: &Receipt,
    old: &State,
    new: &mut State,
    backup: Option<&Backup>,
    cancel: &AtomicBool,
) -> Result<()> {
    let names: BTreeSet<_> = archive_paths(root)?
        .into_iter()
        .chain(archive_paths(game)?)
        .chain(receipt.files.keys().filter(|n| archive(n)).cloned())
        .collect();
    for path in names {
        check(cancel)?;
        let src = under(root, &path)?;
        if src.is_dir() {
            continue;
        }
        let dest = if let Some(backup) = backup
            && receipt.files.contains_key(&path)
        {
            backup.destination(game, &path)?
        } else {
            under(game, &path)?
        };
        if dest.is_dir() {
            continue;
        }
        let previous = old.archives.get(&path).or_else(|| old.files.get(&path));
        let player = dest.is_file().then(|| hash_file(&dest)).transpose()?;
        let mut installed = src.is_file().then(|| Stamp::for_file(&src)).transpose()?;
        if let Some(stamp) = receipt.files.get(&path)
            && !installed
                .as_ref()
                .is_some_and(|s| eq(&s.sha256, &stamp.sha256))
        {
            ensure!(backup.is_none(), "Восстановите {path}");
            if let Some(previous) = previous {
                new.archives.insert(path, previous.clone());
            }
            continue;
        }
        if let Some(hash) = &player {
            let unchanged = previous.is_some_and(|s| eq(&s.sha256, hash));
            let retired = |digest: &str| {
                receipt
                    .retired_files
                    .iter()
                    .any(|f| eq(&f.path, &path) && eq(&f.sha256, digest))
            };
            if installed.is_none() && (unchanged || retired(hash)) {
                fs::remove_file(&dest)?;
                continue;
            }
            if installed.is_none() && !previous.is_some_and(|s| retired(&s.sha256)) {
                replace_file(&dest, &src, true)?;
                installed = Some(Stamp::for_file(&src)?);
            } else if !unchanged && !installed.as_ref().is_some_and(|s| eq(&s.sha256, hash)) {
                let rel = preserve_zip(root, &path, &dest, hash, receipt)?;
                let playable = under(game, &rel)?;
                let preserved = under(root, &rel)?;
                if !playable.exists() {
                    replace_file(&preserved, &playable, true)?;
                }
                new.archives.insert(rel, Stamp::for_file(&preserved)?);
                if installed.is_none() {
                    fs::remove_file(&dest)?;
                    continue;
                }
            }
        }
        if let Some(stamp) = installed {
            if player.as_ref() != Some(&stamp.sha256) {
                replace_file(&src, &dest, true)?;
            }
            new.archives.insert(path, stamp);
        }
    }
    Ok(())
}

pub(super) fn steam_build<'a>(steam: &'a Value, d: &Descriptor) -> Option<&'a Value> {
    let version: Vec<u64> = d
        .minecraft_version
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    // The selected JAR in mods may be the last verified offline copy.
    // Java 8 uses the separate e4steam line only for Forge world sharing.
    // For descriptors without a Java override the catalogued sharing
    // ranges distinguish the old Forge builds from newer ones.
    let sharing = d.preserve_world_settings_on_share
        && eq(&d.loader.kind, "forge")
        && d.java_major_version.map_or_else(
            || lm_runtime::supports_steam(steam, &d.minecraft_version, &d.loader.kind, true),
            |major| major == 8,
        );
    let bounds = |v: &Value| {
        v.as_array()
            .and_then(|a| a.iter().map(Value::as_u64).collect::<Option<Vec<_>>>())
    };
    steam[if sharing { "java8Builds" } else { "builds" }]
        .as_array()?
        .iter()
        .find(|b| {
            b["loaders"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|kind| kind.as_str().is_some_and(|v| eq(v, &d.loader.kind)))
            }) && bounds(&b["minimumMinecraftVersion"]).is_none_or(|low| version >= low)
                && bounds(&b["exclusiveMaximumMinecraftVersion"]).is_none_or(|high| version < high)
        })
}

impl Library {
    pub(super) fn migrate_archives(
        &self,
        name: &str,
        receipt: &Receipt,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let root = self.pack(name)?;
        ensure_structure(&root)?;
        let game = self.instance(name)?;
        if !game.is_dir() {
            return Ok(());
        }
        let path = under(&game, INSTANCE)?;
        let mut state = if path.exists() {
            load::<State>(&path, 64 << 20)?
        } else {
            State {
                schema_version: 1,
                pack_relative_path: name.into(),
                ..Default::default()
            }
        };
        ensure!(state.schema_version == 1 && eq(&state.pack_relative_path, name));
        let mut next = State::default();
        sync_archives(&root, &game, receipt, &state, &mut next, None, cancel)?;
        if next.archives != state.archives {
            state.archives = next.archives;
            save(&path, &state)?;
        }
        Ok(())
    }
    pub(super) fn prepare_instance(
        &self,
        path: &str,
        d: &Descriptor,
        receipt: Option<&Receipt>,
        cancel: &AtomicBool,
    ) -> Result<PathBuf> {
        let root = self.pack(path)?;
        let game = self.instance(path)?;
        fs::create_dir_all(&game)?;
        let state_path = under(&game, INSTANCE)?;
        let old: State = load::<State>(&state_path, 64 * 1024 * 1024)
            .ok()
            .filter(|s| s.schema_version == 1 && eq(&s.pack_relative_path, path))
            .unwrap_or_default();
        let mut new = State {
            schema_version: 1,
            pack_relative_path: path.to_owned(),
            mods_mode: "HardLink".into(),
            pack_revision: receipt.map(|r| r.revision.clone()),
            ..Default::default()
        };
        let base = self.dir(&format!("Personal/PackConflicts/{path}"))?;
        let backup = Backup::new(base)?;
        let mods = game.join("mods");
        if junction::exists(&mods).unwrap_or(false) {
            junction::delete(&mods)?;
        }
        let mods = under(&game, "mods")?;
        fs::create_dir_all(&mods)?;
        if let Some(r) = receipt {
            for file in &r.retired_files {
                check(cancel)?;
                if !private(&file.path) && file.matches(&game)? {
                    fs::remove_file(under(&game, &file.path)?)?;
                }
            }
            ensure_structure(&root)?;
            sync_archives(&root, &game, r, &old, &mut new, Some(&backup), cancel)?;
        }
        let source_files = match receipt {
            Some(r) => r
                .files
                .keys()
                .filter(|p| included(p, d) && !archive(p))
                .cloned()
                .collect(),
            None => walk(&root, |p| included(p, d))?,
        };
        let owned = owned(&root, receipt)?;
        for rel in source_files {
            check(cancel)?;
            let src = under(&root, &rel)?;
            let dest = backup.destination(&game, &rel)?;
            let stamp = Stamp::for_file(&src)?;
            if let Some(expected) = receipt.and_then(|r| r.files.get(&rel)) {
                ensure!(
                    eq(&stamp.sha256, &expected.sha256),
                    "Файл {rel} изменён во время подготовки"
                );
            }
            let local = dest.is_file().then(|| hash_file(&dest)).transpose()?;
            let same = local.as_ref().is_some_and(|hash| eq(hash, &stamp.sha256));
            if eq(top(&rel), "mods") {
                let name = rel
                    .split_once('/')
                    .context("Вместо каталога mods найден файл")?
                    .1;
                if receipt.is_none() {
                    self.metadata.check(&src, name, &stamp.sha256)?;
                }
                if !same {
                    if let Some(hash) = &local
                        && !old.mod_files.get(name).is_some_and(|s| eq(&s.sha256, hash))
                    {
                        backup.store(&dest, &format!("mods-local/{name}"))?;
                    }
                    if !replace_file(&src, &dest, true)? {
                        new.mods_mode = "Copy".into();
                    }
                } else if old.mods_mode != "HardLink" {
                    new.mods_mode = "Copy".into();
                }
                new.mod_files.insert(name.into(), stamp);
                continue;
            }
            if owned.is_match(&rel) {
                new.owned_files.push(rel.clone());
                if !same {
                    if local.is_some() {
                        backup.store(&dest, &format!("{rel}.user-file"))?;
                    }
                    replace_file(&src, &dest, false)?;
                }
            } else if !same {
                let prev = old.files.get(&rel);
                if prev.is_none_or(|p| !eq(&p.sha256, &stamp.sha256)) {
                    if prev.map(|f| &f.sha256) == local.as_ref() {
                        replace_file(&src, &dest, false)?;
                    } else {
                        backup.store(&src, &rel)?;
                    }
                }
            }
            new.files.insert(rel, stamp);
        }
        let transport = steam_build(&self.steam, d);
        let active: HashSet<_> = new.mod_files.keys().map(|s| s.to_uppercase()).collect();
        for name in walk(&mods, |_| true)? {
            check(cancel)?;
            if active.contains(&name.to_uppercase()) {
                continue;
            }
            let dest = under(&mods, &name)?;
            let local = Stamp::for_file(&dest)?;
            if transport.is_some_and(|v| {
                v["fileName"].as_str().is_some_and(|s| eq(s, &name))
                    && v["sizeBytes"] == local.size_bytes
                    && v["sha256"].as_str().is_some_and(|s| eq(s, &local.sha256))
            }) {
                continue;
            }
            if !old
                .mod_files
                .get(&name)
                .is_some_and(|s| eq(&s.sha256, &local.sha256))
            {
                backup.store(&dest, &format!("mods-local/{name}"))?;
            }
            fs::remove_file(dest)?;
        }
        let used: HashSet<_> = new.files.keys().map(|s| s.to_uppercase()).collect();
        for (rel, previous) in &old.files {
            check(cancel)?;
            if !included(rel, d)
                || (receipt.is_some() && archive(rel))
                || used.contains(&rel.to_uppercase())
                || eq(top(rel), "mods")
            {
                continue;
            }
            let dest = under(&game, rel)?;
            if !dest.is_file() {
                continue;
            }
            if !eq(&hash_file(&dest)?, &previous.sha256) {
                if !owned.is_match(rel) && !contains(&old.owned_files, rel) {
                    continue;
                }
                backup.store(&dest, &format!("{rel}.user-file"))?;
            }
            fs::remove_file(dest)?;
        }
        save(&state_path, &new)?;
        controls::defaults(&root, &game, d, receipt)?;
        lm_worlds::saves::prepare(&self.minecraft, &game, path)?;
        Ok(game)
    }
}

#[cfg(test)]
mod steam_tests {
    use super::*;

    fn descriptor(version: &str) -> Result<Descriptor> {
        Ok(serde_json::from_value(json!({
            "schemaVersion": 1, "minecraftVersion": version,
            "loader": {"type":"forge","version":"1.0"},
            "javaMajorVersion": 8, "preserveWorldSettingsOnShare": true
        }))?)
    }

    fn catalog() -> Value {
        let row = |minor, patch, name: &str| {
            json!({
                "minimumMinecraftVersion":[1,minor,patch],
                "exclusiveMaximumMinecraftVersion":[1,minor,patch+1],
                "loaders":["Forge"], "fileName":name,
                "sizeBytes":name.len(),"sha256":sha(name.as_bytes())
            })
        };
        json!({
            "builds":[row(12,2,"normal12.jar"),row(16,5,"normal16.jar"),row(18,2,"normal18.jar")],
            "java8Builds":[row(12,2,"e4steam-12.jar"),row(16,5,"e4steam-16.jar")]
        })
    }

    #[test]
    fn steam_build_uses_the_sharing_flag_and_java_in_both_forge_ranges() -> Result<()> {
        let catalog = catalog();
        for (version, index) in [("1.12.2", 0), ("1.16.5", 1)] {
            let mut d = descriptor(version)?;
            for java in [Some(8), None, Some(17)] {
                d.java_major_version = java;
                for sharing in [true, false] {
                    d.preserve_world_settings_on_share = sharing;
                    let key = if sharing && java != Some(17) {
                        "java8Builds"
                    } else {
                        "builds"
                    };
                    assert_eq!(steam_build(&catalog, &d), Some(&catalog[key][index]));
                }
            }
        }
        let mut modern = descriptor("1.18.2")?;
        modern.java_major_version = None;
        assert_eq!(steam_build(&catalog, &modern), Some(&catalog["builds"][2]));
        Ok(())
    }

    #[test]
    fn steam_build_keeps_the_only_verified_jar_when_the_download_cache_is_missing() -> Result<()> {
        struct SavesLink(PathBuf);
        impl Drop for SavesLink {
            fn drop(&mut self) {
                if directory_link(&self.0) {
                    let _ = fs::remove_dir(&self.0);
                }
            }
        }
        let exe = std::env::current_exe()?;
        for (version, file) in [("1.12.2", "e4steam-12.jar"), ("1.16.5", "e4steam-16.jar")] {
            let local = Stage::new(exe.parent().context("Missing test directory")?)?;
            let library = Library::new(&local.0)?.with_steam_catalog(catalog());
            let d = descriptor(version)?;
            let name = "Forge offline";
            let root = library.pack(name)?;
            fs::create_dir_all(root.join("mods"))?;
            save(&under(&root, DESCRIPTOR)?, &d)?;
            let game = library.instance(name)?;
            let _saves = SavesLink(game.join("saves"));
            let mods = game.join("mods");
            fs::create_dir_all(&mods)?;
            let jar = mods.join(file);
            fs::write(&jar, file.as_bytes())?;
            for _ in 0..2 {
                library.prepare_instance(name, &d, None, &AtomicBool::new(false))?;
                assert_eq!(fs::read(&jar)?, file.as_bytes());
            }
            assert!(walk(&library.dir("Personal/PackConflicts")?, |_| true)?.is_empty());
        }
        Ok(())
    }
}
