use super::*;
use std::{fs::File, io::Read};

pub(super) type Mods = BTreeMap<&'static str, String>;

fn jar(path: &Path, mods: &mut Mods) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let mut register = |key: &str, version: &str| {
        let provider = match key.trim().to_ascii_lowercase().as_str() {
            "ftbchunks" => FTB,
            "xaerominimap" => XAERO,
            _ => return,
        };
        mods.insert(provider, version.trim().to_owned());
    };
    for file in [
        "META-INF/neoforge.mods.toml",
        "META-INF/mods.toml",
        "fabric.mod.json",
        "quilt.mod.json",
    ] {
        let Ok(entry) = zip.by_name(file) else {
            continue;
        };
        if entry.size() > 1 << 20 {
            continue;
        }
        let mut text = String::new();
        entry.take((1 << 20) + 1).read_to_string(&mut text)?;
        if text.len() > 1 << 20 {
            continue;
        }
        let text = text.trim_start_matches('\u{feff}');
        if file.ends_with(".toml") {
            let (mut active, mut key, mut version) = (false, "", "");
            for line in text.lines().chain(["[[end]]"]).map(str::trim) {
                if line.starts_with("[[") {
                    if active {
                        register(key, version)
                    }
                    active = line.starts_with("[[mods]]");
                    key = "";
                    version = "";
                } else if active && let Some((k, v)) = line.split_once('=') {
                    let mut s = v.trim().chars();
                    let Some(quote @ ('"' | '\'')) = s.next() else {
                        continue;
                    };
                    let Some((value, _)) = s.as_str().split_once(quote) else {
                        continue;
                    };
                    match k.trim().to_ascii_lowercase().as_str() {
                        "modid" => key = value,
                        "version" => version = value,
                        _ => {}
                    }
                }
            }
        } else if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
            let v = if file == "quilt.mod.json" {
                &v["quilt_loader"]
            } else {
                &v
            };
            register(
                v["id"].as_str().unwrap_or(""),
                v["version"].as_str().unwrap_or(""),
            );
        }
    }
    Ok(())
}
pub(super) fn detect(root: &Path, build: &str) -> io::Result<Mods> {
    let mut mods = Mods::new();
    let dir = checked_join(root, &format!("Packs/{build}/mods"))?;
    for p in children(&dir)? {
        if p.extension().is_some_and(|s| s.eq_ignore_ascii_case("jar"))
            && checked(&p)?.is_some_and(|m| m.is_file())
        {
            // Ignore unrelated mods with incomplete metadata, as in 558.
            let _ = jar(&p, &mut mods);
        }
    }
    Ok(mods)
}
pub(super) fn context(world: &Path, kind: &str) -> io::Result<Option<String>> {
    let file = match kind {
        FTB => "ftbteams/ftbteams.snbt",
        XAERO => "xaeromap.txt",
        _ => return Ok(None),
    };
    let file = checked_join(world, file)?;
    if !file.is_file() {
        return Ok(None);
    }
    let data = limited_read(&file, 8 << 20)?;
    for line in std::str::from_utf8(&data)
        .map_err(|_| bad())?
        .trim_start_matches('\u{feff}')
        .lines()
    {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case("id") {
            continue;
        }
        if kind == FTB {
            let v = v.trim().trim_start_matches(['\'', '"']);
            if let Some(v) = v.get(..36)
                && let Ok(uuid) = Uuid::parse_str(v)
            {
                return Ok(Some(uuid.to_string()));
            }
        } else if let Ok(x) = v.trim().parse::<i32>() {
            return Ok(Some(x.to_string()));
        }
    }
    Ok(None)
}
fn encode(s: &str) -> String {
    s.replace('_', "%us%")
        .replace('/', "%fs%")
        .replace('\\', "%bs%")
        .replace('[', "%lb%")
        .replace(']', "%rb%")
}
pub(super) fn addresses(game: &Path, host: SteamId) -> io::Result<Vec<PathBuf>> {
    let root = checked_join(game, "xaero/minimap")?;
    let label = lm_steam::legacy_name(host);
    let prefix = format!("multiplayer_s-{}-", label[1..].trim_start_matches('0'));
    let mut result = Vec::new();
    for path in children(&root)? {
        if filename(&path)?.to_ascii_lowercase().starts_with(&prefix)
            && let Some(m) = checked(&path)?
            && m.is_dir()
        {
            result.push((m.modified()?, path))
        }
    }
    if result.is_empty() {
        return Ok(vec![root.join(format!("Multiplayer_lanmc-{host}"))]);
    }
    result.sort_by(|a, b| b.cmp(a));
    Ok(result.into_iter().map(|(_, p)| p).collect())
}

#[derive(Clone, Debug)]
pub(super) struct Native {
    pub roots: Vec<PathBuf>,
    pub snapshot: Snapshot,
    prefix: String,
}
impl Native {
    pub fn host(game: &Path, world: &Path, kind: &str, version: &str) -> io::Result<Option<Self>> {
        let Some(context) = context(world, kind)? else {
            return Ok(None);
        };
        Self::new(game, kind, version, &context, Some(world), None).map(Some)
    }
    pub fn remote(
        game: &Path,
        peer: SteamId,
        kind: &str,
        version: &str,
        context: &str,
    ) -> io::Result<Self> {
        Self::new(game, kind, version, context, None, Some(peer))
    }
    fn new(
        game: &Path,
        kind: &str,
        version: &str,
        context: &str,
        world: Option<&Path>,
        peer: Option<SteamId>,
    ) -> io::Result<Self> {
        let (roots, prefix, format) = match kind {
            FTB => {
                if id(context)? != context.to_ascii_lowercase() {
                    return Err(bad());
                }
                (
                    vec![checked_join(
                        game,
                        &format!("local/ftbchunks/data/{context}"),
                    )?],
                    String::new(),
                    "ftb-waypoints-json-1",
                )
            }
            XAERO => {
                if context.parse::<i32>().map_err(|_| bad())?.to_string() != context {
                    return Err(bad());
                }
                if let Some(world) = world {
                    (
                        vec![checked_join(
                            game,
                            &format!("xaero/minimap/{}", encode(filename(world)?)),
                        )?],
                        "waypoints".into(),
                        "xaero-waypoints-text-1",
                    )
                } else {
                    (
                        addresses(game, peer.ok_or_else(bad)?)?,
                        format!("mw${context}"),
                        "xaero-waypoints-text-1",
                    )
                }
            }
            _ => return Err(bad()),
        };
        let snapshot = Snapshot {
            provider_id: kind.into(),
            format_version: format.into(),
            world_context_id: context.into(),
            mod_version: version.into(),
            files: Vec::new(),
        };
        Ok(Self {
            roots,
            prefix,
            snapshot,
        })
    }
    fn canonical(&self, name: &str) -> Option<String> {
        if self.snapshot.provider_id == FTB {
            return name
                .eq_ignore_ascii_case("waypoints.json")
                .then(|| name.into());
        }
        let lower = name.to_ascii_lowercase();
        let tail = lower.strip_prefix(&self.prefix)?.strip_suffix(".txt")?;
        if !tail.is_empty() && !tail.starts_with('_') {
            return None;
        }
        Some(format!(
            "waypoints{}.txt",
            &name[self.prefix.len()..name.len() - 4]
        ))
    }
    fn files(&self) -> io::Result<Vec<(String, PathBuf, fs::Metadata)>> {
        let root = self.roots.first().ok_or_else(bad)?;
        let mut files = Vec::new();
        let mut pending = vec![root.clone()];
        let mut total = 0;
        while let Some(parent) = pending.pop() {
            for path in children(&parent)? {
                let name = filename(&path)?;
                let m = checked(&path)?.ok_or_else(bad)?;
                if m.is_dir() {
                    if self.snapshot.provider_id != XAERO
                        || !matches!(name.to_ascii_lowercase().as_str(), "backup" | "temp_to_add")
                    {
                        pending.push(path)
                    }
                    continue;
                }
                let Some(name) = self.canonical(name) else {
                    continue;
                };
                let rel = path
                    .with_file_name(name)
                    .strip_prefix(root)
                    .map_err(|_| bad())?
                    .to_str()
                    .ok_or_else(bad)?
                    .replace('\\', "/");
                if files.len() >= 512 || m.len() > MAX - total {
                    return Err(bad());
                }
                total += m.len();
                files.push((rel, path, m))
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(files)
    }
    pub fn fingerprint(&self) -> io::Result<Vec<(PathBuf, u64, SystemTime)>> {
        self.files()?
            .into_iter()
            .map(|(_, p, m)| Ok((p, m.len(), m.modified()?)))
            .collect()
    }
    pub fn export(&self) -> io::Result<Snapshot> {
        let mut snapshot = self.snapshot.clone();
        for (relative_path, path, m) in self.files()? {
            let content = limited_read(&path, m.len())?;
            if m.len() != content.len() as u64 || fs::metadata(path)?.modified()? != m.modified()? {
                return Err(bad());
            }
            snapshot.files.push(SnapshotFile {
                relative_path,
                content,
            })
        }
        snapshot.validate()?;
        Ok(snapshot)
    }
    pub fn matches(&self, snapshot: &Snapshot) -> bool {
        self.snapshot.provider_id == snapshot.provider_id
            && self.snapshot.world_context_id == snapshot.world_context_id
            && self.snapshot.format_version == snapshot.format_version
    }
    pub fn import(
        &self,
        game: &Path,
        snapshot: &Snapshot,
        previous: &[String],
    ) -> io::Result<Vec<String>> {
        if !self.matches(snapshot) {
            return Err(bad());
        }
        snapshot.validate()?;
        let mut jobs = Vec::new();
        let mut managed = Vec::new();
        for root in &self.roots {
            guard(game, root)?;
            for f in &snapshot.files {
                let mut dest = checked_join(root, &f.relative_path)?;
                if snapshot.provider_id == XAERO {
                    if f.relative_path.split('/').any(|s| {
                        matches!(s.to_ascii_lowercase().as_str(), "backup" | "temp_to_add")
                    }) {
                        return Err(bad());
                    }
                    dest = dest.with_file_name(format!(
                        "{}{}",
                        self.prefix,
                        &filename(&dest)?["waypoints".len()..]
                    ));
                    guard(root, &dest)?;
                }
                managed.push(
                    dest.strip_prefix(game)
                        .map_err(|_| bad())?
                        .to_str()
                        .ok_or_else(bad)?
                        .replace('\\', "/"),
                );
                jobs.push((dest, &f.content));
            }
        }
        for (dest, content) in jobs {
            if !dest.is_file() || limited_read(&dest, MAX)? != *content {
                atomic(&dest, content)?
            }
        }
        for p in previous {
            if managed.iter().any(|m| m.eq_ignore_ascii_case(p)) {
                continue;
            }
            let path = checked_join(game, p)?;
            if !self.roots.iter().any(|root| path.starts_with(root))
                || self.canonical(filename(&path)?).is_none()
            {
                continue;
            }
            if path.is_file() {
                fs::remove_file(path)?
            }
        }
        Ok(managed)
    }
}
