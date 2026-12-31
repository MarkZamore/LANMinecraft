//! Bind only adapters selected by the current immutable component snapshot.
use crate::{Preparation, catalog::Components, game::Profile, store::*};
use anyhow::{Context, Result, ensure};
use lm_io::{safe_join, write_atomic};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub struct Hooks {
    pub args: Vec<String>,
    pub notice_dir: Option<OwnedPath>,
}

const TRAFFIC: &str = "minecraft/portable/identity/PortableTrafficTransformer.class";

pub(super) fn config_hash(state: &Value) -> Result<String> {
    let mut data = String::new();
    for name in [
        "descriptorHash",
        "targetRoot",
        "adapterSha256",
        "componentCatalogRevision",
        "componentCatalogSha256",
        "mappingSha256",
    ] {
        data.push_str(text(state, name)?);
        data.push_str("\r\n");
    }
    let props: BTreeMap<String, String> = serde_json::from_value(state["properties"].clone())?;
    for (k, v) in props {
        data.push_str(&format!("{k}={v}\r\n"));
    }
    for field in ["targets", "preflightSources"] {
        let mut items: Vec<_> = state[field]
            .as_array()
            .context("Неизвестные классы адаптера")?
            .iter()
            .collect();
        items.sort_by_key(|v| v["className"].as_str());
        for item in items {
            if field == "preflightSources" {
                data.push_str(&format!(
                    "source:{}={}=",
                    text(item, "className")?,
                    text(item, "jarPath")?
                ));
            } else {
                data.push_str(&format!("{}=", text(item, "className")?));
            }
            data.push_str(text(item, "sha256")?);
            data.push_str("\r\n");
        }
    }
    Ok(sha256(data.as_bytes()))
}

pub(super) fn state_path(ctx: &Preparation<'_>) -> Result<PathBuf> {
    let key = sha256(
        ctx.request
            .instance
            .to_string_lossy()
            .to_uppercase()
            .as_bytes(),
    );
    safe_join(
        &ctx.launcher,
        &Path::new("Components/configurations")
            .join(&ctx.desc.hash)
            .join(key)
            .join("adapter-state.json"),
    )
}
pub(super) fn validate_sharing<'a>(
    ctx: &Preparation<'_>,
    properties: &BTreeMap<String, String>,
    targets: impl Iterator<Item = &'a str> + Clone,
) -> Result<()> {
    if !ctx.desc.sharing {
        return Ok(());
    }
    let enabled = |key: &str| properties.get(key).is_some_and(|v| v == "true");
    let verified = |key: &str| {
        properties.get(key).is_some_and(|aliases| {
            aliases
                .split(',')
                .map(str::trim)
                .any(|alias| !alias.is_empty() && targets.clone().any(|name| name == alias))
        })
    };
    ensure!(
        enabled("lanPreserveWorldSettingsEnabled")
            && enabled("lanPublishEnabled")
            && enabled("steamDiscoveryEnabled")
            && verified("integratedServerClasses")
            && verified("playerListClasses")
            && (ctx.desc.game != "1.18.2"
                || enabled("pauseLegacyReportingEnabled") && verified("pauseScreenClasses")),
        "Не удалось подтвердить сохранение настроек мира при сетевой игре"
    );
    Ok(())
}

fn cached(
    ctx: &Preparation<'_>,
    c: &Components,
    agent: &Path,
    title: &str,
) -> Result<BTreeMap<String, String>> {
    let root = &ctx.request.minecraft;
    let instance = &ctx.request.instance;
    let state = json_file(&state_path(ctx)?, 4 << 20)?;
    let props = &state["properties"];
    ensure!(
        state["schemaVersion"] == 16
            && state["descriptorHash"] == ctx.desc.hash
            && state["adapterSha256"] == hash_file(agent, false)?
            && state["componentCatalogRevision"] == c.revision
            && state["componentCatalogSha256"] == c.catalog_sha
            && state["configurationSha256"] == config_hash(&state)?
            && text(&state, "targetRoot")?.eq_ignore_ascii_case(&instance.to_string_lossy())
            && props["managedTransportFingerprint"] == c.transport_fingerprint
            && props["enabled"] != "false"
            && props["steamDiscoveryClientEnabled"] != "false"
            && props["windowTitleText"] == title
            && props["windowTitleEnabled"] == "true"
            && props["windowTitleConfigSha256"]
                == sha256(format!("pack-name-v1\0{title}").as_bytes()),
        "Изменился набор компонентов адаптера"
    );
    let mut checked = BTreeSet::new();
    let mut verify = |name: &str, size: u64, hash: &str| -> Result<()> {
        let target = safe_join(root, Path::new(name).strip_prefix(root)?)?;
        if checked.insert((target.clone(), hash.to_owned())) {
            ensure!(
                matches(&target, Some(size), Some(hash)),
                "Изменился игровой JAR"
            );
        }
        Ok(())
    };
    verify(
        text(&state, "mappingPath")?,
        state["mappingSizeBytes"]
            .as_u64()
            .context("Нет размера таблицы")?,
        text(&state, "mappingSha256")?,
    )?;
    for field in ["targets", "preflightSources"] {
        let rows = state[field]
            .as_array()
            .context("Неизвестная версия адаптера")?;
        ensure!(
            !rows.is_empty() || field == "preflightSources",
            "Нет проверенных классов"
        );
        for t in rows {
            verify(
                text(t, "jarPath")?,
                t["sizeBytes"].as_u64().context("Нет размера JAR")?,
                text(t, "sha256")?,
            )?;
        }
    }
    let properties = serde_json::from_value(props.clone())?;
    validate_sharing(
        ctx,
        &properties,
        state["targets"]
            .as_array()
            .context("Нет проверенных классов")?
            .iter()
            .filter_map(|item| item["className"].as_str()),
    )?;
    Ok(properties)
}
fn icons(ctx: &Preparation<'_>, profile: &Profile) -> Result<Option<PathBuf>> {
    let game = &ctx.desc.game;
    let client = safe_join(
        &ctx.shared,
        Path::new(&format!("versions/{game}/{game}.jar")),
    )?;
    let mut zip = ZipArchive::new(File::open(client)?)?;
    let index = segment(text(&profile.base["assetIndex"], "id")?)?;
    let assets = json_file(
        &safe_join(
            &ctx.shared,
            Path::new(&format!("assets/indexes/{index}.json")),
        )?,
        32 << 20,
    )?;
    let mut icons = ZipWriter::new(Cursor::new(Vec::new()));
    let mut count = 0;
    for size in [128, 16, 256, 32, 48] {
        let name = format!("icons/icon_{size}x{size}.png");
        let mut bytes = Vec::new();
        if let Some(hash) = assets["objects"][&name]["hash"].as_str() {
            verify_hex(hash, 40)?;
            let src = safe_join(
                &ctx.shared,
                Path::new(&format!("assets/objects/{}/{hash}", &hash[..2])),
            )?;
            if matches(&src, None, Some(hash)) {
                bytes = read(&src, 1 << 20)?;
            }
        }
        if bytes.is_empty() {
            for path in [name.clone(), format!("assets/minecraft/{name}")] {
                if let Ok(entry) = zip.by_name(&path)
                    && entry.size() <= 1 << 20
                {
                    entry.take(1 << 20).read_to_end(&mut bytes)?;
                    break;
                }
            }
        }
        if bytes.is_empty() {
            continue;
        }
        icons.start_file(&name, SimpleFileOptions::default())?;
        icons.write_all(&bytes)?;
        count += 1;
    }
    if count == 0 {
        return Ok(None);
    }
    let bytes = icons.finish()?.into_inner();
    let output = safe_join(
        &ctx.launcher,
        &Path::new("WindowPresentation")
            .join(sha256(&bytes))
            .join("icons.jar"),
    )?;
    if !matches(&output, Some(bytes.len() as u64), Some(&sha256(&bytes))) {
        write_atomic(&output, &bytes)?;
    }
    Ok(Some(output))
}
pub async fn prepare(
    ctx: &Preparation<'_>,
    c: &Components,
    profile: &Profile,
    java: &Path,
) -> Result<Hooks> {
    let title = ctx.request.name()?;
    let mut args = Vec::new();
    let mut traffic = false;
    if ctx.desc.sharing && c.major == 8 {
        args.extend([
            "-Dlink.e4steam.launcherManagedLan=true".into(),
            format!("-Dlink.e4steam.launcherPlayerName={}", ctx.request.nickname),
        ]);
    } else if ctx.desc.loader == "legacyfabric" && ctx.desc.game == "1.6.4" {
        args.extend([
            "-Dminecraft.portable.legacy.enabled=true".into(),
            format!(
                "-Dminecraft.portable.legacy.registry={}",
                ctx.request
                    .minecraft
                    .join("Personal/legacy-identity-profiles.properties")
                    .display()
            ),
            format!("-Dminecraft.portable.identity.windowTitleText={title}"),
        ]);
    } else if let Some(agent) = c.files.get("identity-adapter") {
        let props = if let Ok(verified) = cached(ctx, c, agent, title) {
            verified
        } else {
            crate::mappings::resolve(ctx, c, profile, java, agent, title).await?
        };
        if !props.is_empty() {
            if c.transport_version.is_some() {
                traffic = ZipArchive::new(File::open(agent)?)?
                    .index_for_name(TRAFFIC)
                    .is_some();
            }
            args.push("-Dminecraft.portable.identity.enabled=true".into());
            for (k, v) in props {
                args.push(format!("-Dminecraft.portable.identity.{k}={v}"));
            }
            args.push(format!("-javaagent:{}", agent.display()));
        }
    } else {
        ensure!(
            !ctx.desc.sharing,
            "Нет адаптера для сохранения настроек мира при сетевой игре"
        );
    }
    let direct = ctx
        .request
        .extra_jvm
        .iter()
        .any(|a| a.starts_with("-Dlanminecraft.route="));
    let legacy = (ctx.desc.sharing && c.major == 8)
        || (ctx.desc.loader == "legacyfabric" && ctx.desc.game == "1.6.4");
    if direct && !legacy {
        let matches = |k: &str, v: &str| {
            args.iter()
                .any(|a| a == &format!("-Dminecraft.portable.identity.{k}={v}"))
        };
        ensure!(
            c.transport_version.is_some()
                && matches("steamDiscoveryEnabled", "true")
                && !matches("steamDiscoveryClientEnabled", "false")
                && matches("lanPublishEnabled", "true"),
            "Сетевой адаптер этой версии Minecraft не поддерживает прямое подключение. Выберите Steam."
        );
        let jar = c
            .files
            .get("identity-adapter")
            .context("Нет сетевого адаптера Minecraft")?;
        let mut archive = ZipArchive::new(File::open(jar)?)?;
        for class in [
            "PortableDirectBridgeTransformer",
            "PortableDirectListenerTransformer",
        ] {
            archive
                .by_name(&format!("minecraft/portable/identity/{class}.class"))
                .context("Обновите адаптеры с подключением к интернету или выберите Steam.")?;
        }
    }
    args.push(format!("-Dlanminecraft.window.title={title}"));
    if let Some(jar) = icons(ctx, profile)? {
        args.push(format!("-Dlanminecraft.window.icons={}", jar.display()));
    }
    let overlay = || -> Result<(OwnedPath, Vec<String>)> {
        let agent = c.files.get("notice-overlay").context("Нет уведомлений")?;
        let dir = safe_join(
            &std::path::absolute(&ctx.launcher)?,
            &Path::new("NoticeOverlay/Sessions").join(&sha256(nonce().as_bytes())[..32]),
        )?;
        fs::create_dir_all(dir.parent().context("Неизвестный путь")?)?;
        fs::create_dir(&dir)?;
        let dir = OwnedPath(dir);
        lm_steam::notices::prepare(&dir.0)?;
        let flags = vec![
            format!("-javaagent:{}", agent.display()),
            format!("-Dlanminecraft.notice.directory={}", dir.0.display()),
        ];
        Ok((dir, flags))
    };
    let notice_dir = if let Ok((dir, flags)) = overlay() {
        args.extend(flags);
        Some(dir)
    } else {
        None
    };
    if legacy && (direct || (notice_dir.is_some() && c.transport_version.is_some())) {
        ensure!(
            c.transport_version.is_some(),
            "Нет сетевого компонента Steam для этой версии Minecraft"
        );
        let session = notice_dir
            .as_ref()
            .context("Не удалось подготовить каталог сетевого адаптера")?;
        let overlay = c
            .files
            .get("notice-overlay")
            .context("Нет компонента сетевой игры")?;
        let temp = safe_join(
            &ctx.request.minecraft,
            &Path::new("Personal/Temp/Java").join(title),
        )?;
        if let Some((agent, supported)) = unpack_direct(overlay, &session.0, &temp, direct)? {
            traffic = supported;
            args.push(format!("-javaagent:{}", agent.display()));
        }
    }
    ensure!(
        !direct || traffic,
        "Для прямого входа обновите сетевые компоненты с подключением к интернету. Для игры через Steam выберите Steam."
    );
    if traffic {
        args.push("-Dlanminecraft.telemetry=true".into());
        args.push("-Dlanminecraft.tickets=true".into());
    }
    Ok(Hooks { args, notice_dir })
}

// The legacy agent is part of the pinned Java artifact. Only expose the exact
// nested jar to this game and reuse the session's existing crash cleanup.
fn unpack_direct(
    overlay: &Path,
    session: &Path,
    temp: &Path,
    direct: bool,
) -> Result<Option<(PathBuf, bool)>> {
    const MAX: u64 = 1024 * 1024;
    const ENTRY: &str = "portable-direct-agent.jar";
    let mut zip = ZipArchive::new(File::open(overlay)?)?;
    if !direct && zip.index_for_name(ENTRY).is_none() {
        return Ok(None);
    }
    let jar = zip
        .by_name(ENTRY)
        .context("Обновите сетевые компоненты через интернет или выберите Steam.")?;
    ensure!(
        (1..=MAX).contains(&jar.size()),
        "Неверный размер сетевого адаптера"
    );
    let mut bytes = Vec::new();
    jar.take(MAX + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX, "Слишком большой сетевой адаптер");
    let mut archive = ZipArchive::new(Cursor::new(&bytes))?;
    // A 569 client cannot silently negotiate the ticketless 568 protocol.
    let traffic = archive.index_for_name(TRAFFIC).is_some();
    ensure!(
        !direct || traffic,
        "Обновите сетевой адаптер с подключением к интернету или выберите Steam."
    );
    if !traffic {
        return Ok(None);
    }
    archive.by_name("META-INF/MANIFEST.MF")?;
    let mut hooks = Vec::new();
    archive
        .by_name("portable-direct-hooks.jar")?
        .take(MAX + 1)
        .read_to_end(&mut hooks)?;
    ensure!(
        !hooks.is_empty() && hooks.len() <= MAX as usize,
        "Неверный размер сетевых компонентов"
    );
    // On Java 8 for Windows the bootstrap loader may still hold the hooks
    // open during deleteOnExit. Remove only byte-identical generated copies.
    for entry in fs::read_dir(temp).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name.to_str().is_some_and(temporary_direct_jar)
            && let Ok(path) = safe_join(temp, Path::new(&name))
            && matches(&path, Some(hooks.len() as u64), Some(&sha256(&hooks)))
        {
            let _ = fs::remove_file(path);
        }
    }
    let path = safe_join(session, Path::new(ENTRY))?;
    write_atomic(&path, &bytes)?;
    Ok(Some((path, traffic)))
}

fn temporary_direct_jar(name: &str) -> bool {
    name.strip_prefix("portable-direct-hooks")
        .and_then(|s| s.strip_suffix(".jar"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

#[test]
fn legacy_steam_only_installs_the_new_agent_and_direct_requires_tickets() -> Result<()> {
    let dir = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "network-agent")?;
    let overlay = dir.0.join("agent.jar");
    let agent = dir.0.join("portable-direct-agent.jar");
    let temp = dir.0.join("tmp");
    for supported in [false, true] {
        let mut inner = ZipWriter::new(Cursor::new(Vec::new()));
        inner.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())?;
        inner.start_file("portable-direct-hooks.jar", SimpleFileOptions::default())?;
        inner.write_all(b"inner hooks")?;
        if supported {
            inner.start_file(TRAFFIC, SimpleFileOptions::default())?;
        }
        let bytes = inner.finish()?.into_inner();
        let mut outer = ZipWriter::new(Cursor::new(Vec::new()));
        outer.start_file("portable-direct-agent.jar", SimpleFileOptions::default())?;
        outer.write_all(&bytes)?;
        write_atomic(&overlay, &outer.finish()?.into_inner())?;
        for direct in [false, true] {
            let result = unpack_direct(&overlay, &dir.0, &temp, direct);
            if direct && !supported {
                assert!(result.is_err() && !agent.exists());
                continue;
            }
            let result = result?;
            if supported {
                assert_eq!(result, Some((agent.clone(), supported)));
                assert_eq!(fs::read(&agent)?, bytes);
                fs::remove_file(&agent)?;
            } else {
                assert!(result.is_none() && !agent.exists());
            }
        }
    }
    Ok(())
}

#[test]
fn only_numbered_bootstrap_copies_can_expire() {
    assert!(temporary_direct_jar("portable-direct-hooks123.jar"));
    for name in [
        "portable-direct-hooks.jar",
        "portable-direct-hooks1.zip",
        "portable-direct-hooks-test.jar",
        "my-portable-direct-hooks3.jar",
    ] {
        assert!(!temporary_direct_jar(name));
    }
}
