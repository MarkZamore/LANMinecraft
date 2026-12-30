//! A snapshot and its exact Java and Steam pins live for an entire launch.
use crate::{Descriptor, Preparation, store::*};
use anyhow::{Context, Result, bail, ensure};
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
    Some(verified_cache(mc, release)?["steamCatalog"].take())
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
    let mut candidates = Vec::new();
    if !ctx.request.offline {
        let remote = format!("{INDEX}?cache={}", nonce());
        if let Ok(Ok(bytes)) =
            tokio::time::timeout(Duration::from_secs(8), ctx.get(&remote, 8 << 20)).await
            && let Ok(raw) = String::from_utf8(bytes)
        {
            candidates.push((raw, true));
        }
    }
    ctx.request.check()?;
    if let Ok(entry) = cached(&selected)
        && entry["descriptorHash"] == ctx.desc.hash
        && entry["packRelativePath"] == name
        && let Some(raw) = entry["catalogJson"].as_str()
    {
        candidates.push((raw.to_owned(), false));
    }
    if let Ok(entry) = cached(&cache)
        && let Some(raw) = entry["catalogJson"].as_str()
    {
        candidates.push((raw.to_owned(), false));
    }
    let mut last = None;
    let mut seen = BTreeSet::new();
    for (raw, online) in candidates {
        let digest = sha256(raw.as_bytes());
        if !seen.insert(digest.clone()) {
            continue;
        }
        match materialize(ctx, &raw, &digest, &selected).await {
            Ok(c) => {
                if online {
                    write_json(
                        &cache,
                        &json!({"schemaVersion":1,"catalogJson":raw,"catalogSha256":digest}),
                    )?;
                }
                return Ok(c);
            }
            Err(e) => {
                ctx.request.check()?;
                last = Some(e);
            }
        }
    }
    Err(last
        .unwrap_or_else(|| anyhow::anyhow!("Для первой загрузки компонентов требуется интернет")))
}
async fn materialize(
    ctx: &Preparation<'_>,
    raw: &str,
    digest: &str,
    selection: &Path,
) -> Result<Components> {
    let doc: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
    validate(&doc, ctx.request.release)?;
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
        spec.ensure(ctx, "Компоненты").await?;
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
        catalog_sha: digest.to_owned(),
        revision: text(&doc, "revision")?.into(),
        transport_fingerprint: fingerprint,
        transport_version,
        hashes,
        selection: selection.to_owned(),
        snapshot,
        _leases: leases,
    })
}
async fn install_transport(ctx: &Preparation<'_>, steam: &Value, sharing: bool) -> Result<String> {
    let Some(row) = transport(steam, &ctx.desc.game, &ctx.desc.loader, sharing) else {
        ensure!(!sharing, "Отсутствует транспорт Steam для Java 8");
        return Ok(sha256(b"managed-transport-v1\0none"));
    };
    let file = segment(text(row, "fileName")?)?;
    let tag = segment(text(row, "deliveryTag")?)?;
    let hash = text(row, "sha256")?;
    verify_hex(hash, 64)?;
    let size = row["sizeBytes"]
        .as_u64()
        .context("Неизвестный размер e4steam")?;
    let source = text(row, "downloadUrl")?;
    ensure!(
        source == format!("https://github.com/MarkZamore/e4steam/releases/download/{tag}/{file}")
            && file.ends_with(".jar")
            && row["profile"] == steam["profile"]
            && row["version"] == row["authorVersion"]
            && size <= 256 << 20,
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
    let mods = safe_join(&ctx.request.instance, Path::new("mods"))?;
    fs::create_dir_all(&mods)?;
    let dest = safe_join(&mods, Path::new(file))?;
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
        if ["builds", "history", "java8Builds"]
            .iter()
            .flat_map(|k| steam[*k].as_array().into_iter().flatten())
            .any(|a| {
                a["fileName"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&name))
                    && a["sha256"]
                        .as_str()
                        .is_some_and(|h| matches(&path, a["sizeBytes"].as_u64(), Some(h)))
            })
        {
            old.push(path)
        } else {
            bail!("В папке mods есть несовместимый файл {name}");
        }
    }
    let spec = FileSpec::pinned(cache.clone(), source, size, hash)?;
    if matches(&dest, Some(size), Some(hash)) {
        if !spec.valid() {
            write_atomic(&cache, &read(&dest, size)?)?;
        }
    } else {
        spec.ensure(ctx, "Steam").await?;
        let data = read(&cache, size)?;
        ensure!(sha256(&data) == hash, "Изменился файл Steam");
        write_atomic(&dest, &data)?;
    }
    for path in old {
        fs::remove_file(path)?;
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
