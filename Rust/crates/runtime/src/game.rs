//! Resolve the inherited Mojang profile before constructing any process.
use crate::{Preparation, catalog::Components, loaders, receipts, store::*};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, TryStreamExt, stream};
use lm_io::{safe_join, write_atomic};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Mutex, atomic::Ordering},
};

pub struct Profile {
    pub id: String,
    pub base: Value,
    pub child: Value,
    pub classpath: Vec<PathBuf>,
    pub natives: PathBuf,
    pub virtual_assets: bool,
    pub openal: Option<(PathBuf, String)>,
}
impl Profile {
    pub fn main(&self) -> Result<&str> {
        self.child["mainClass"]
            .as_str()
            .map_or_else(|| text(&self.base, "mainClass"), Ok)
    }
}
pub fn allowed(row: &Value, window: bool) -> bool {
    let Some(rules) = row["rules"].as_array() else {
        return true;
    };
    let mut allowed = false;
    for rule in rules {
        let os = &rule["os"];
        if os["name"].as_str().is_some_and(|n| n != "windows")
            || os["arch"]
                .as_str()
                .is_some_and(|n| !matches!(n, "x86_64" | "x64" | "amd64"))
            || os["version"].as_str().is_some_and(|n| !n.contains("10"))
        {
            continue;
        }
        if let Some(flags) = rule["features"].as_object()
            && flags
                .iter()
                .any(|(k, v)| v.as_bool() != Some(k == "has_custom_resolution" && window))
        {
            continue;
        }
        allowed = rule["action"] == "allow";
    }
    allowed
}
pub fn profile_path(root: &Path, id: &str) -> Result<PathBuf> {
    let name = segment(id)?;
    safe_join(
        root,
        &Path::new("versions")
            .join(name)
            .join(format!("{name}.json")),
    )
}
pub fn maven_path(name: &str, classifier: Option<&str>) -> Result<String> {
    let (name, ext) = name.split_once('@').unwrap_or((name, "jar"));
    let fields: Vec<_> = name.split(':').collect();
    ensure!((3..=4).contains(&fields.len()), "Неверный адрес Maven");
    for field in &fields {
        segment(field)?;
    }
    segment(ext)?;
    let group = fields[0].replace('.', "/");
    let (artifact, version) = (fields[1], fields[2]);
    let suffix = classifier
        .or(fields.get(3).copied())
        .map(|s| format!("-{s}"))
        .unwrap_or_default();
    Ok(format!(
        "{group}/{artifact}/{version}/{artifact}-{version}{suffix}.{ext}"
    ))
}
pub fn artifact(dest: PathBuf, spec: &Value) -> Result<FileSpec> {
    let source = url(text(spec, "url")?)?;
    let hash = text(spec, "sha1")?;
    verify_hex(hash, 40)?;
    Ok(FileSpec {
        dest,
        source: source.to_string(),
        size: Some(
            spec["size"]
                .as_u64()
                .context("Неизвестный размер файла Minecraft")?,
        ),
        digest: Some(hash.into()),
    })
}
fn library(root: &Path, line: &Value, native: Option<&str>) -> Result<FileSpec> {
    let info = if let Some(classifier) = native {
        &line["downloads"]["classifiers"][classifier]
    } else {
        &line["downloads"]["artifact"]
    };
    let rel = match info["path"].as_str() {
        Some(path) => path.to_owned(),
        None => maven_path(text(line, "name")?, native)?,
    };
    let dest = safe_join(root, &Path::new("libraries").join(&rel))?;
    let source = if let Some(url) = info["url"].as_str() {
        url.to_owned()
    } else {
        let repo = line["url"]
            .as_str()
            .unwrap_or("https://libraries.minecraft.net");
        format!("{}/{rel}", repo.trim_end_matches('/'))
    };
    let pin = if info.is_null() && native.is_none() {
        line
    } else {
        info
    };
    Ok(FileSpec {
        dest,
        source,
        size: pin["size"].as_u64().filter(|n| *n > 0),
        digest: pin["sha1"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| pin["sha256"].as_str())
            .map(str::to_owned),
    })
}
#[derive(Default)]
pub struct Libraries {
    pub files: Vec<FileSpec>,
    pub classpath: Vec<PathBuf>,
    pub natives: Vec<(PathBuf, Vec<String>)>,
    pub lwjgl2: bool,
}
pub fn libraries(shared: &Path, base: &Value, child: &Value) -> Result<Libraries> {
    let mut libraries = Libraries::default();
    let mut keys = BTreeSet::new();
    for doc in [child, base] {
        for line in doc["libraries"].as_array().into_iter().flatten() {
            if !allowed(line, false) || line["clientreq"] == false {
                continue;
            }
            let name = text(line, "name")?;
            if name.starts_with("org.lwjgl.lwjgl:lwjgl:2.") {
                libraries.lwjgl2 = true;
            }
            if let Some(native) = line["natives"]["windows"].as_str() {
                let classifier = native.replace("\u{24}{arch}", "64");
                let item = library(shared, line, Some(&classifier))?;
                let exclude = line["extract"]["exclude"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect();
                libraries.natives.push((item.dest.clone(), exclude));
                libraries.files.push(item);
            }
            if !line["natives"].is_null() && line["downloads"]["artifact"].is_null() {
                continue;
            }
            let item = library(shared, line, None)?;
            let mut parts = name.split(':');
            let key = (parts.next(), parts.next(), parts.nth(1));
            if keys.insert(key) {
                libraries.classpath.push(item.dest.clone());
            }
            libraries.files.push(item);
        }
    }
    let profile = if child.is_null() { base } else { child };
    let jar = segment(profile["jar"].as_str().unwrap_or(text(profile, "id")?))?;
    libraries.classpath.push(safe_join(
        shared,
        &Path::new("versions").join(jar).join(format!("{jar}.jar")),
    )?);
    Ok(libraries)
}

/// The contribution of a file is replaced, never added twice on retry.
/// Parallel files keep their own progress when one mirror fails.
struct BatchProgress {
    files: Vec<(u64, u64)>,
    done: u64,
    total: u64,
}
impl BatchProgress {
    fn new(sizes: impl Iterator<Item = Option<u64>>) -> Result<Self> {
        let mut total = 0u64;
        let mut files = Vec::new();
        for size in sizes {
            let size = size.unwrap_or(0);
            total = total
                .checked_add(size)
                .context("Слишком большой размер установки")?;
            files.push((0, size));
        }
        Ok(Self {
            files,
            done: 0,
            total,
        })
    }
    fn replace(&mut self, index: usize, bytes: u64, expected: Option<u64>) -> (u64, u64) {
        let (old, size) = &mut self.files[index];
        if let Some(n) = expected
            && let Some(total) = (self.total - *size).checked_add(n)
        {
            self.total = total;
            *size = n;
        }
        self.done -= *old;
        *old = bytes.min(*size);
        self.done += *old;
        (self.done, self.total)
    }
}

#[test]
fn download_progress_replaces_a_discarded_mirror_without_losing_other_files() {
    let mut batch = BatchProgress::new([Some(100), None].into_iter()).unwrap();
    assert_eq!(batch.replace(0, 100, Some(100)), (100, 100));
    assert_eq!(batch.replace(1, 50, Some(70)), (150, 170));
    assert_eq!(batch.replace(0, 0, Some(100)), (50, 170));
    assert_eq!(batch.replace(0, 30, Some(100)), (80, 170));
    assert_eq!(batch.replace(0, 30, Some(100)), (80, 170));
    assert_eq!(batch.replace(1, 0, None), (30, 170));
    assert_eq!(batch.replace(1, 70, Some(70)), (100, 170));
    assert_eq!(batch.replace(0, 100, Some(100)), (170, 170));
}

pub async fn install(
    ctx: &Preparation<'_>,
    files: &[FileSpec],
    label: &str,
    mirrors: &Value,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let unique: Vec<_> = files
        .iter()
        .filter(|item| seen.insert(&item.dest))
        .collect();
    let pending: Vec<FileSpec> = stream::iter(unique.chunks(32))
        .map(|chunk| async move {
            ctx.request.check()?;
            let work: Vec<FileSpec> = chunk.iter().map(|s| (*s).clone()).collect();
            let disk = ctx.http.limits().disk().await;
            let cpu = ctx.http.limits().cpu().await;
            let cancel = ctx.request.cancel.clone();
            tokio::task::spawn_blocking(move || -> Result<Vec<FileSpec>> {
                let (_disk, _cpu) = (disk, cpu);
                let mut missing = Vec::new();
                for item in work {
                    ensure!(!cancel.load(Ordering::Acquire), "Проверка файлов отменена");
                    if !item.valid() {
                        missing.push(item);
                    }
                }
                Ok(missing)
            })
            .await?
        })
        .buffered(ctx.http.limits().width())
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .flatten()
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    let progress = BatchProgress::new(pending.iter().map(|item| item.size))?;
    ctx.report_bytes(label, 0, progress.total);
    let batch = &Mutex::new(progress);
    stream::iter(pending.iter().enumerate())
        .map(|(index, item)| async move {
            let report = |done, expected| {
                let mut batch = batch.lock().unwrap_or_else(|e| e.into_inner());
                let (n, total) = batch.replace(index, done, expected);
                ctx.report_bytes(label, n, total);
            };
            if let (Some(hash), Some(size)) = (&item.digest, item.size)
                && item.source.starts_with("https://libraries.minecraft.net/")
                && let Some(mirror) = mirrors.get(hash)
            {
                let source = text(mirror, "url")?;
                ensure!(
                    source.starts_with("https://github.com/")
                        && source.contains("/releases/download/")
                        && source.ends_with(".jar"),
                    "Недопустимый адрес зеркала"
                );
                let tmp = OwnedPath::directory(&ctx.runtime, ".mirror")?;
                let pin = FileSpec::pinned(
                    tmp.0.join("payload.jar"),
                    source,
                    size,
                    text(mirror, "sha256")?,
                )?;
                if pin.download(ctx, &report).await.is_ok()
                    && matches(&pin.dest, Some(size), Some(hash))
                {
                    write_atomic(&item.dest, &read(&pin.dest, size)?)?;
                    return Ok(());
                }
            }
            item.download(ctx, &report).await
        })
        .buffer_unordered(ctx.http.limits().width())
        .try_collect::<Vec<_>>()
        .await?;
    let total = batch.lock().unwrap_or_else(|e| e.into_inner()).total;
    ctx.report_bytes(label, total, total);
    Ok(())
}

async fn base_profile(ctx: &Preparation<'_>, path: &Path, verified: bool) -> Result<Value> {
    if verified
        && let Ok(v) = json_file(path, 8 << 20)
        && v["id"] == ctx.desc.game
        && v["downloads"]["client"].is_object()
    {
        return Ok(v);
    }
    let meta: Value = serde_json::from_slice(
        &ctx.get(
            "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
            8 << 20,
        )
        .await?,
    )?;
    let record = meta["versions"]
        .as_array()
        .and_then(|vs| vs.iter().find(|v| v["id"] == ctx.desc.game))
        .context("Выпуск Minecraft не найден в каталоге Mojang")?;
    let src = url(text(record, "url")?)?;
    ensure!(
        matches!(
            src.host_str(),
            Some("piston-meta.mojang.com" | "launchermeta.mojang.com")
        ),
        "Некорректный источник описания Minecraft"
    );
    let data = ctx.get(src.as_str(), 8 << 20).await?;
    ensure!(
        format!("{:x}", Sha1::digest(&data)) == text(record, "sha1")?,
        "Описание Minecraft не прошло проверку"
    );
    let base: Value = serde_json::from_slice(&data)?;
    ensure!(base["id"] == ctx.desc.game, "Неверная версия Minecraft");
    write_atomic(path, &data)?;
    Ok(base)
}
fn extract_natives(dest: &Path, libs: &Libraries) -> Result<Option<(PathBuf, String)>> {
    fs::create_dir_all(dest)?;
    let mut openal = None;
    let mut lwjgl_openal = None;
    // In 558 the last eligible archive wins, including Legacy Fabric's patched DLLs.
    for (path, exclude) in libs.natives.iter().rev() {
        let mut zip = zip::ZipArchive::new(File::open(path)?)?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name()?.into_owned();
            if entry.is_dir() || exclude.iter().any(|p| name.starts_with(p)) {
                continue;
            }
            ensure!(
                !entry.is_symlink() && entry.enclosed_name().is_some() && entry.size() <= 128 << 20,
                "Некорректный нативный архив"
            );
            let file = safe_join(dest, Path::new(&name))?;
            let mut bytes = Vec::new();
            entry
                .by_ref()
                .take((128 << 20) + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 == entry.size(),
                "Недопустимый размер DLL"
            );
            write_atomic(&file, &bytes)?;
            if libs.lwjgl2 && name.eq_ignore_ascii_case("OpenAL-amd64.dll") {
                openal = Some((file, sha256(&bytes)));
            } else if libs.lwjgl2 && name.eq_ignore_ascii_case("OpenAL64.dll") {
                lwjgl_openal = Some((file, sha256(&bytes)));
            }
        }
    }
    Ok(openal.or(lwjgl_openal))
}
fn store_path(ctx: &Preparation<'_>, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(&ctx.launcher)?
        .to_string_lossy()
        .replace('\\', "/"))
}
/// Fabric and Quilt profile entries often contain only Maven coordinates.
/// An existing file at those coordinates does not prove its contents.
fn bind_receipt(item: &mut FileSpec, saved: &Value) -> Result<bool> {
    if item.digest.is_some() {
        return Ok(true);
    }
    if let (Some(hash), Some(size)) = (saved["sha256"].as_str(), saved["sizeBytes"].as_u64()) {
        verify_hex(hash, 64)?;
        ensure!(
            size > 0 && item.size.is_none_or(|n| n == size),
            "Неверный размер библиотеки"
        );
        item.digest = Some(hash.to_owned());
        item.size = Some(size);
        return Ok(true);
    }
    Ok(false)
}
async fn bind_libraries(
    ctx: &Preparation<'_>,
    previous: &Value,
    items: &mut [FileSpec],
) -> Result<()> {
    let mut refreshed = BTreeSet::new();
    for item in items {
        ctx.request.check()?;
        let saved = &previous["files"][store_path(ctx, &item.dest)?];
        if !bind_receipt(item, saved)?
            && item.dest.try_exists()?
            && !item.source.is_empty()
            && refreshed.insert(item.dest.clone())
        {
            item.download(ctx, &|_, _| {}).await?;
        }
    }
    Ok(())
}
fn file_ticks(path: &Path) -> Result<u64> {
    Ok(path.metadata()?.last_write_time() + 504_911_232_000_000_000)
}
fn write_receipt(
    ctx: &Preparation<'_>,
    components: &Components,
    profile: &str,
    client: &Path,
    paths: &BTreeSet<PathBuf>,
    previous: &Value,
    key: &str,
) -> Result<()> {
    let mut files = BTreeMap::new();
    for path in paths {
        ctx.request.check()?;
        let rel = store_path(ctx, path)?;
        let size = path.metadata()?.len();
        let ticks = file_ticks(path)?;
        let old = &previous["files"][&rel];
        let row = if old["sizeBytes"] == size
            && old["lastWriteUtcTicks"] == ticks
            && old["sha256"].is_string()
        {
            old.clone()
        } else {
            json!({"sizeBytes":size,"lastWriteUtcTicks":ticks,"sha256":hash_file(path,false)?})
        };
        files.insert(rel, row);
    }
    if previous["schemaVersion"] == 6
        && previous["descriptorHash"] == ctx.desc.hash
        && previous["profileId"] == profile
        && previous["javaRuntimeId"] == components.java["runtimeId"]
        && previous["files"].as_object().is_some_and(|saved| {
            saved.len() == files.len()
                && files
                    .iter()
                    .all(|(key, value)| saved.get(key) == Some(value))
        })
    {
        return receipts::write(ctx, previous, key);
    }
    let (size, ticks, digest) = if ctx.desc.client.is_empty() {
        (0, 0, String::new())
    } else {
        let path = safe_join(&ctx.request.pack, Path::new(&ctx.desc.client))?;
        (
            path.metadata()?.len(),
            file_ticks(&path)?,
            hash_file(&path, true)?,
        )
    };
    let state = json!({
        "schemaVersion":6,"descriptorHash":ctx.desc.hash,"profileId":profile,"javaPathRelativePath":"",
        "librarySourceKey":key,
        "javaRuntimeId":components.java["runtimeId"],"javaVersion":components.java["javaVersion"],
        "clientJarRelativePath":store_path(ctx,client)?,"sourceClientJarSizeBytes":size,"sourceClientJarLastWriteUtcTicks":ticks,
        "sourceClientJarSha1":digest,"preparedAtUtc":chrono::Utc::now().to_rfc3339(),"files":files
    });
    write_json(
        &safe_join(&ctx.runtime, Path::new(".portable-runtime.json"))?,
        &state,
    )?;
    receipts::write(ctx, &state, key)
}
fn asset_index<'a>(shared: &Path, base: &'a Value) -> Result<(&'a str, PathBuf)> {
    let id = segment(text(&base["assetIndex"], "id")?)?;
    let index = safe_join(shared, Path::new(&format!("assets/indexes/{id}.json")))?;
    Ok((id, index))
}

fn game_labels(
    shared: &Path,
    base: &Value,
    client: Option<&FileSpec>,
    files: &[FileSpec],
) -> [String; 2] {
    // Label planning must not do a second hash pass or require a network
    // probe. Inconclusive metadata leaves the single Minecraft caption.
    fn missing(file: &FileSpec) -> bool {
        match fs::symlink_metadata(&file.dest) {
            Ok(m) => m.is_file() && file.size.is_some_and(|size| m.len() != size),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }
    let split = client.is_some_and(missing)
        && (files.iter().any(missing)
            || asset_index(shared, base)
                .is_ok_and(|(_, path)| matches!(path.try_exists(), Ok(false))));
    crate::stage_labels("Minecraft", split)
}

#[test]
fn download_progress_numbers_minecraft_only_if_the_official_client_and_files_are_missing()
-> Result<()> {
    let exe = std::env::current_exe()?;
    let root = OwnedPath::directory(exe.parent().unwrap(), "game-labels")?;
    let client = FileSpec {
        dest: root.0.join("client.jar"),
        source: String::new(),
        size: Some(4),
        digest: None,
    };
    let files = [FileSpec {
        dest: root.0.join("library.jar"),
        ..client.clone()
    }];
    let labels = |subject, files: &[FileSpec]| game_labels(&root.0, &Value::Null, subject, files);
    let plain = ["Minecraft", "Minecraft"];
    assert_eq!(labels(None, &files), plain);
    assert_eq!(labels(Some(&client), &[]), plain);
    assert_eq!(
        labels(Some(&client), &files),
        ["Minecraft 1/2", "Minecraft 2/2"]
    );
    fs::write(&client.dest, b"data")?;
    assert_eq!(labels(Some(&client), &files), plain);
    Ok(())
}

async fn assets(
    ctx: &Preparation<'_>,
    base: &Value,
    paths: &mut BTreeSet<PathBuf>,
    old: &Value,
    label: &str,
) -> Result<bool> {
    let (id, index) = asset_index(&ctx.shared, base)?;
    // 558 may have applied launcher icons to a verified index. Its receipt pins the derived bytes.
    if !old["files"][store_path(ctx, &index)?]["sha256"]
        .as_str()
        .is_some_and(|hash| matches(&index, None, Some(hash)))
    {
        artifact(index.clone(), &base["assetIndex"])?
            .ensure(ctx, label)
            .await?;
    }
    let meta = json_file(&index, 32 << 20)?;
    paths.insert(index);
    let virtual_assets = meta["virtual"] == true;
    let mut files = Vec::new();
    let mut copies = Vec::new();
    for (name, item) in meta["objects"]
        .as_object()
        .context("Не найден индекс ресурсов Minecraft")?
    {
        ctx.request.check()?;
        let hash = text(item, "hash")?;
        verify_hex(hash, 40)?;
        let size = item["size"]
            .as_u64()
            .context("Неизвестный размер ресурса")?;
        let suffix = format!("{}/{hash}", &hash[..2]);
        let dest = safe_join(&ctx.shared, Path::new(&format!("assets/objects/{suffix}")))?;
        paths.insert(dest.clone());
        if virtual_assets || meta["map_to_resources"] == true {
            ensure!(!name.contains('\\'), "Неверный путь ресурса");
            for folder in [
                virtual_assets.then(|| format!("assets/virtual/{id}")),
                (meta["map_to_resources"] == true).then(|| "resources".to_string()),
            ]
            .into_iter()
            .flatten()
            {
                copies.push((
                    dest.clone(),
                    safe_join(&ctx.shared, &Path::new(&folder).join(name))?,
                    hash,
                    size,
                ));
            }
        }
        files.push(FileSpec {
            dest,
            source: format!("https://resources.download.minecraft.net/{suffix}"),
            size: Some(size),
            digest: Some(hash.to_owned()),
        });
    }
    install(ctx, &files, label, &Value::Null).await?;
    for (src, dest, hash, size) in copies {
        ctx.request.check()?;
        if !matches(&dest, Some(size), Some(hash)) {
            ensure!(
                matches(&src, Some(size), Some(hash)),
                "Повреждён ресурс игры"
            );
            write_atomic(&dest, &read(&src, size)?)?;
        }
    }
    Ok(virtual_assets)
}

pub async fn prepare(
    ctx: &Preparation<'_>,
    components: &Components,
    java: &Path,
) -> Result<Profile> {
    let game = &ctx.desc.game;
    let (mirrors, source_key) = receipts::sources(&ctx.request.pack)?;
    let old = receipts::read(ctx, &source_key)?;
    let base_path = profile_path(&ctx.shared, game)?;
    let base = base_profile(ctx, &base_path, !old.is_null()).await?;
    let mut paths = BTreeSet::from([base_path]);
    let dest = safe_join(
        &ctx.shared,
        Path::new(&format!("versions/{game}/{game}.jar")),
    )?;
    let client = artifact(dest.clone(), &base["downloads"]["client"])?;
    ensure!(
        matches!(
            url(&client.source)?.host_str(),
            Some("piston-data.mojang.com" | "launcher.mojang.com")
        ),
        "Неофициальный адрес клиента Minecraft"
    );
    let mut files = libraries(&ctx.shared, &base, &Value::Null)?.files;
    let log = &base["logging"]["client"]["file"];
    if log.is_object() {
        let target = safe_join(
            &ctx.shared,
            &Path::new("assets/log_configs").join(segment(text(log, "id")?)?),
        )?;
        files.push(artifact(target, log)?);
    }
    let [client_label, files_label] = game_labels(
        &ctx.shared,
        &base,
        ctx.desc.client.is_empty().then_some(&client),
        &files,
    );
    if ctx.desc.client.is_empty() {
        client.ensure(ctx, &client_label).await?;
    } else {
        let source = safe_join(&ctx.request.pack, Path::new(&ctx.desc.client))?;
        ensure!(
            matches(&source, client.size, client.digest.as_deref()),
            "JAR сборки не совпадает с клиентом Mojang"
        );
        ensure!(
            zip::ZipArchive::new(File::open(&source)?)?
                .by_name("net/minecraft/client/main/Main.class")
                .is_ok(),
            "В JAR нет клиента Minecraft"
        );
        if !client.valid() {
            write_atomic(&dest, &read(&source, 512 << 20)?)?;
        }
    }
    paths.insert(dest.clone());
    install(ctx, &files, &files_label, &mirrors).await?;
    paths.extend(files.into_iter().map(|f| f.dest));
    let virtual_assets = assets(ctx, &base, &mut paths, &old, &files_label).await?;
    let (child, loader_files) =
        loaders::prepare(ctx, components, java, &base, &old, &mut paths).await?;
    let id = if child.is_null() {
        game.clone()
    } else {
        text(&child, "id")?.to_owned()
    };
    let mut libs = libraries(&ctx.shared, &base, &child)?;
    bind_libraries(ctx, &old, &mut libs.files).await?;
    install(ctx, &libs.files, &loader_files, &mirrors).await?;
    paths.extend(libs.files.iter().map(|f| f.dest.clone()));
    let natives = safe_join(
        &ctx.shared,
        &Path::new("versions").join(&id).join("natives"),
    )?;
    let folder = natives.clone();
    let disk = ctx.http.limits().disk().await;
    let cpu = ctx.http.limits().cpu().await;
    let (openal, classpath) = tokio::task::spawn_blocking(move || -> Result<_> {
        let (_disk, _cpu) = (disk, cpu);
        Ok((extract_natives(&folder, &libs)?, libs.classpath))
    })
    .await??;
    if let Some(info) = base["downloads"].get("client_mappings") {
        let map = safe_join(
            &ctx.shared,
            Path::new(&format!(
                "libraries/net/minecraft/client/{game}/client-{game}-mappings.txt"
            )),
        )?;
        if artifact(map.clone(), info)?
            .ensure(ctx, "Minecraft")
            .await
            .is_ok()
        {
            paths.insert(map);
        }
    }
    ctx.request.check()?;
    write_receipt(ctx, components, &id, &dest, &paths, &old, &source_key)?;
    Ok(Profile {
        id,
        base,
        child,
        classpath,
        natives,
        virtual_assets,
        openal,
    })
}

#[test]
fn maven_library_without_official_pin_uses_the_last_verified_digest() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "maven-pin")?;
    let mut item = FileSpec {
        dest: root.0.join("library.jar"),
        source: "https://maven.fabricmc.net/library.jar".into(),
        size: None,
        digest: None,
    };
    fs::write(&item.dest, b"jar")?;
    assert!(!bind_receipt(&mut item, &Value::Null)?);
    let saved = json!({"sizeBytes":3,"sha256":sha256(b"jar")});
    assert!(bind_receipt(&mut item, &saved)?);
    assert!(item.valid());
    fs::write(&item.dest, b"bad")?;
    assert!(!item.valid());
    Ok(())
}

#[cfg(test)]
mod asset_checks;
