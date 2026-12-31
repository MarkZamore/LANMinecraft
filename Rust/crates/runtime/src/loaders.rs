use crate::{Preparation, catalog::Components, game, java, store::*};
use anyhow::{Context, Result, bail, ensure};
use lm_io::{HttpFailure, safe_join, write_atomic};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

const LEGACY: &str = include_str!("../../../../Program/Resources/legacyfabric-1.6.4-0.18.2.json");
const FABRIC_121: &str = include_str!("../../../../Program/Resources/Fabric/1.21.1-0.19.5.json");
const FABRIC_26: &str = include_str!("../../../../Program/Resources/Fabric/26.3-0.20.1.json");

async fn maven(ctx: &Preparation<'_>, base: &Value) -> Result<Value> {
    let d = &ctx.desc;
    let (version, game) = (&d.version, &d.game);
    let url = format!(
        "https://maven.fabricmc.net/net/fabricmc/fabric-loader/{version}/fabric-loader-{version}.json"
    );
    let doc: Value = serde_json::from_slice(&ctx.get(&url, 2 << 20).await?)?;
    let main = doc["mainClass"]
        .as_str()
        .or(doc["mainClass"]["client"].as_str())
        .context("Fabric не указал класс клиента")?;
    let mut libs = doc["libraries"]["common"]
        .as_array()
        .context("Нет библиотеки Fabric")?
        .clone();
    let release = text(base, "releaseTime")?
        .parse::<chrono::DateTime<chrono::FixedOffset>>()?
        .to_utc();
    if release.timestamp() < 1_759_276_800
        || base["downloads"]["client_mappings"].is_object()
        || base["downloads"]["server_mappings"].is_object()
    {
        let pom = format!(
            "https://maven.fabricmc.net/net/fabricmc/intermediary/{game}/intermediary-{game}.pom"
        );
        ctx.get(&pom, 1 << 20).await?;
        libs.push(json!({"name":format!("net.fabricmc:intermediary:{game}"),"url":"https://maven.fabricmc.net/"}));
    }
    libs.push(json!({"name":format!("net.fabricmc:fabric-loader:{version}"),"url":"https://maven.fabricmc.net/"}));
    if let Some(client) = doc["libraries"]["client"].as_array() {
        libs.extend_from_slice(client);
    }
    let mut options = Vec::new();
    if release.timestamp() >= 1_637_082_288 {
        options.extend(["-XX:+UnlockDiagnosticVMOptions", "-XX:-UseBASE64Intrinsics"]);
    }
    options.push("-DFabricMcEmu= net.minecraft.client.main.Main ");
    let now = chrono::Utc::now().to_rfc3339();
    Ok(
        json!({"id":d.profile_id(),"inheritsFrom":game,"mainClass":main,"libraries":libs,"releaseTime":now,"time":now,
        "type":"release","arguments":{"game":[],"jvm":options}}),
    )
}
#[derive(Debug, PartialEq, Eq)]
enum Mirror {
    Bundled(&'static str),
    Maven,
}

fn fabric_snapshot(game: &str, version: &str) -> Option<&'static str> {
    match (game, version) {
        ("1.21.1", "0.19.5") => Some(FABRIC_121),
        ("26.3", "0.20.1") => Some(FABRIC_26),
        _ => None,
    }
}

fn meta_mirror(
    ctx: &Preparation<'_>,
    attempt: u8,
    error: &anyhow::Error,
) -> Result<Option<Mirror>> {
    ctx.request.check()?;
    let d = &ctx.desc;
    let failure = HttpFailure::classify(error);
    Ok(
        match (d.loader.as_str(), d.game.as_str(), d.version.as_str()) {
            ("fabric", game, loader)
                if matches!(
                    failure,
                    Some(HttpFailure::Transport | HttpFailure::Status(408 | 429 | 500..=599))
                ) =>
            {
                Some(fabric_snapshot(game, loader).map_or(Mirror::Maven, Mirror::Bundled))
            }
            // LegacyFabricLoaderProvider catches only the final RuntimeRetry
            // failure, after three attempts, and accepts exactly these statuses.
            ("legacyfabric", "1.6.4", "0.18.2")
                if attempt == 2
                    && matches!(failure, Some(HttpFailure::Status(500 | 502..=504))) =>
            {
                Some(Mirror::Bundled(LEGACY))
            }
            _ => None,
        },
    )
}

async fn knot(ctx: &Preparation<'_>, base: &Value) -> Result<Value> {
    let d = &ctx.desc;
    let host = match d.loader.as_str() {
        "legacyfabric" => "meta.legacyfabric.net/v2",
        "quilt" => "meta.quiltmc.org/v3",
        _ => "meta.fabricmc.net/v2",
    };
    let location = format!(
        "https://{host}/versions/loader/{}/{}/profile/json",
        d.game, d.version
    );
    knot_profile(ctx, base, || ctx.get(&location, 4 << 20)).await
}

async fn knot_profile<F: Future<Output = Result<Vec<u8>>>>(
    ctx: &Preparation<'_>,
    base: &Value,
    mut fetch: impl FnMut() -> F,
) -> Result<Value> {
    ctx.request.check()?;
    // A missing profile in offline mode is separate from an HTTP failure.
    // Only an exact bundled Fabric version can be reconstructed locally.
    if ctx.request.offline {
        let d = &ctx.desc;
        if d.loader == "fabric"
            && let Some(json) = fabric_snapshot(&d.game, &d.version)
        {
            return Ok(serde_json::from_str(json)?);
        }
        bail!("Для загрузки файлов требуется подключение к интернету");
    }
    let mut last = None;
    for attempt in 0..3 {
        ctx.request.check()?;
        match fetch().await {
            Ok(raw) => {
                ctx.request.check()?;
                return Ok(serde_json::from_slice(&raw)?);
            }
            Err(err) => match meta_mirror(ctx, attempt, &err)? {
                Some(Mirror::Bundled(data)) => return Ok(serde_json::from_str(data)?),
                Some(Mirror::Maven) => {
                    let profile = maven(ctx, base).await;
                    ctx.request.check()?;
                    match profile {
                        Ok(p) => return Ok(p),
                        Err(e) => last = Some(e.context("Резервный профиль Fabric Maven")),
                    }
                }
                None => last = Some(err),
            },
        }
        if attempt < 2 {
            let until = tokio::time::Instant::now() + Duration::from_secs(1 << attempt);
            while tokio::time::Instant::now() < until {
                ctx.request.check()?;
                tokio::time::sleep_until(
                    until.min(tokio::time::Instant::now() + Duration::from_millis(100)),
                )
                .await;
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("Не найден профиль загрузчика")))
}

async fn installer_java(
    ctx: &Preparation<'_>,
    base: &Value,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<PathBuf> {
    let component = segment(
        base["javaVersion"]["component"]
            .as_str()
            .unwrap_or("jre-legacy"),
    )?;
    let root = safe_join(
        &ctx.shared,
        &Path::new("runtime/windows-x64").join(component),
    )?;
    let exe = safe_join(&root, Path::new("bin/java.exe"))?;
    let catalog:Value=serde_json::from_slice(&ctx.get("https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json",8<<20).await?)?;
    let pin = &catalog["windows-x64"][component][0]["manifest"];
    let source = url(text(pin, "url")?)?;
    ensure!(
        matches!(
            source.host_str(),
            Some("piston-meta.mojang.com" | "launchermeta.mojang.com")
        ),
        "Недопустимый источник Java Mojang"
    );
    let raw = ctx.get(source.as_str(), 8 << 20).await?;
    use sha1::Digest;
    ensure!(
        format!("{:x}", sha1::Sha1::digest(&raw)) == text(pin, "sha1")?,
        "Повреждён каталог Mojang Java"
    );
    let meta: Value = serde_json::from_slice(&raw)?;
    let mut files = Vec::new();
    for (name, a) in meta["files"]
        .as_object()
        .context("Нет файлов Mojang Java")?
    {
        let dst = safe_join(&root, Path::new(name))?;
        if a["type"] == "directory" {
            fs::create_dir_all(dst)?;
            continue;
        }
        ensure!(a["type"] == "file", "Недопустимая ссылка Java");
        files.push(game::artifact(dst, &a["downloads"]["raw"])?);
    }
    game::install(ctx, &files, "Java", &Value::Null).await?;
    paths.extend(files.into_iter().map(|s| s.dest));
    ensure!(exe.is_file(), "Java установщика отсутствует");
    Ok(exe)
}

pub(super) fn installer_info(path: &Path) -> Result<(Value, bool)> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let mut bytes = Vec::new();
    zip.by_name("install_profile.json")?
        .take(8 << 20)
        .read_to_end(&mut bytes)?;
    let info: Value = serde_json::from_slice(&bytes)?;
    let legacy = info["spec"].is_null()
        && info["install"].is_object()
        && info["versionInfo"].is_object()
        && zip
            .by_name("net/minecraftforge/installer/InstallerAction.class")
            .is_ok();
    Ok((info, legacy))
}
/// Loader modules discovered at run time by FML are in the install recipe,
/// independently of the JVM's class path. Use only the exact loader coordinates.
pub(super) fn companions(shared: &Path, info: &Value, version: &str) -> Result<Vec<FileSpec>> {
    let mut result = Vec::new();
    for line in info["libraries"].as_array().into_iter().flatten() {
        let name = text(line, "name")?;
        let fields: Vec<_> = name.split(':').collect();
        if !(fields.len() == 3 || fields.len() == 4 && fields[3] == "universal")
            || !matches!(fields[0], "net.minecraftforge" | "net.neoforged")
            || fields[2] != version
        {
            continue;
        }
        let artifact = &line["downloads"]["artifact"];
        let Some(address) = artifact["url"].as_str() else {
            continue;
        };
        let rel = game::maven_path(name, None)?;
        ensure!(
            artifact["path"] == rel,
            "Неверный путь библиотеки загрузчика"
        );
        let dest = safe_join(shared, &Path::new("libraries").join(&rel))?;
        if address.is_empty() {
            if fields.get(3) == Some(&"universal")
                || (fields[0] == "net.minecraftforge" && fields[1] == "forge")
            {
                let hash = text(artifact, "sha1")?;
                verify_hex(hash, 40)?;
                let size = artifact["size"]
                    .as_u64()
                    .filter(|n| (1..=128 << 20).contains(n))
                    .context("Нет размера встроенной библиотеки")?;
                result.push(FileSpec {
                    dest,
                    source: String::new(),
                    size: Some(size),
                    digest: Some(hash.into()),
                });
            }
            continue;
        }
        ensure!(
            matches!(
                url(address)?.host_str(),
                Some("maven.minecraftforge.net" | "maven.neoforged.net")
            ),
            "Неожиданный адрес библиотеки загрузчика"
        );
        result.push(game::artifact(dest, artifact)?);
    }
    Ok(result)
}

#[test]
fn loader_recipe_includes_the_universal_module_but_not_server_or_other_versions() -> Result<()> {
    let mut libraries = Vec::new();
    for name in [
        "net.minecraftforge:forge:1.20.1-47.4.29:universal",
        "net.minecraftforge:forge:1.20.1-47.4.29:server",
        "net.minecraftforge:fmlcore:1.20.1-47.4.29",
        "net.minecraftforge:fmlcore:1.20.1-47.3.7",
    ] {
        let path = game::maven_path(name, None)?;
        libraries.push(json!({"name":name,"downloads":{"artifact":{"path":path,"size":12,
            "sha1":"f647854d2c00bc55fe3e866f94c2d699a131bc33","url":format!("https://maven.minecraftforge.net/{path}")}}}));
    }
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "loader-modules")?;
    let files = companions(&root.0, &json!({"libraries":libraries}), "1.20.1-47.4.29")?;
    assert_eq!(files.len(), 2);
    assert!(
        files[0]
            .dest
            .ends_with("forge-1.20.1-47.4.29-universal.jar")
    );
    assert!(files[1].dest.ends_with("fmlcore-1.20.1-47.4.29.jar"));
    libraries[0]["downloads"]["artifact"]["url"] = json!("");
    let embedded = companions(&root.0, &json!({"libraries":libraries}), "1.20.1-47.4.29")?;
    assert!(embedded[0].source.is_empty());
    assert_eq!(embedded[0].digest, files[0].digest);
    assert_eq!(embedded[0].size, Some(12));
    libraries[0]["downloads"]["artifact"]["sha1"] = json!("");
    assert!(companions(&root.0, &json!({"libraries":libraries}), "1.20.1-47.4.29").is_err());
    Ok(())
}
async fn verify_modules(
    ctx: &Preparation<'_>,
    paths: &mut BTreeSet<PathBuf>,
    label: &str,
) -> Result<()> {
    let d = &ctx.desc;
    let name = &d.loader;
    let version = if name == "forge" && !d.version.starts_with(&format!("{}-", d.game)) {
        format!("{}-{}", d.game, d.version)
    } else {
        d.version.clone()
    };
    let installer = safe_join(
        &ctx.shared,
        Path::new(&format!(
            "installers/{name}/{version}/{name}-{version}-installer.jar"
        )),
    )?;
    let sidecar = safe_join(
        &ctx.shared,
        Path::new(&format!(
            "installers/{name}/{version}/{name}-{version}-installer.jar.verified-sha1"
        )),
    )?;
    if !installer.is_file() || !sidecar.is_file() {
        return Ok(());
    }
    let digest = String::from_utf8(read(&sidecar, 1024)?)?;
    let digest = digest.trim();
    verify_hex(digest, 40)?;
    ensure!(
        matches(&installer, None, Some(digest)),
        "Контрольная сумма установщика изменилась"
    );
    let (info, legacy) = installer_info(&installer)?;
    if legacy {
        return Ok(());
    }
    let modules = companions(&ctx.shared, &info, &version)?;
    // Older Forge embeds the base JAR (1.12.2) or universal JAR (1.16.5)
    // and leaves the URL empty. Take it only from this verified installer.
    for module in modules.iter().filter(|m| m.source.is_empty() && !m.valid()) {
        let path = module
            .dest
            .strip_prefix(ctx.shared.join("libraries"))?
            .to_string_lossy()
            .replace('\\', "/");
        let mut archive = zip::ZipArchive::new(File::open(&installer)?)?;
        let entry = archive.by_name(&format!("maven/{path}"))?;
        let size = module.size.context("Нет размера модуля")?;
        ensure!(
            !entry.is_symlink() && entry.size() == size,
            "Недопустимый архив модуля"
        );
        let mut bytes = Vec::new();
        entry.take(size + 1).read_to_end(&mut bytes)?;
        use sha1::Digest;
        ensure!(
            bytes.len() as u64 == size
                && module
                    .digest
                    .as_ref()
                    .is_some_and(|hash| hash
                        .eq_ignore_ascii_case(&format!("{:x}", sha1::Sha1::digest(&bytes)))),
            "Повреждён модуль Forge"
        );
        write_atomic(&module.dest, &bytes)?;
    }
    game::install(ctx, &modules, label, &Value::Null).await?;
    paths.extend(modules.into_iter().map(|m| m.dest));
    paths.extend(outputs(ctx, &info)?);
    Ok(())
}
fn outputs(ctx: &Preparation<'_>, info: &Value) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for key in ["PATCHED", "MC_EXTRA", "MC_SLIM", "MC_SRG"] {
        if let Some(n) = info["data"][key]["client"]
            .as_str()
            .and_then(|s| s.strip_prefix('['))
            .and_then(|s| s.strip_suffix(']'))
        {
            let path = safe_join(
                &ctx.shared,
                &Path::new("libraries").join(game::maven_path(n, None)?),
            )?;
            let hash = info["data"][format!("{key}_SHA")]["client"]
                .as_str()
                .map(|v| v.trim_matches('\''));
            if let Some(hash) = hash {
                verify_hex(hash, 40)?;
            }
            if key == "PATCHED" || key == "MC_EXTRA" || hash.is_some() {
                ensure!(
                    matches(&path, None, hash),
                    "Проверка файлов загрузчика не пройдена ({key})"
                );
                files.push(path);
            } else if path.is_file() {
                files.push(path);
            }
        }
    }
    Ok(files)
}
struct RestoreProfile {
    path: PathBuf,
    old: Option<Vec<u8>>,
}
impl RestoreProfile {
    fn restore(&mut self) -> Result<()> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        if let Some(ref bytes) = self.old {
            write_atomic(&self.path, bytes)?
        } else if self.path.exists() {
            fs::remove_file(&self.path)?
        }
        self.path.clear();
        Ok(())
    }
}
impl Drop for RestoreProfile {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Forge's Java installer can time out on Maven even when the shared HTTP
/// client can fetch the same artifacts. Prime only existing pinned recipes,
/// retaining the official installer as the fallback and final verifier.
fn pinned_client_libraries(shared: &Path, profile: &Value) -> Result<Vec<FileSpec>> {
    let mut result = Vec::new();
    for line in profile["libraries"].as_array().into_iter().flatten() {
        let spec = &line["downloads"]["artifact"];
        let Some(address) = spec["url"].as_str() else {
            continue;
        };
        if !game::allowed(line, false)
            || line["clientreq"] == false
            || spec["sha1"].as_str().is_none()
            || !matches!(spec["size"].as_u64(), Some(1..=134_217_728))
        {
            continue;
        }
        let rel = game::maven_path(text(line, "name")?, None)?;
        if spec["path"] != rel || address != format!("https://maven.minecraftforge.net/{rel}") {
            continue;
        }
        let dest = safe_join(shared, &Path::new("libraries").join(rel))?;
        result.push(game::artifact(dest, spec)?);
    }
    Ok(result)
}

fn client_profile(installer: &Path) -> Result<Value> {
    let mut zip = zip::ZipArchive::new(File::open(installer)?)?;
    let Ok(file) = zip.by_name("version.json") else {
        return Ok(Value::Null);
    };
    ensure!(file.size() <= 8 << 20 && !file.is_symlink());
    Ok(serde_json::from_reader(file.take(8 << 20))?)
}

#[test]
fn forge_prefetch_accepts_only_pinned_client_maven_paths() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "forge-pins")?;
    let name = "org.jline:jline:3.5.1";
    let path = game::maven_path(name, None)?;
    let source = format!("https://maven.minecraftforge.net/{path}");
    let row = json!({"name": name, "downloads":{"artifact":{"path":path,"size":12,
        "sha1":"f647854d2c00bc55fe3e866f94c2d699a131bc33","url":source}}});
    let mut profile = json!({"libraries":vec![row; 5]});
    let libs = &mut profile["libraries"];
    libs[1]["downloads"]["artifact"]["url"] = json!(format!("https://example.org/{path}"));
    libs[2]["downloads"]["artifact"]["path"] = json!("../foreign.jar");
    libs[3]["downloads"]["artifact"]["sha1"] = Value::Null;
    libs[4]["clientreq"] = json!(false);
    let selected = pinned_client_libraries(&root.0, &profile)?;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].source, source);
    assert_eq!(selected[0].dest, root.0.join("libraries").join(path));
    Ok(())
}

async fn forge(
    ctx: &Preparation<'_>,
    components: &Components,
    java: &Path,
    base: &Value,
    paths: &mut BTreeSet<PathBuf>,
    label: &str,
) -> Result<Value> {
    let d = &ctx.desc;
    let (family, version, repository, option) = if d.loader == "forge" {
        let v = if d.version.starts_with(&format!("{}-", d.game)) {
            d.version.clone()
        } else {
            format!("{}-{}", d.game, d.version)
        };
        (
            "forge",
            v,
            "https://maven.minecraftforge.net/net/minecraftforge/forge",
            "--installClient",
        )
    } else {
        (
            "neoforge",
            d.version.clone(),
            "https://maven.neoforged.net/releases/net/neoforged/neoforge",
            "--install-client",
        )
    };
    let file = format!("{family}-{version}-installer.jar");
    let address = format!("{repository}/{version}/{file}");
    let installer = safe_join(
        &ctx.shared,
        &Path::new("installers")
            .join(family)
            .join(&version)
            .join(&file),
    )?;
    let checksum = String::from_utf8(ctx.get(&format!("{address}.sha1"), 1024).await?)?;
    let checksum = checksum
        .split_whitespace()
        .next()
        .context("Нет SHA-1 установщика")?;
    verify_hex(checksum, 40)?;
    let spec = FileSpec {
        source: address,
        dest: installer.clone(),
        size: None,
        digest: Some(checksum.into()),
    };
    spec.ensure(ctx, label).await?;
    write_atomic(
        &installer.with_file_name(format!("{file}.verified-sha1")),
        checksum.as_bytes(),
    )?;
    let (info, legacy) = installer_info(&installer)?;
    let mut maven_error = None;
    if !legacy && family == "forge" {
        let profile = client_profile(&installer)?;
        if profile["inheritsFrom"] == d.game {
            let libs = pinned_client_libraries(&ctx.shared, &profile)?;
            maven_error = game::install(ctx, &libs, label, &Value::Null).await.err();
            ctx.request.check()?;
        }
    }
    let mut args = Vec::new();
    let java = if legacy || components.installer_uses_game_java {
        java.join("bin/java.exe")
    } else {
        installer_java(ctx, base, paths).await?
    };
    if legacy {
        let helper = components
            .files
            .get("legacy-forge-installer")
            .and_then(|p| p.parent())
            .context("Нет установщика старого Forge")?;
        args.extend(
            ["-Djava.awt.headless=true", "-Dfile.encoding=UTF-8", "-cp"].map(str::to_owned),
        );
        args.push(format!("{};{}", helper.display(), installer.display()));
        args.push("LegacyForgeClientInstaller".into());
    } else {
        args.extend([
            "-jar".to_owned(),
            installer.display().to_string(),
            option.to_owned(),
        ]);
    }
    args.push(ctx.shared.display().to_string());
    let path = safe_join(&ctx.shared, Path::new("launcher_profiles.json"))?;
    let old = if path.exists() {
        Some(read(&path, 8 << 20)?)
    } else {
        None
    };
    let mut restore = RestoreProfile { path, old };
    write_json(
        &restore.path,
        &json!({"profiles":{"portable":{"name":"Portable","type":"custom","lastVersionId":d.game}},"settings":{},"version":3}),
    )?;
    let installed = java::run_tool(
        ctx,
        &java,
        &args,
        Duration::from_secs(900),
        "Установка Forge/NeoForge",
    )
    .await;
    if let Some(error) = maven_error {
        installed.with_context(|| format!("Не удалось загрузить библиотеки Forge. {error:#}"))?;
    } else {
        installed?;
    }
    restore.restore()?;
    paths.extend(outputs(ctx, &info)?);
    let id = info["version"]
        .as_str()
        .or(info["versionInfo"]["id"].as_str())
        .map_or_else(|| d.profile_id(), str::to_owned);
    json_file(&game::profile_path(&ctx.shared, &id)?, 8 << 20)
}
pub async fn prepare(
    ctx: &Preparation<'_>,
    components: &Components,
    java: &Path,
    base: &Value,
    old: &Value,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<(Value, String)> {
    let d = &ctx.desc;
    if d.loader == "vanilla" {
        return Ok((Value::Null, "Minecraft".into()));
    }
    let expected = d.profile_id();
    let linked = old["schemaVersion"] == 6 && old["descriptorHash"] == d.hash;
    let id = if linked {
        old["profileId"].as_str().unwrap_or(&expected)
    } else {
        &expected
    };
    let p = game::profile_path(&ctx.shared, id)?;
    let family = matches!(d.loader.as_str(), "forge" | "neoforge");
    let mut existing = json_file(&p, 8 << 20)
        .ok()
        .filter(|v| linked && v["id"] == id && v["inheritsFrom"] == d.game);
    if let Some(files) = old["files"].as_object()
        && linked
    {
        for (name, a) in files {
            if !name.starts_with("Shared/libraries/") && !name.starts_with("Shared/versions/") {
                continue;
            }
            let file = safe_join(&ctx.launcher, Path::new(name))?;
            if file == p
                || family
                    && name.starts_with("Shared/libraries/net/")
                    && (name.contains("minecraft/")
                        || name.contains("/neoforge/")
                        || name.contains("/forge/"))
            {
                if !matches(&file, a["sizeBytes"].as_u64(), a["sha256"].as_str()) {
                    existing = None;
                    break;
                }
                paths.insert(file);
            }
        }
    }
    let installing = existing.is_none();
    let [installer, files] = crate::stage_labels(d.loader_name(), installing);
    let mut profile = if let Some(doc) = existing {
        doc
    } else {
        ctx.report(&installer, 0, 0);
        if family {
            forge(ctx, components, java, base, paths, &installer).await?
        } else {
            knot(ctx, base).await?
        }
    };
    ensure!(
        profile["inheritsFrom"] == d.game,
        "Загрузчик для другой версии Minecraft"
    );
    if installing {
        ctx.report(&files, 0, 0);
    }
    if family {
        verify_modules(ctx, paths, &files).await?;
    }
    if d.loader == "legacyfabric" {
        profile["id"] = json!(expected);
    }
    let id = text(&profile, "id")?.to_owned();
    let legacy_name = format!("{}-forge{}-{}", d.game, d.game, d.version);
    if id != expected && !(d.loader == "forge" && id == legacy_name) {
        bail!("Получена другая версия загрузчика ({id})");
    }
    if (!family
        || profile["mainClass"] == "net.minecraft.launchwrapper.Launch"
            && profile["downloads"]["client"].is_null())
        && profile["jar"].is_null()
    {
        profile["jar"] = json!(d.game);
    }
    let path = game::profile_path(&ctx.shared, &id)?;
    if json_file(&path, 8 << 20).ok().as_ref() != Some(&profile) {
        ctx.request.check()?;
        write_json(&path, &profile)?;
    }
    paths.insert(path);
    Ok((profile, files))
}

#[cfg(test)]
mod meta_checks;
