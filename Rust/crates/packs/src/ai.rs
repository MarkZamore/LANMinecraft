use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use url::Url;
#[cfg(all(test, reference_qa, any(ai_cache_qa, matrix_qa)))]
pub(super) mod cache_qa;

const LOCAL: &str = "launcher/local-ai.json";
const CONTEXT: &str = "launcher/launch-context.json";
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Requirements {
    schema_version: u32,
    provider: String,
    model: String,
    mod_id: String,
    mod_path: String,
    mod_sha256: String,
    reserve_memory_mb: u64,
    language: Option<String>,
    recipe_file: String,
    recipe_sha256: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Recipe {
    schema_version: u32,
    provider: String,
    runtime: Runtime,
    model: Model,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Runtime {
    version: String,
    archive_url: String,
    size_bytes: u64,
    sha256: String,
    install_directory: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Model {
    reference: String,
    registry_url: String,
    manifest_sha256: String,
    manifest_base64: String,
    blob_urls: Option<BTreeMap<String, String>>,
}
#[derive(Clone, Debug)]
struct Item {
    path: PathBuf,
    sha: String,
    size: u64,
    url: String,
}
impl Item {
    fn valid(&self) -> Result<bool> {
        Ok(ordinary(&self.path)?
            && self.path.metadata()?.len() == self.size
            && eq(&hash_file(&self.path)?, &self.sha))
    }
    fn additional_space(&self) -> Result<u64> {
        let mut path = self.path.as_os_str().to_owned();
        path.push(".part");
        let partial = PathBuf::from(path);
        if ordinary(&partial)? && partial.is_file() {
            return Ok(self.size.saturating_sub(partial.metadata()?.len()));
        }
        Ok(self.size)
    }
}
#[derive(Clone, Debug)]
pub(super) struct Plan {
    requirements: Requirements,
    files: Vec<Item>,
    cache: PathBuf,
    install: String,
    manifest: PathBuf,
    bytes: Vec<u8>,
    digest: String,
}

fn https(s: &str) -> Result<Url> {
    let u = Url::parse(s)?;
    ensure!(
        u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
            && u.host_str().is_some()
    );
    Ok(u)
}
fn reference(s: &str, registry: &Url) -> Result<(String, String)> {
    ensure!(s.len() <= 256 && registry.path() == "/" && registry.query().is_none());
    let (repo, tag) = s.rsplit_once(':').context("Не задан тег модели")?;
    let valid = |s: &str| {
        s.len() <= 128
            && segment(s)
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    };
    ensure!(valid(tag) && !tag.starts_with(['.', '-']));
    let mut parts: Vec<_> = repo.split('/').collect();
    ensure!(
        parts.len() <= 8
            && parts.iter().all(|p| valid(p)
                && !p.starts_with(['.', '-', '_'])
                && p.to_ascii_lowercase() == *p)
    );
    if parts.len() > 1 && parts[0].contains('.') {
        ensure!(registry.host_str() == Some(parts.remove(0)));
    }
    if parts.len() == 1 {
        parts.insert(0, "library");
    }
    Ok((parts.join("/"), tag.to_owned()))
}
impl Plan {
    pub(crate) fn reserve_memory_mb(&self) -> u32 {
        // read() validates this field against 512..=131072.
        self.requirements.reserve_memory_mb as u32
    }
    pub fn read(
        library: &Library,
        entries: &[PackFile],
        root: &Path,
        stage: Option<&Path>,
    ) -> Result<Option<Self>> {
        Self::read_metadata(library, entries, root, stage, None)
    }

    pub(crate) fn read_metadata(
        library: &Library,
        entries: &[PackFile],
        root: &Path,
        stage: Option<&Path>,
        memory: Option<&HashMap<String, Vec<u8>>>,
    ) -> Result<Option<Self>> {
        if !entries.iter().any(|f| f.path == LOCAL) {
            return Ok(None);
        }
        let metadata = |name: &str, max: u64| -> Result<Vec<u8>> {
            let spec = entries
                .iter()
                .find(|f| f.path == name)
                .context("В манифесте нет рецепта ИИ")?;
            let mut path = under(root, name)?;
            if let Some(s) = stage {
                let p = under(s, name)?;
                if p.is_file() {
                    path = p;
                }
            }
            let b = match memory.and_then(|cache| cache.get(name)) {
                Some(bytes) => {
                    ensure!(bytes.len() as u64 <= max, "Превышен размер {name}");
                    bytes.clone()
                }
                None => read(&path, max)?,
            };
            ensure!(eq(&spec.sha256, &sha(&b)), "Изменились параметры ИИ");
            Ok(b)
        };
        let settings = metadata(LOCAL, 65536)?;
        let r: Requirements = parse(&settings)?;
        ensure!(
            r.schema_version == 1
                && r.provider == "ollama"
                && (512..=131072).contains(&r.reserve_memory_mb)
        );
        ensure!(
            regex::Regex::new("^[a-z][a-z0-9_]{1,63}$")?.is_match(&r.mod_id)
                && r.language.as_ref().is_none_or(|v| v.len() <= 32)
        );
        ensure!(
            r.mod_path.starts_with("mods/")
                && r.mod_path.matches('/').count() == 1
                && r.mod_path.to_lowercase().ends_with(".jar")
                && entries
                    .iter()
                    .any(|f| f.path == r.mod_path && eq(&f.sha256, &r.mod_sha256)),
            "Нет закреплённого мода локального ИИ"
        );
        ensure!(r.recipe_file.starts_with("launcher/") && r.recipe_file.ends_with(".json"));
        let raw = metadata(&r.recipe_file, 128 * 1024)?;
        ensure!(eq(&sha(&raw), &r.recipe_sha256));
        let recipe: Recipe = parse(&raw)?;
        let model = recipe.model;
        let rt = recipe.runtime;
        ensure!(
            recipe.schema_version == 1 && recipe.provider == "ollama" && model.reference == r.model
        );
        ensure!(
            regex::Regex::new("^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$")?.is_match(&rt.version)
                && valid_hex(&rt.sha256)
                && rt.size_bytes > 0
        );
        relative(&rt.install_directory)?;
        https(&rt.archive_url)?;
        let reg = https(&model.registry_url)?;
        let (repo, tag) = reference(&model.reference, &reg)?;
        let cache = library.dir("Launcher/LocalAI")?;
        let manifest = under(
            &cache,
            &format!("models/manifests/{}/{repo}/{tag}", reg.host_str().unwrap()),
        )?;
        let bytes = STANDARD.decode(model.manifest_base64)?;
        ensure!(bytes.len() <= 65536 && eq(&sha(&bytes), &model.manifest_sha256));
        let doc: Value = parse(&bytes)?;
        ensure!(doc["schemaVersion"] == 2);
        let layers = doc["layers"].as_array().context("Нет слоёв модели")?;
        ensure!((1..32).contains(&layers.len()));
        let mut files = vec![Item {
            path: under(&cache, &format!("downloads/{}.zip", rt.sha256))?,
            sha: rt.sha256,
            size: rt.size_bytes,
            url: rt.archive_url,
        }];
        let mut seen = HashSet::new();
        for layer in std::iter::once(&doc["config"]).chain(layers) {
            let hash = layer["digest"]
                .as_str()
                .and_then(|s| s.strip_prefix("sha256:"))
                .context("Не указан SHA-256")?;
            let size = layer["size"].as_u64().context("Не задан размер")?;
            ensure!(valid_hex(hash) && seen.insert(hash) && size > 0);
            let url = match &model.blob_urls {
                Some(urls) => urls.get(hash).context("Нет ссылки на слой")?.clone(),
                None => reg
                    .join(&format!("v2/{repo}/blobs/sha256:{hash}"))?
                    .to_string(),
            };
            https(&url)?;
            files.push(Item {
                path: under(&cache, &format!("models/blobs/sha256-{hash}"))?,
                sha: hash.to_owned(),
                size,
                url,
            });
        }
        ensure!(model.blob_urls.is_none_or(|m| m.len() == seen.len()));
        Ok(Some(Self {
            requirements: r,
            files,
            cache,
            manifest,
            bytes,
            install: rt.install_directory,
            digest: sha(&settings),
        }))
    }
    pub fn pending(&self) -> Result<u64> {
        let mut sum = 0u64;
        for item in &self.files {
            if !item.valid()? {
                sum = sum
                    .checked_add(item.size)
                    .context("Слишком большая модель")?;
            }
        }
        Ok(sum)
    }
    pub async fn ensure(
        &self,
        http: &Http,
        cancel: &AtomicBool,
        tick: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        let _lock = Lease::new(&under(&self.cache, "prepare.lock")?)?;
        let mut missing = Vec::new();
        let mut pending = 0u64;
        for item in &self.files {
            check(cancel)?;
            let valid = {
                let _disk = http.limits().disk().await;
                let _cpu = http.limits().cpu().await;
                item.valid()?
            };
            if valid {
                continue;
            }
            pending = pending
                .checked_add(item.additional_space()?)
                .context("Слишком большая модель")?;
            missing.push(item);
        }
        if !missing.is_empty() {
            free_space(&self.cache, pending.saturating_add(64 << 20))?;
        }
        let mut verified = 0u64;
        for item in missing {
            check(cancel)?;
            fs::create_dir_all(item.path.parent().unwrap())?;
            http.download_resumable_position(
                &item.url,
                &item.path,
                item.size,
                &item.sha,
                cancel,
                &|position| tick(verified.saturating_add(position)),
            )
            .await
            .inspect_err(|_| tick(verified))?;
            verified = verified.saturating_add(item.size);
        }
        Ok(())
    }
    fn verify(&self, pack: &Path, instance: &Path) -> Result<()> {
        let req = &self.requirements;
        ensure!(
            hash_file(&under(pack, LOCAL)?)? == self.digest
                && eq(
                    &hash_file(&under(pack, &req.recipe_file)?)?,
                    &req.recipe_sha256
                )
        );
        for root in [pack, instance] {
            let path = under(root, &req.mod_path)?;
            ensure!(eq(&hash_file(&path)?, &req.mod_sha256));
            let mut zip = zip::ZipArchive::new(File::open(path)?)?;
            let meta = zip.by_name("META-INF/mods.toml")?;
            let mut s = String::new();
            meta.take(65537).read_to_string(&mut s)?;
            ensure!(s.len() <= 65536);
            let spec: toml::Value = toml::from_str(&s)?;
            ensure!(
                spec.get("mods")
                    .and_then(|v| v.as_array())
                    .is_some_and(|mods| mods
                        .iter()
                        .any(|m| m.get("modId").and_then(|v| v.as_str()) == Some(&req.mod_id)))
            );
        }
        Ok(())
    }
    fn install_runtime(&self, home: &Path) -> Result<()> {
        let native = under(home, &self.install)?;
        let dst = under(&native, "current")?;
        let mut zip = zip::ZipArchive::new(File::open(&self.files[0].path)?)?;
        let mut size = 0u64;
        let mut names = BTreeMap::new();
        ensure!(zip.len() < 100000);
        for i in 0..zip.len() {
            let f = zip.by_index(i)?;
            let path = f.name()?;
            let name = path.trim_end_matches('/');
            relative(name)?;
            ensure!(!f.is_symlink());
            if f.is_dir() {
                continue;
            }
            ensure!(names.insert(name.to_uppercase(), i).is_none());
            size = size.saturating_add(f.size());
            ensure!(size <= 8u64 << 30);
        }
        ensure!(names.contains_key("OLLAMA.EXE"));
        let cancel = AtomicBool::new(false);
        let mut valid = dst.is_dir() && walk(&dst, |_| true)?.len() == names.len();
        for i in names.values() {
            if !valid {
                break;
            }
            let mut f = zip.by_index(*i)?;
            let p = under(&dst, &f.name()?)?;
            let n = f.size();
            valid = p.is_file()
                && p.metadata()?.len() == n
                && hash_file(&p)? == copy_checked(&mut f, std::io::sink(), n, &cancel)?;
        }
        if valid {
            return Ok(());
        }
        free_space(&native, size + (64 << 20))?;
        let tmp = Stage::new(&native)?;
        for i in names.values() {
            let mut f = zip.by_index(*i)?;
            let p = under(&tmp.0, &f.name()?)?;
            fs::create_dir_all(p.parent().unwrap())?;
            let n = f.size();
            let hash = copy_checked(&mut f, File::create_new(&p)?, n, &cancel)?;
            ensure!(hash_file(&p)? == hash);
        }
        let backup = Stage::new(&native)?;
        let previous = under(&backup.0, "previous")?;
        if dst.is_dir() {
            fs::rename(&dst, &previous)?;
        }
        if let Err(err) = fs::rename(&tmp.0, &dst) {
            if previous.exists() && fs::rename(previous, &dst).is_err() {
                std::mem::forget(backup);
            }
            return Err(err.into());
        }
        Ok(())
    }
}
impl PreparedPack {
    pub fn reserve_memory_mb(&self) -> u64 {
        self.ai
            .as_ref()
            .map_or(0, |p| p.requirements.reserve_memory_mb)
    }
    pub fn prepare_ai(&self, java_home: &Path) -> Result<BTreeMap<String, String>> {
        let mut env = BTreeMap::new();
        let mut values = BTreeMap::new();
        let context = under(&self.pack_dir, CONTEXT)?;
        if let Some(plan) = &self.ai {
            let minecraft = self
                .pack_dir
                .parent()
                .and_then(Path::parent)
                .context("Не найден корень игры")?;
            ensure!(safe_join(minecraft, java_home.strip_prefix(minecraft)?)? == java_home);
            let _guard = Lease::new(&under(&plan.cache, "prepare.lock")?)?;
            ensure!(!under(&self.pack_dir, PENDING)?.exists() && plan.pending()? == 0);
            plan.verify(&self.pack_dir, &self.instance_dir)?;
            plan.install_runtime(java_home)?;
            fs::create_dir_all(plan.manifest.parent().unwrap())?;
            if !read(&plan.manifest, 65536).is_ok_and(|bytes| bytes == plan.bytes) {
                write_atomic(&plan.manifest, &plan.bytes)?;
            }
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
            let addr = listener.local_addr()?.to_string();
            values.insert("localAi.endpoint", format!("http://{addr}"));
            env.insert("OLLAMA_HOST".into(), addr);
            env.insert(
                "OLLAMA_MODELS".into(),
                under(&plan.cache, "models")?.to_string_lossy().into_owned(),
            );
            for (name, value) in [
                ("OLLAMA_NO_CLOUD", "true"),
                ("OLLAMA_NUM_PARALLEL", "1"),
                ("OLLAMA_MAX_LOADED_MODELS", "1"),
            ] {
                env.insert(name.into(), value.into());
            }
        }
        let runtime = under(&self.instance_dir, "launcher-runtime/launch-context.json")?;
        if context.is_file() {
            let data: Value = load(&context, 65536)?;
            ensure!(
                data["schemaVersion"] == 1
                    && data["requests"] == json!(["localAi.endpoint"])
                    && !values.is_empty(),
                "Неподдерживаемый контекст запуска."
            );
            save(&runtime, &json!({"schemaVersion":1,"values":values}))?;
        } else if runtime.exists() {
            fs::remove_file(runtime)?;
        }
        Ok(env)
    }
}

#[cfg(test)]
mod launch_checks;
