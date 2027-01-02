//! Determine a single release compatible with every declared mod, without
//! running user JARs. Only published versions with a Steam transport qualify.
use super::*;
mod meta;
mod range;
use range::Version;
const FORGE: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge/";
const NEO: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge/";
const MC: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Clone, Debug, Default)]
struct Choice {
    family: &'static str,
    mc: Vec<String>,
    loader: Vec<String>,
    fabric: Vec<String>,
    fml: Option<String>,
    low: bool,
}
impl Choice {
    fn new(family: &'static str) -> Self {
        Self {
            family,
            ..Self::default()
        }
    }
    fn empty(&self) -> bool {
        self.mc.is_empty() && self.loader.is_empty() && self.fabric.is_empty()
    }
    fn eligible(&self, jar: &[Choice], family: &str) -> bool {
        self.family == family
            || family == "quilt"
                && self.family == "fabric"
                && !jar.iter().any(|c| c.family == "quilt")
    }
    fn fml_accepts(&self, evidence: &Version) -> Result<bool> {
        let Some(range) = &self.fml else {
            return Ok(true);
        };
        if self.family == "neoforge" {
            if !self.low || evidence.major() == 4 {
                return evidence.accepts(range);
            }
            ensure!(
                evidence.major() >= 12,
                "Не удалось подтвердить поддержку lowcodefml"
            );
            return Ok(true);
        }
        if evidence.major() != 47 {
            let interval = regex::Regex::new(
                r"^(?:(?:\[[0-9]+(?:\.0+)*|\(),(?:[0-9]+(?:\.0+)*)?\)(?:,\s*)?)+$",
            )?;
            let terms = regex::Regex::new(
                r"^(?:(?:(?:>=|<)\s*[0-9]+(?:\.0+)*|[0-9]+\.[xX*]|[~^][0-9]+|[xX*])\s*(?:,\s*)?)+$",
            )?;
            ensure!(
                range
                    .split("||")
                    .map(str::trim)
                    .all(|s| interval.is_match(s) || terms.is_match(s)),
                "Не удалось проверить точечное ограничение JavaFML {range}."
            );
        }
        Version::new(&evidence.major().to_string())?.accepts(range)
    }
}
fn all(v: &Version, ranges: &[String]) -> bool {
    ranges.iter().all(|r| v.accepts(r).unwrap_or(false))
}
fn stable(s: &str) -> bool {
    s.contains('.') && s.bytes().all(|d| d.is_ascii_digit() || d == b'.') && Version::new(s).is_ok()
}
fn order(v: &mut Vec<String>, game: &str) {
    let suffix = format!("-{game}");
    v.sort_by_cached_key(|s| {
        std::cmp::Reverse(Version::new(s.strip_suffix(&suffix).unwrap_or(s)).ok())
    });
    v.dedup();
}
fn snapshot(root: &Path, cancel: &AtomicBool) -> Result<BTreeMap<PathBuf, String>> {
    let mods = under(root, "mods")?;
    let mut files = BTreeMap::new();
    if mods.is_dir() {
        for item in fs::read_dir(mods)? {
            check(cancel)?;
            let path = item?.path();
            if path
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("jar"))
            {
                ensure!(files.len() < 10000 && ordinary(&path)?);
                let hash = hash_file(&path)?;
                files.insert(path, hash);
            }
        }
    }
    Ok(files)
}

struct Catalogs<'a> {
    library: &'a Library,
    http: &'a Http,
    cancel: &'a AtomicBool,
    maven: HashMap<&'static str, Vec<String>>,
}
impl Catalogs<'_> {
    async fn releases(&mut self, kind: &'static str, game: &str) -> Result<Vec<String>> {
        let mut versions = vec![];
        if matches!(kind, "fabric" | "quilt") {
            let endpoint = if kind == "fabric" {
                "https://meta.fabricmc.net/v2/versions/loader/"
            } else {
                "https://meta.quiltmc.org/v3/versions/loader/"
            };
            let url = format!("{endpoint}{game}");
            let request = self.http.get(&url, LIMIT, self.cancel);
            #[cfg(test)]
            let request = crate::replies::recorded_or(&url, request);
            let raw = request.await?;
            let doc: Vec<Value> = parse(&raw)?;
            for item in doc {
                let loader = &item["loader"];
                if let Some(v) = loader["version"].as_str()
                    && stable(v)
                    && loader.get("stable").map_or(kind == "quilt", |f| f == true)
                {
                    versions.push(v.to_owned());
                }
            }
        } else {
            let endpoint = if kind == "forge" { FORGE } else { NEO };
            if !self.maven.contains_key(kind) {
                let raw = self
                    .http
                    .get(&format!("{endpoint}maven-metadata.xml"), LIMIT, self.cancel)
                    .await?;
                let document = roxmltree::Document::parse(std::str::from_utf8(&raw)?)?;
                self.maven.insert(
                    kind,
                    document
                        .descendants()
                        .filter(|d| d.has_tag_name("version"))
                        .filter_map(|n| n.text().map(|s| s.trim().to_string()))
                        .collect(),
                );
            }
            let mut p: Vec<_> = game.split('.').collect();
            if p.len() == 2 {
                p.push("0");
            }
            if p.first() == Some(&"1") {
                p.remove(0);
            }
            let neo = p.join(".") + ".";
            for v in &self.maven[kind] {
                if kind == "forge" {
                    if let Some(s) = v.strip_prefix(&format!("{game}-"))
                        && stable(s.strip_suffix(&format!("-{game}")).unwrap_or(s))
                    {
                        versions.push(s.to_owned());
                    }
                } else if v.starts_with(&neo) && stable(v) {
                    versions.push(v.clone());
                }
            }
        }
        order(&mut versions, game);
        Ok(versions)
    }
    async fn artifact(&self, url: &str, relative: &str, limit: u64, sha1: bool) -> Result<Vec<u8>> {
        let ext = if sha1 { "sha1" } else { "sha256" };
        let digest = self
            .http
            .get(&format!("{url}.{ext}"), 1024, self.cancel)
            .await?;
        let expected = std::str::from_utf8(&digest)?
            .split_whitespace()
            .next()
            .context("Нет контрольной суммы")?;
        ensure!(
            expected.len() == if sha1 { 40 } else { 64 }
                && expected.bytes().all(|b| b.is_ascii_hexdigit())
        );
        let file = self.library.dir(&format!("Launcher/Shared/{relative}"))?;
        let matches = |b: &[u8]| {
            if sha1 {
                eq(&format!("{:x}", sha1::Sha1::digest(b)), expected)
            } else {
                eq(&sha(b), expected)
            }
        };
        if let Ok(b) = read(&file, limit)
            && matches(&b)
        {
            return Ok(b);
        }
        let bytes = self.http.get(url, limit, self.cancel).await?;
        ensure!(matches(&bytes), "Повреждён компонент загрузчика");
        fs::create_dir_all(file.parent().unwrap())?;
        write_atomic(&file, &bytes)?;
        Ok(bytes)
    }
    async fn alias(&self, version: &str) -> Result<Version> {
        let rel = format!("org/quiltmc/quilt-loader/{version}/quilt-loader-{version}.jar");
        let bytes = self
            .artifact(
                &format!("https://maven.quiltmc.org/repository/release/{rel}"),
                &format!("libraries/{rel}"),
                32 << 20,
                false,
            )
            .await?;
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
        let mut b = vec![];
        zip.by_name("quilt.mod.json")?
            .take((1 << 20) + 1)
            .read_to_end(&mut b)?;
        ensure!(b.len() <= 1 << 20);
        let doc: Value = parse(&b)?;
        let loader = &doc["quilt_loader"];
        ensure!(
            doc["schema_version"] == 1
                && loader["id"] == "quilt_loader"
                && loader["version"] == version
        );
        let mut matches = loader["provides"]
            .as_array()
            .context("Нет списка provides")?
            .iter()
            .filter(|e| e["id"] == "fabricloader" || *e == "fabricloader");
        let found = matches
            .next()
            .and_then(|v| v["version"].as_str())
            .context("Quilt не подтвердил версию Fabric")?;
        ensure!(matches.next().is_none());
        Version::new(found)
    }
    async fn fml(&self, kind: &str, mc: &str, v: &str) -> Result<Option<Version>> {
        let (repo, artifact) = if kind == "forge" {
            (FORGE, format!("{mc}-{v}"))
        } else {
            (NEO, v.to_owned())
        };
        let stem = format!("{kind}-{artifact}");
        let root = format!("{repo}{artifact}/{stem}");
        let read_version = |group: &str, name: &str, v: &str| {
            let lang = group == "net.neoforged.fancymodloader" && name == "loader";
            let api = matches!(group, "net.minecraftforge" | "net.neoforged")
                && name == "javafmllanguage";
            let v = v.strip_prefix(&format!("{mc}-")).unwrap_or(v);
            if (lang || api) && stable(v) {
                Version::new(v).ok()
            } else {
                None
            }
        };
        let pom = self
            .http
            .get(&format!("{root}.pom"), LIMIT, self.cancel)
            .await?;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&pom)?)?;
        for node in doc.descendants().filter(|n| n.has_tag_name("dependency")) {
            let field = |k: &str| {
                node.children()
                    .find(|n| n.has_tag_name(k))
                    .and_then(|n| n.text())
                    .unwrap_or_default()
                    .trim()
            };
            if let Some(found) =
                read_version(field("groupId"), field("artifactId"), field("version"))
            {
                return Ok(Some(found));
            }
        }
        let rel = format!("installers/{kind}/{artifact}/{stem}-installer.jar");
        let bytes = self
            .artifact(&format!("{root}-installer.jar"), &rel, 96 << 20, true)
            .await?;
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
        for name in ["version.json", "install_profile.json"] {
            let Ok(f) = zip.by_name(name) else { continue };
            let mut bytes = vec![];
            f.take(LIMIT + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 <= LIMIT);
            let d: Value = parse(&bytes)?;
            for section in [&d, &d["versionInfo"]] {
                for lib in section["libraries"].as_array().into_iter().flatten() {
                    let mut it = lib["name"].as_str().unwrap_or_default().split(':');
                    if let (Some(group), Some(name), Some(v)) = (it.next(), it.next(), it.next())
                        && let Some(found) = read_version(group, name, v)
                    {
                        return Ok(Some(found));
                    }
                }
            }
        }
        Ok(None)
    }
    async fn choose(&mut self, jars: &[Vec<Choice>]) -> Result<Descriptor> {
        ensure!(
            !jars.is_empty(),
            "В папке mods нет сведений о Minecraft. Добавьте portable-pack.json с точными версиями."
        );
        let mut families: Vec<_> = jars.iter().flatten().map(|c| c.family).collect();
        families.sort_unstable();
        families.dedup();
        families.retain(|f| {
            jars.iter()
                .all(|jar| jar.iter().any(|c| c.eligible(jar, f)))
                && jars.iter().flatten().any(|c| !c.mc.is_empty())
        });
        ensure!(
            !families.is_empty(),
            "Моды требуют несовместимые загрузчики или не задают версию Minecraft."
        );
        let request = self.http.get(MC, LIMIT, self.cancel);
        #[cfg(test)]
        let request = crate::replies::recorded_or(MC, request);
        let bytes = request.await?;
        let index: Value = parse(&bytes)?;
        let mut games: Vec<_> = index["versions"]
            .as_array()
            .context("Нет списка Minecraft")?
            .iter()
            .filter(|v| v["type"] == "release")
            .filter_map(|v| v["id"].as_str().filter(|id| stable(id)).map(str::to_owned))
            .collect();
        order(&mut games, "");
        for game in games {
            let mc = Version::new(&game)?;
            let mut matches = vec![];
            for &family in &families {
                check(self.cancel)?;
                let choices: Vec<Vec<_>> = jars
                    .iter()
                    .map(|jar| {
                        jar.iter()
                            .filter(|c| c.eligible(jar, family) && all(&mc, &c.mc))
                            .collect()
                    })
                    .collect();
                if choices.iter().any(Vec::is_empty) {
                    continue;
                }
                let mut d = Descriptor {
                    schema_version: 1,
                    minecraft_version: game.clone(),
                    loader: Loader {
                        kind: family.into(),
                        version: None,
                    },
                    java_major_version: None,
                    client_jar: None,
                    preserve_world_settings_on_share: false,
                };
                if !lm_runtime::supports_steam(&self.library.steam, &game, family, false) {
                    continue;
                }
                let releases = match self.releases(family, &game).await {
                    Ok(v) => v,
                    Err(e) if e.to_string().contains("404") => continue,
                    Err(e) => return Err(e),
                };
                for release in releases {
                    check(self.cancel)?;
                    let v = Version::new(
                        release
                            .strip_suffix(&format!("-{game}"))
                            .unwrap_or(&release),
                    )?;
                    let mut valid = choices.clone();
                    let alias = |c: &Choice| family == "quilt" && c.family == "fabric";
                    for jar in &mut valid {
                        jar.retain(|c| alias(c) || all(&v, &c.loader));
                    }
                    if valid.iter().any(Vec::is_empty) {
                        continue;
                    }
                    let needs = |c: &Choice| alias(c) || !c.fabric.is_empty();
                    if valid.iter().flatten().any(|c| needs(c)) {
                        let mut native = valid.clone();
                        for jar in &mut native {
                            jar.retain(|c| !needs(c));
                        }
                        if native.iter().all(|jar| !jar.is_empty())
                            && native.iter().flatten().any(|c| !c.mc.is_empty())
                        {
                            valid = native;
                        } else {
                            let fv = self.alias(&release).await?;
                            for jar in &mut valid {
                                jar.retain(|c| {
                                    all(&fv, &c.fabric) && (!alias(c) || all(&fv, &c.loader))
                                });
                            }
                        }
                    }
                    if valid.iter().any(Vec::is_empty) {
                        continue;
                    }
                    if valid.iter().flatten().any(|c| c.fml.is_some()) {
                        let evidence = self.fml(family, &game, &release).await?;
                        for jar in &mut valid {
                            let mut kept = vec![];
                            for &c in jar.iter() {
                                if c.fml.is_none()
                                    || evidence
                                        .as_ref()
                                        .map(|v| c.fml_accepts(v))
                                        .transpose()?
                                        .unwrap_or(false)
                                {
                                    kept.push(c);
                                }
                            }
                            *jar = kept;
                        }
                    }
                    if valid.iter().any(Vec::is_empty)
                        || !valid.iter().flatten().any(|c| !c.mc.is_empty())
                    {
                        continue;
                    }
                    d.loader.version = Some(release);
                    matches.push(d);
                    break;
                }
            }
            ensure!(
                matches.len() < 2,
                "Неоднозначный загрузчик. Укажите portable-pack.json."
            );
            if let Some(d) = matches.pop() {
                return Ok(d);
            }
        }
        bail!(
            "Нет общего стабильного выпуска Minecraft и загрузчика с поддержкой Steam. Укажите portable-pack.json."
        )
    }
}
impl Library {
    pub async fn ensure_descriptor(
        &self,
        path: &str,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<bool> {
        let _lease = self.lease(path)?;
        self.stopped(path)?;
        self.auto_manifest(path, http, cancel).await
    }
    pub(super) async fn auto_manifest(
        &self,
        path: &str,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<bool> {
        let root = self.pack(path)?;
        let descriptor = under(&root, DESCRIPTOR)?;
        if descriptor.exists() || under(&root, MARKER)?.exists() {
            return Ok(false);
        }
        let (before, jars) = {
            let _disk = http.limits().disk().await;
            let _cpu = http.limits().cpu().await;
            let before = snapshot(&root, cancel)?;
            let mut jars = vec![];
            for (file, digest) in &before {
                check(cancel)?;
                let jar = meta::read_jar(file, digest, &self.metadata)
                    .with_context(|| file.display().to_string())?;
                if !jar.is_empty() {
                    jars.push(jar)
                }
            }
            (before, jars)
        };
        let mut catalogs = Catalogs {
            library: self,
            http,
            cancel,
            maven: HashMap::new(),
        };
        let d = catalogs.choose(&jars).await?;
        check(cancel)?;
        ensure!(
            before == snapshot(&root, cancel)? && !under(&root, MARKER)?.exists(),
            "Состав модов изменился."
        );
        let stage = Stage::new(&self.dir("Personal/Temp")?)?;
        let temp = under(&stage.0, DESCRIPTOR)?;
        let mut data = serde_json::to_vec_pretty(&d)?;
        data.extend_from_slice(b"\r\n");
        write_atomic(&temp, &data)?;
        match fs::hard_link(&temp, &descriptor) {
            Ok(()) => Ok(true),
            Err(_) if descriptor.exists() => Ok(false),
            Err(_) => {
                use std::os::windows::ffi::OsStrExt;
                let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
                // SAFETY: both paths are NUL-terminated, MoveFileW never replaces a descriptor.
                if unsafe {
                    windows_sys::Win32::Storage::FileSystem::MoveFileW(
                        wide(&temp).as_ptr(),
                        wide(&descriptor).as_ptr(),
                    )
                } != 0
                {
                    return Ok(true);
                }
                if descriptor.exists() {
                    return Ok(false);
                }
                Err(std::io::Error::last_os_error().into())
            }
        }
    }
}
