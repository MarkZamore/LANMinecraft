//! A snapshot and its exact Java and Steam pins live for an entire launch.
use crate::{Descriptor, Preparation, store::*};
use anyhow::{Context, Result, ensure};
use lm_io::{safe_join, write_atomic};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const INDEX: &str =
    "https://raw.githubusercontent.com/MarkZamore/LANMinecraft-Components/main/catalog.json";
pub struct Components {
    pub major: u32,
    pub java: Value,
    pub installer_uses_game_java: bool,
    pub files: BTreeMap<String, PathBuf>,
    pub catalog_sha: String,
    pub revision: String,
    pub transport_fingerprint: String,
    pub transport_version: Option<String>,
    pub hashes: Vec<String>,
    selection: PathBuf,
    snapshot: Value,
    _leases: Vec<File>,
}
impl Components {
    pub fn commit(&self) -> Result<()> {
        write_json(&self.selection, &self.snapshot)
    }
}
type Version = [u32; 4];
fn version(s: &str) -> Option<Version> {
    let mut v = [0; 4];
    for (i, part) in s.split('.').enumerate() {
        *v.get_mut(i)? = part.parse().ok()?;
    }
    Some(v)
}
fn parts(val: &Value) -> Option<Version> {
    if let Some(s) = val.as_str() {
        return version(s);
    }
    let mut v = [0; 4];
    let items = val.as_array()?;
    if items.is_empty() {
        return None;
    }
    for (i, n) in items.iter().enumerate() {
        *v.get_mut(i)? = u32::try_from(n.as_u64()?).ok()?;
    }
    Some(v)
}
fn range(rule: &Value, v: Version) -> bool {
    (rule["minimumMinecraftVersion"].is_null()
        || parts(&rule["minimumMinecraftVersion"]).is_some_and(|min| v >= min))
        && (rule["exclusiveMaximumMinecraftVersion"].is_null()
            || parts(&rule["exclusiveMaximumMinecraftVersion"]).is_some_and(|max| v < max))
}
fn loader_ok(row: &Value, loader: &str) -> bool {
    row["loaders"].as_array().is_some_and(|list| {
        list.iter()
            .any(|n| n.as_str().is_some_and(|s| s.eq_ignore_ascii_case(loader)))
    })
}
pub(super) fn transport<'a>(
    catalog: &'a Value,
    game: &str,
    loader: &str,
    sharing_java8: bool,
) -> Option<&'a Value> {
    let v = version(game)?;
    catalog[if sharing_java8 {
        "java8Builds"
    } else {
        "builds"
    }]
    .as_array()?
    .iter()
    .find(|r| loader_ok(r, loader) && range(r, v))
}
/// Check the same Steam delivery range used by the installer before auto-selecting a loader.
pub fn supports_steam(catalog: &Value, game: &str, loader: &str, sharing_java8: bool) -> bool {
    transport(catalog, game, loader, sharing_java8).is_some()
}
pub(super) fn major_for(java: &Value, game: &str) -> Option<u32> {
    let v = version(game)?;
    let n = java["rules"]
        .as_array()?
        .iter()
        .find(|rule| range(rule, v))
        .map(|r| &r["majorVersion"])
        .unwrap_or(&java["defaultMajorVersion"]);
    u32::try_from(n.as_u64()?).ok()
}
fn game_rule(rows: &Value, d: &Descriptor, major: u32, installer: bool) -> bool {
    rows.as_array().is_some_and(|rules| {
        rules.iter().any(|rule| {
            rule["minecraftVersion"] == d.game
                && rule["loader"] == d.loader_name()
                && rule["javaMajorVersion"] == major
                && (!installer
                    || rule["loaderVersions"]
                        .as_array()
                        .is_some_and(|vs| vs.iter().any(|v| v == &d.version)))
        })
    })
}
fn validate(doc: &Value, release: u32) -> Result<()> {
    ensure!(
        doc["schemaVersion"] == 1
            && doc["componentApiVersion"] == 1
            && doc["minimumLauncherRelease"]
                .as_u64()
                .is_some_and(|n| n > 0 && n <= release as u64),
        "Несовместимая версия каталога компонентов"
    );
    segment(text(doc, "revision")?)?;
    verify_hex(text(doc, "sourceCommit")?, 40)?;
    let mut ids = BTreeSet::new();
    let artifacts = doc["artifacts"]
        .as_array()
        .context("Нет списка компонентов")?;
    ensure!(
        (1..=128).contains(&artifacts.len()),
        "Ошибочный список компонентов"
    );
    for a in artifacts {
        ensure!(
            ids.insert(text(a, "id")?)
                && (a["protocolVersion"].is_null() || a["protocolVersion"] == 1),
            "Неизвестный протокол или повтор компонента"
        );
        let file = segment(text(a, "fileName")?)?;
        let u = url(text(a, "url")?)?;
        let tag = u.path().split('/').nth(5).unwrap_or_default();
        ensure!(
            !tag.is_empty()
                && tag != "latest"
                && u.as_str()
                    == format!(
                        "https://github.com/MarkZamore/LANMinecraft-Components/releases/download/{tag}/{file}"
                    ),
            "Неверный адрес компонента"
        );
        verify_hex(text(a, "sha256")?, 64)?;
        ensure!(
            a["sizeBytes"]
                .as_u64()
                .is_some_and(|n| (1..=268435456).contains(&n)),
            "Неверный размер компонента"
        );
    }
    let rules = doc["componentRules"]
        .as_array()
        .context("Нет правил выбора компонентов")?;
    ensure!(
        (1..=256).contains(&rules.len()),
        "Нет правил выбора компонентов"
    );
    for r in rules {
        ensure!(
            matches!(text(r, "runtimeKind")?, "java" | "any"),
            "Неизвестная платформа"
        );
        let names = r["componentIds"]
            .as_array()
            .context("Нет ключей компонентов")?;
        ensure!(
            !names.is_empty()
                && names
                    .iter()
                    .all(|name| name.as_str().is_some_and(|n| ids.contains(n))),
            "Неизвестный компонент"
        );
        let min = parts(&r["minimumMinecraftVersion"]).unwrap_or_default();
        let max = parts(&r["exclusiveMaximumMinecraftVersion"]).unwrap_or([u32::MAX; 4]);
        ensure!(
            min < max
                && r["minimumJavaMajorVersion"].as_u64().unwrap_or(0)
                    < r["exclusiveMaximumJavaMajorVersion"]
                        .as_u64()
                        .unwrap_or(u64::MAX),
            "Пустой диапазон совместимости"
        );
    }
    let steam = &doc["steamCatalog"];
    ensure!(
        doc["javaCatalog"]["schemaVersion"] == 1
            && steam["publisher"] == "MarkZamore"
            && steam["schemaVersion"] == 2
            && steam["componentId"] == "e4steam",
        "Неизвестные компоненты Java/Steam"
    );
    for cap in [
        "native-lan-settings-ui-hidden-or-absent",
        "modern-configured-online-mode-at-native-publish",
        "author-steam-authentication-retained",
    ] {
        ensure!(
            steam["capabilities"]
                .as_array()
                .is_some_and(|c| c.iter().any(|s| s == cap)),
            "Отсутствует обязательная возможность Steam"
        );
    }
    Ok(())
}
fn cached(path: &Path) -> Result<Value> {
    let entry = json_file(path, 16 << 20)?;
    ensure!(
        entry["schemaVersion"] == 1
            && entry["catalogSha256"]
                == sha256(
                    entry["catalogJson"]
                        .as_str()
                        .context("Пустой каталог")?
                        .as_bytes()
                ),
        "Повреждён кеш компонентов"
    );
    Ok(entry)
}
fn parsed(raw: &str, release: u32) -> Result<Value> {
    let doc: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
    validate(&doc, release)?;
    Ok(doc)
}
fn selection_at(path: &Path, release: u32) -> Result<(Value, Value)> {
    let entry = cached(path)?;
    segment(text(&entry, "packRelativePath")?)?;
    verify_hex(text(&entry, "descriptorHash")?, 64)?;
    let doc = parsed(
        entry["catalogJson"].as_str().context("Нет каталога")?,
        release,
    )?;
    let artifacts = doc["artifacts"].as_array().context("Нет компонентов")?;
    let known: BTreeSet<_> = artifacts
        .iter()
        .filter_map(|a| a["sha256"].as_str())
        .collect();
    ensure!(
        entry["componentHashes"]
            .as_array()
            .is_some_and(|hashes| hashes
                .iter()
                .all(|h| h.as_str().is_some_and(|s| known.contains(s)))),
        "Неверный список установленных компонентов"
    );
    Ok((entry, doc))
}
// 558 also recovers a lost global catalog from the newest surviving installed
// pack. Do not broaden the sources used to authorize removal of Java.
fn installed_index(mc: &Path, release: u32) -> Option<(String, Value)> {
    let root = safe_join(mc, Path::new("Launcher/Components/packs")).ok()?;
    let mut files = vec![];
    for child in fs::read_dir(root).ok()?.flatten() {
        let name = child.file_name();
        if !name.to_str().is_some_and(|s| verify_hex(s, 64).is_ok()) {
            continue;
        }
        let Ok(path) = safe_join(
            mc,
            &Path::new("Launcher/Components/packs")
                .join(name)
                .join("selection.json"),
        ) else {
            continue;
        };
        if let Ok(time) = path.metadata().and_then(|m| m.modified()) {
            files.push((time, path));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    files.into_iter().find_map(|(_, file)| {
        let (entry, doc) = selection_at(&file, release).ok()?;
        let name = entry["packRelativePath"].as_str()?;
        let dir = safe_join(mc, &Path::new("Packs").join(name)).ok()?;
        if !dir.is_dir() {
            return None;
        }
        Some((entry["catalogJson"].as_str()?.to_owned(), doc))
    })
}
/// The loader chooser and runtime resolve exactly the same verified transport table.
pub(super) fn verified_cache(mc: &Path, release: u32) -> Option<Value> {
    let entry = cached(&safe_join(mc, Path::new("Launcher/Components/catalog.json")).ok()?).ok()?;
    let doc: Value = serde_json::from_str(
        entry["catalogJson"]
            .as_str()?
            .trim_start_matches('\u{feff}'),
    )
    .ok()?;
    validate(&doc, release).ok()?;
    Some(doc)
}
pub fn cached_steam_catalog(mc: &Path, release: u32) -> Option<Value> {
    let mut doc =
        verified_cache(mc, release).or_else(|| installed_index(mc, release).map(|(_, doc)| doc))?;
    Some(doc["steamCatalog"].take())
}
// Only a fully materialized candidate can replace the last usable snapshot.
async fn prepare_remote(
    ctx: &Preparation<'_>,
    raw: &str,
    cache: &Path,
    selected: &Path,
    network_error: &mut Option<anyhow::Error>,
) -> Result<Option<Components>> {
    let Ok(doc) = parsed(raw, ctx.request.release) else {
        return Ok(None);
    };
    ctx.request.check()?;
    let digest = sha256(raw.as_bytes());
    match materialize(ctx, raw, doc, selected, true).await {
        Ok(c) => {
            write_json(
                cache,
                &json!({"schemaVersion":1,"catalogJson":raw,"catalogSha256":digest}),
            )?;
            Ok(Some(c))
        }
        Err(error) => {
            *network_error = Some(error);
            Ok(None)
        }
    }
}

pub async fn prepare(ctx: &Preparation<'_>) -> Result<Components> {
    let name = ctx.request.name()?;
    let dir = safe_join(&ctx.launcher, Path::new("Components"))?;
    let cache = safe_join(&dir, Path::new("catalog.json"))?;
    let selected = safe_join(
        &dir,
        &Path::new("packs")
            .join(sha256(name.to_uppercase().as_bytes()))
            .join("selection.json"),
    )?;
    let release = ctx.request.release;
    let mut network_error = None;
    if !ctx.request.offline {
        let remote = format!("{INDEX}?cache={}", nonce());
        if let Ok(Ok(bytes)) =
            tokio::time::timeout(Duration::from_secs(8), ctx.get(&remote, 8 << 20)).await
            && let Ok(raw) = String::from_utf8(bytes)
            && let Some(c) =
                prepare_remote(ctx, &raw, &cache, &selected, &mut network_error).await?
        {
            return Ok(c);
        }
    }
    ctx.request.check()?;
    if selected.try_exists()? {
        let (entry, doc) = selection_at(&selected, release)?;
        if entry["descriptorHash"] == ctx.desc.hash
            && text(&entry, "packRelativePath")?.to_uppercase() == name.to_uppercase()
        {
            // A verified previous selection is an indivisible offline set.
            // Never silently mix in newer pins from another installed pack.
            let raw = entry["catalogJson"].as_str().context("Нет каталога")?;
            return materialize(ctx, raw, doc, &selected, false).await;
        }
    }
    if let Some(error) = network_error {
        return Err(error);
    }
    let (raw, doc) = cached(&cache)
        .ok()
        .and_then(|entry| {
            let raw = entry["catalogJson"].as_str()?;
            parsed(raw, release).ok().map(|doc| (raw.to_owned(), doc))
        })
        .or_else(|| installed_index(&ctx.request.minecraft, release))
        .context("Для первой загрузки компонентов требуется интернет")?;
    materialize(ctx, &raw, doc, &selected, !ctx.request.offline).await
}
async fn materialize(
    ctx: &Preparation<'_>,
    raw: &str,
    doc: Value,
    selection: &Path,
    allow_component_download: bool,
) -> Result<Components> {
    let digest = sha256(raw.as_bytes());
    let d = &ctx.desc;
    let game = version(&d.game).context("Неизвестная версия Minecraft")?;
    let java = &doc["javaCatalog"];
    let major = d
        .java
        .or_else(|| major_for(java, &d.game))
        .context("Не найдена версия Java")?;
    let pin = java["releases"]
        .as_array()
        .and_then(|pins| pins.iter().find(|pin| pin["majorVersion"] == major))
        .context("Нет подходящего дистрибутива Java")?;
    ensure!(
        !d.sharing || game_rule(&java["worldSharingRules"], d, major, false),
        "Несовместимые параметры публикации мира"
    );
    let installer_uses_game_java = game_rule(&java["installerJavaRules"], d, major, true);
    let mut ids = BTreeSet::new();
    for rule in doc["componentRules"]
        .as_array()
        .context("Нет правил компонентов")?
    {
        if range(rule, game)
            && (rule["loaders"].is_null() || loader_ok(rule, &d.loader))
            && major as u64 >= rule["minimumJavaMajorVersion"].as_u64().unwrap_or_default()
            && (major as u64)
                < rule["exclusiveMaximumJavaMajorVersion"]
                    .as_u64()
                    .unwrap_or(u64::MAX)
        {
            ids.extend(
                rule["componentIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
        }
    }
    let mut files = BTreeMap::new();
    let mut hashes = Vec::new();
    let mut leases = Vec::new();
    for a in doc["artifacts"].as_array().context("Нет компонентов")? {
        let id = text(a, "id")?;
        if !ids.contains(id) {
            continue;
        }
        let hash = text(a, "sha256")?;
        let file = text(a, "fileName")?;
        let dest = safe_join(
            &ctx.launcher,
            &Path::new("Components/objects").join(hash).join(file),
        )?;
        let spec = FileSpec::pinned(
            dest.clone(),
            text(a, "url")?,
            a["sizeBytes"].as_u64().context("Неизвестен размер")?,
            hash,
        )?;
        if allow_component_download {
            spec.ensure(ctx, "Компоненты").await?;
        } else {
            ctx.request.check()?;
        }
        let lease = File::options().read(true).share_mode(1).open(&dest)?;
        ensure!(spec.valid(), "Файл компонента изменён");
        let marker = dest.with_file_name("artifact.json");
        if !marker.exists() {
            write_json(
                &marker,
                &json!({"id":id,"fileName":file,"sha256":hash,"sizeBytes":a["sizeBytes"]}),
            )?;
        }
        leases.push(lease);
        files.insert(id.to_owned(), dest);
        hashes.push(hash.to_owned());
    }
    let transport_version = transport(
        &doc["steamCatalog"],
        &d.game,
        &d.loader,
        d.sharing && major == 8,
    )
    .and_then(|row| row["version"].as_str())
    .map(str::to_owned);
    let fingerprint = install_transport(ctx, &doc["steamCatalog"], d.sharing && major == 8).await?;
    let snapshot = json!({"schemaVersion":1,"packRelativePath":ctx.request.name()?,"descriptorHash":d.hash,
        "catalogJson":raw,"catalogSha256":digest,"componentHashes":hashes,"javaRuntimeId":pin["runtimeId"]});
    Ok(Components {
        major,
        java: pin.clone(),
        installer_uses_game_java,
        files,
        catalog_sha: digest,
        revision: text(&doc, "revision")?.into(),
        transport_fingerprint: fingerprint,
        transport_version,
        hashes,
        selection: selection.to_owned(),
        snapshot,
        _leases: leases,
    })
}
mod transport_files;

async fn install_transport(ctx: &Preparation<'_>, steam: &Value, sharing: bool) -> Result<String> {
    ctx.request.check()?;
    let Some(row) = transport(steam, &ctx.desc.game, &ctx.desc.loader, sharing) else {
        ensure!(!sharing, "Отсутствует транспорт Steam для Java 8");
        return Ok(sha256(b"managed-transport-v1\0none"));
    };
    transport_files::validate_pin(row, false)?;
    let history = transport_files::history(steam)?;
    let file = segment(text(row, "fileName")?)?;
    let hash = text(row, "sha256")?;
    verify_hex(hash, 64)?;
    let size = row["sizeBytes"]
        .as_u64()
        .context("Неизвестный размер e4steam")?;
    let source = text(row, "downloadUrl")?;
    ensure!(
        row["profile"] == steam["profile"] && row["version"] == row["authorVersion"],
        "Недостоверное происхождение e4steam"
    );
    let id = row["cacheFileId"]
        .as_u64()
        .unwrap_or(u64::from_str_radix(&hash[..15], 16)? + 1);
    let cache = safe_join(
        &ctx.launcher,
        &Path::new("ManagedComponents/e4steam")
            .join(id.to_string())
            .join(file),
    )?;
    ensure!(
        safe_join(
            &ctx.request.minecraft,
            &Path::new("Personal/Instances").join(ctx.request.name()?)
        )? == ctx.request.instance,
        "Неверная папка экземпляра Steam"
    );
    let mods = safe_join(&ctx.request.instance, Path::new("mods"))?;
    let dest = safe_join(&mods, Path::new(file))?;
    let _parents = lm_io::guard_parents(&dest)?;
    let mut old = Vec::new();
    for item in fs::read_dir(&mods)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().to_ascii_lowercase();
        if name == file.to_ascii_lowercase()
            || !name.ends_with(".jar")
            || !(name.starts_with("e4steam") || name.starts_with("e4mc"))
        {
            continue;
        }
        let path = safe_join(&mods, Path::new(&item.file_name()))?;
        old.push(transport_files::Retired::open(&path, &name, &history)?);
    }
    let _cache_parents = lm_io::guard_parents(&cache)?;
    let spec = FileSpec::pinned(cache.clone(), source, size, hash)?;
    if matches(&dest, Some(size), Some(hash)) {
        if !spec.valid() {
            let data = read(&dest, size)?;
            ensure!(sha256(&data) == hash, "Изменился файл Steam");
            ctx.request.check()?;
            write_atomic(&cache, &data)?;
        }
    } else {
        spec.ensure(ctx, "Steam").await?;
        let data = read(&cache, size)?;
        ensure!(sha256(&data) == hash, "Изменился файл Steam");
        ctx.request.check()?;
        transport_files::preserve(ctx, &dest, file, &history)?;
        ctx.request.check()?;
        write_atomic(&dest, &data)?;
    }
    let _current = File::options().read(true).share_mode(1).open(&dest)?;
    ensure!(
        matches(&dest, Some(size), Some(hash)),
        "Установка Steam не подтверждена"
    );
    for retired in old {
        ctx.request.check()?;
        retired.remove()?;
    }
    Ok(sha256(
        format!(
            "managed-transport-v1\0{}\0{id}\0{file}\0{size}\0{hash}\0{hash}",
            text(row, "version")?
        )
        .as_bytes(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn preserve_installed_selection_and_recover_lost_cache() -> Result<()> {
        let exe = std::env::current_exe()?;
        let root = OwnedPath::directory(exe.parent().unwrap(), "component-recovery")?;
        let mc = root.0.join("Minecraft");
        let pack = mc.join("Packs/Pack");
        fs::create_dir_all(&pack)?;
        let mut req = crate::LaunchRequest::new(
            &mc,
            &pack,
            mc.join("Personal/Instances/Pack"),
            "QA",
            "QA",
            1,
            2,
        );
        req.offline = true;
        let launcher = mc.join("Launcher");
        let dir = launcher.join("Components");
        let ctx = Preparation {
            request: &req,
            http: lm_io::Http::new()?,
            progress: &|_| {},
            desc: Descriptor::parse(
                &json!({"schemaVersion":1, "minecraftVersion":"1.20.1","loader":{"type":"vanilla"}}),
            )?,
            runtime: launcher.join("Runtimes/Pack"),
            shared: launcher.join("Shared"),
            launcher,
        };
        let cache = dir.join("catalog.json");
        let selected = dir
            .join("packs")
            .join(sha256(b"PACK"))
            .join("selection.json");
        let fixture = |rev: &str, bytes: &[u8]| -> Result<(Value, PathBuf)> {
            let hash = sha256(bytes);
            let path = dir.join("objects").join(&hash).join("core.jar");
            write_atomic(&path, bytes)?;
            let doc = json!({
                "schemaVersion":1,"componentApiVersion":1,"minimumLauncherRelease":558,
                "sourceCommit":"e".repeat(40),"revision":rev,
                "artifacts":[{"id":"core","fileName":"core.jar","sizeBytes":bytes.len(),
                  "sha256":hash,"url":format!("https://github.com/MarkZamore/LANMinecraft-Components/releases/download/{rev}/core.jar")}],
                "componentRules":[{"runtimeKind":"java","componentIds":["core"]}],
                "javaCatalog":{"schemaVersion":1,"rules":[],"defaultMajorVersion":17,"releases":[{"majorVersion":17,"runtimeId":"jre-17"}]},
                "steamCatalog":{"schemaVersion":2,"publisher":"MarkZamore","componentId":"e4steam","builds":[],
                "capabilities":["native-lan-settings-ui-hidden-or-absent","modern-configured-online-mode-at-native-publish","author-steam-authentication-retained"]}
            });
            let raw = format!("{doc}\r\n");
            Ok((
                json!({"schemaVersion":1,"catalogJson":raw,"catalogSha256":sha256(raw.as_bytes())}),
                path,
            ))
        };
        let (old, path) = fixture("old", b"first")?;
        let (new, _) = fixture("new", b"other")?;
        write_json(&cache, &old)?;
        let first = prepare(&ctx).await?;
        assert!(!selected.exists());
        first.commit()?;
        drop(first);
        let saved = fs::read(&selected)?;
        write_json(&cache, &new)?;
        let reopened = prepare(&ctx).await?;
        assert_eq!(reopened.revision, "old");
        assert_eq!(reopened.catalog_sha, old["catalogSha256"]);
        assert!(fs::write(&path, b"wrong").is_err());
        drop(reopened);
        fs::write(&path, b"wrong")?;
        assert!(prepare(&ctx).await.is_err());
        assert_eq!(fs::read(&selected)?, saved);
        fs::write(&path, b"first")?;
        let mut entry: Value = serde_json::from_slice(&saved)?;
        entry["componentHashes"] = json!(["f".repeat(64)]);
        write_json(&selected, &entry)?;
        assert!(prepare(&ctx).await.is_err());
        write_atomic(&selected, &saved)?;
        write_atomic(&cache, b"broken")?;
        assert!(verified_cache(&mc, 559).is_none());
        assert!(cached_steam_catalog(&mc, 559).is_some());
        assert!(cached_steam_catalog(&mc, 557).is_none());
        assert_eq!(prepare(&ctx).await?.revision, "old");
        fs::remove_dir(&pack)?;
        assert!(cached_steam_catalog(&mc, 559).is_none());
        fs::create_dir(&pack)?;
        entry["catalogSha256"] = json!("0".repeat(64));
        write_json(&selected, &entry)?;
        assert!(cached_steam_catalog(&mc, 559).is_none());
        assert!(prepare(&ctx).await.is_err());
        Ok(())
    }
    #[test]
    fn steam_selection_has_exclusive_upper_bound() {
        let index = json!({"builds":[{"loaders":["Forge"],"minimumMinecraftVersion":[1,19],"exclusiveMaximumMinecraftVersion":[1,20]}]});
        assert!(supports_steam(&index, "1.19.2", "forge", false));
        assert!(!supports_steam(&index, "1.20", "forge", false));
        assert!(!supports_steam(&index, "1.19.2", "fabric", false));
    }
    #[test]
    fn matches_558_java_boundaries() {
        let rules = json!({"rules":[{"minimumMinecraftVersion":[2],"majorVersion":25},{"minimumMinecraftVersion":[1,20,5],"majorVersion":21},
            {"minimumMinecraftVersion":[1,17],"majorVersion":17},{"minimumMinecraftVersion":[1],"majorVersion":8}]});
        for row in crate::reference()["java"].as_array().unwrap() {
            assert_eq!(
                major_for(&rules, row[0].as_str().unwrap()),
                row[1].as_u64().map(|n| n as u32)
            );
        }
    }
}

#[cfg(test)]
mod adapter_checks;
#[cfg(test)]
mod transport_checks;

#[cfg(test)]
mod launch_checks;
