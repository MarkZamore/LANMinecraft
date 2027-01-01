//! Authlib's public class names are stable even when the game is obfuscated.
use crate::{Preparation, catalog::Components, game::Profile, identity, java, store::*};
use anyhow::{Context, Result, ensure};
use lm_io::safe_join;
use std::path::PathBuf;
use std::{collections::BTreeMap, fs::File, path::Path, time::Duration};
use zip::ZipArchive;
const AUTHLIB: [&str; 5] = [
    "com/mojang/authlib/yggdrasil/TextureUrlChecker",
    "com/mojang/authlib/yggdrasil/YggdrasilMinecraftSessionService",
    "com/mojang/authlib/services/MinecraftServicesSessionService",
    "com/mojang/authlib/services/MinecraftServicesDiscoveryService",
    "com/mojang/authlib/GameProfile",
];
pub(super) type Properties = BTreeMap<String, String>;
fn supports_named_discovery(game: &str, loader: &str, transport: &str) -> bool {
    matches!(transport, "0.3.2" | "0.3.4" | "0.3.8")
        || (game, loader, transport) == ("26.4.1", "fabric", "0.3.10")
}

fn authlib() -> Properties {
    let mut p:Properties=[
        ("identityHooksEnabled","false"), ("xaeroWaypointEnabled","false"), ("ftbTeleportEnabled","false"),
        ("solarFluxSyncEnabled","false"),("loginClasses","net/minecraft/server/network/ServerLoginPacketListenerImpl"),
        ("ftbTeleportClasses","dev/ftb/mods/ftbchunks/client/gui/WaypointEditorScreen$RowPanel,dev/ftb/mods/ftbchunks/client/mapicon/WaypointMapIcon,dev/ftb/mods/ftbchunks/net/TeleportFromMapPacket"),
        ("solarFluxPackClasses","org/zeith/solarflux/client/SolarFluxResourcePack"),
        ("xaeroWaypointTeleportClasses","xaero/hud/minimap/waypoint/WaypointTeleport"),
        ("lanPublishEnabled","false"),("lanShareScreenClasses","net/minecraft/client/gui/screens/ShareToLanScreen"),
        ("perPlayerChunksEnabled","false"), ("chunkMapClasses","net/minecraft/server/level/ChunkMap"),
        ("serverPlayerClasses","net/minecraft/server/level/ServerPlayer"),("trackedEntityClasses","net/minecraft/server/level/ChunkMap$TrackedEntity"),
        ("guestMovementEnabled","false"),("movementListenerClasses","net/minecraft/server/network/ServerGamePacketListenerImpl"),
        ("steamDiscoveryEnabled","false"),("textureUrlCheckerMethods","isAllowedTextureDomain,isWhitelistedDomain"),
        ("textureUrlCheckerDescriptors","(Ljava/lang/String;)Z"),("skinReaderMethods","getTextures,getPackedTextures"),
        ("gameProfileClasses",AUTHLIB[4]),("modernSkinLookupEnabled","false"),("playerInfoSkinEnabled","false"),
        ("playerInfoClasses","net/minecraft/client/multiplayer/PlayerInfo"),
    ].into_iter().map(|(k,v)|(k.to_owned(),v.to_owned())).collect();
    p.insert("textureUrlCheckerClasses".into(), AUTHLIB[..4].join(","));
    p
}
pub(super) type Sources = BTreeMap<String, PathBuf>;
struct Candidate {
    properties: Properties,
    mapping: PathBuf,
    targets: Sources,
    sources: Sources,
}
impl Candidate {
    fn base(ctx: &Preparation<'_>, c: &Components, profile: &Profile, title: &str) -> Result<Self> {
        let jar = profile
            .classpath
            .iter()
            .find(|p| {
                p.file_name()
                    .is_some_and(|s| s.to_string_lossy().starts_with("authlib-"))
            })
            .context("В профиле отсутствует authlib")?;
        let archive = ZipArchive::new(File::open(jar)?)?;
        let targets: Sources = AUTHLIB
            .into_iter()
            .filter(|n| archive.index_for_name(&format!("{n}.class")).is_some())
            .map(|n| (n.to_owned(), jar.clone()))
            .collect();
        ensure!(
            targets.contains_key(AUTHLIB[4])
                && (targets.contains_key(AUTHLIB[1])
                    || (targets.contains_key(AUTHLIB[2]) && targets.contains_key(AUTHLIB[3]))),
            "Неизвестная версия authlib"
        );
        let mut properties = authlib();
        properties.insert(
            "managedTransportFingerprint".into(),
            c.transport_fingerprint.clone(),
        );
        properties.insert("windowTitleText".into(), title.to_owned());
        properties.insert(
            "windowTitleConfigSha256".into(),
            sha256(format!("pack-name-v1\0{title}").as_bytes()),
        );
        properties.insert("windowTitleEnabled".into(), "false".into());
        properties.insert(
            "steamDiscoveryScreenClasses".into(),
            "net/minecraft/client/gui/screens/multiplayer/JoinMultiplayerScreen".into(),
        );
        let mut candidate = Self {
            properties,
            mapping: jar.clone(),
            sources: targets.clone(),
            targets,
        };
        let game = &ctx.desc.game;
        let client = safe_join(
            &ctx.shared,
            Path::new(&format!("versions/{game}/{game}.jar")),
        )?;
        let archive = ZipArchive::new(File::open(&client)?)?;
        if archive
            .index_for_name("net/minecraft/client/Minecraft.class")
            .is_some()
        {
            candidate.named(ctx, c, &client, &archive)?;
        } else if let Some(map) = crate::remap::extend(
            ctx,
            &client,
            c.transport_version.as_deref(),
            &mut candidate.properties,
            &mut candidate.targets,
            &mut candidate.sources,
        )? {
            candidate.mapping = map;
        }
        Ok(candidate)
    }

    fn named(
        &mut self,
        ctx: &Preparation<'_>,
        c: &Components,
        client: &Path,
        archive: &ZipArchive<File>,
    ) -> Result<()> {
        let p = &mut self.properties;
        let transport = c
            .transport_version
            .as_deref()
            .filter(|s| supports_named_discovery(&ctx.desc.game, &ctx.desc.loader, s));
        let lan = archive
            .index_for_name("net/minecraft/client/gui/screens/WorldOptionsScreen.class")
            .is_some();
        for (key, value) in include_str!("named.properties")
            .lines()
            .filter_map(|s| s.split_once('='))
        {
            if key.starts_with("steam") && transport.is_none() {
                continue;
            }
            if !lan
                && !key.starts_with("windowTitle")
                && !key.starts_with("createTitle")
                && !key.starts_with("skinManager")
                && key != "modernSkinLookupEnabled"
            {
                continue;
            }
            p.insert(key.to_owned(), value.to_owned());
        }
        if lan && ctx.desc.game == "26.4.1" {
            p.insert("pausePlayerReportingFields".into(), "OTHER_PLAYERS".into());
        }
        if let Some(v) = transport
            && lan
        {
            p.insert(
                "steamDiscoveryMinecraftVersion".into(),
                ctx.desc.game.clone(),
            );
            p.insert("steamDiscoveryTransportVersion".into(), v.to_owned());
        }
        self.mapping = client.to_owned();
        for (key, values) in p.iter().filter(|(k, _)| k.ends_with("Classes")) {
            for alias in values.split(',') {
                let name = alias.replace('.', "/");
                if archive.index_for_name(&format!("{name}.class")).is_none() {
                    continue;
                }
                self.sources.insert(name.clone(), client.to_owned());
                if matches!(key.as_str(), "skinManagerClasses" | "windowTitleClasses")
                    || lan
                        && matches!(
                            key.as_str(),
                            "lanShareScreenClasses"
                                | "pauseScreenClasses"
                                | "chunkMapClasses"
                                | "movementListenerClasses"
                        )
                    || lan
                        && transport.is_some()
                        && matches!(
                            key.as_str(),
                            "steamDiscoveryScreenClasses"
                                | "steamDiscoveryLanListClasses"
                                | "steamDiscoveryLanEntryClasses"
                                | "integratedServerClasses"
                        )
                {
                    self.targets.insert(name, client.to_owned());
                }
            }
        }
        Ok(())
    }

    async fn verify(&self, ctx: &Preparation<'_>, java: &Path, agent: &Path) -> Result<()> {
        let flags: Vec<_> = self
            .properties
            .iter()
            .map(|(k, v)| format!("-Dminecraft.portable.identity.{k}={v}"))
            .collect();
        let console = java.join("bin/java.exe");
        let timeout = Duration::from_secs(30);
        let mut sources = Vec::new();
        for (name, path) in &self.sources {
            sources.push(format!("{name}={}", path.display()));
        }
        for (i, (target, jar)) in self.targets.iter().enumerate() {
            ctx.report("Проверка адаптера", i as u64, self.targets.len() as u64);
            let mut args = flags.clone();
            args.extend([
                "-cp".into(),
                agent.display().to_string(),
                "minecraft.portable.identity.PortableIdentityPreflight".into(),
                jar.display().to_string(),
                target.to_owned(),
            ]);
            args.extend(sources.iter().cloned());
            java::run_tool(
                ctx,
                &console,
                &args,
                timeout,
                &format!("Проверка класса {target}"),
            )
            .await
            .with_context(|| format!("Проверка класса {target}"))?;
            if AUTHLIB[..4].contains(&target.as_str()) {
                let scratch = OwnedPath::directory(&ctx.runtime, ".skin-test")?;
                let registry = scratch.0.join("skin-preflight.properties");
                let uuid = "00000000-0000-4000-8000-000000000001";
                let hash = "1".repeat(64);
                let url = format!("http://127.0.0.1:35658/skin/{uuid}/{hash}");
                let other = format!("http://127.0.0.1:35658/skin/{uuid}/{}", "2".repeat(64));
                std::fs::write(&registry, format!("{uuid}|{hash}|classic|{url}"))?;
                let mut args = vec![
                    "-Dminecraft.portable.identity.enabled=true".to_string(),
                    format!("-Dminecraft.portable.skin.registry={}", registry.display()),
                ];
                args.extend(flags.iter().cloned());
                args.extend([
                    format!("-javaagent:{}", agent.display()),
                    "-cp".into(),
                    format!("{};{}", agent.display(), jar.display()),
                    "minecraft.portable.identity.PortableSkinPreflight".into(),
                    url,
                    other,
                    "https://textures.minecraft.net/texture/portable-preflight".into(),
                ]);
                java::run_tool(ctx, &console, &args, timeout, "Проверка локальных скинов")
                    .await
                    .context("Проверка локальных скинов")?;
            }
        }
        Ok(())
    }
    fn save(&self, ctx: &Preparation<'_>, c: &Components, agent: &Path) -> Result<()> {
        use serde_json::json;
        use std::os::windows::fs::MetadataExt;
        let mut files = BTreeMap::new();
        for path in self
            .targets
            .values()
            .chain(self.sources.values())
            .chain([&self.mapping])
        {
            if files.contains_key(path) {
                continue;
            }
            let meta = path.metadata()?;
            files.insert(
                path,
                (
                    meta.len(),
                    meta.last_write_time() + 504_911_232_000_000_000,
                    hash_file(path, false)?,
                ),
            );
        }
        let snapshot = |items: &Sources| {
            items.iter().map(|(name,path)|{
            let (size,ticks,sha)=&files[path];
            json!({"className":name,"jarPath":path,"sizeBytes":size,"lastWriteUtcTicks":ticks,"sha256":sha})
        }).collect::<Vec<_>>()
        };
        let (size, ticks, digest) = &files[&self.mapping];
        let mut state = json!({"schemaVersion":16,"descriptorHash":ctx.desc.hash,"targetRoot":ctx.request.instance,
            "adapterSha256":hash_file(agent,false)?,"componentCatalogRevision":c.revision,"componentCatalogSha256":c.catalog_sha,
            "mappingPath":self.mapping,"mappingSizeBytes":size,"mappingLastWriteUtcTicks":ticks,"mappingSha256":digest,
            "properties":self.properties,"targets":snapshot(&self.targets),"preflightSources":snapshot(&self.sources),
            "verifiedAtUtc":chrono::Utc::now().to_rfc3339()});
        state["configurationSha256"] = json!(identity::config_hash(&state)?);
        write_json(&identity::state_path(ctx)?, &state)
    }
}

pub async fn resolve(
    ctx: &Preparation<'_>,
    c: &Components,
    profile: &Profile,
    java: &Path,
    agent: &Path,
    title: &str,
) -> Result<Properties> {
    let candidate = Candidate::base(ctx, c, profile, title).context("Определение имён классов")?;
    identity::validate_sharing(
        ctx,
        &candidate.properties,
        candidate.targets.keys().map(String::as_str),
    )?;
    candidate.verify(ctx, java, agent).await?;
    candidate
        .save(ctx, c, agent)
        .context("Запись проверенных имён классов")?;
    Ok(candidate.properties)
}

#[cfg(test)]
mod named_tests {
    use super::supports_named_discovery;

    // RustMigration/STEAM.md: S01–S15. Only admit the verified named transport.
    #[test]
    fn discovery_preserves_old_versions_and_limits_new_fabric_transport() {
        for version in ["0.3.2", "0.3.4", "0.3.8"] {
            assert!(supports_named_discovery("26.3", "neoforge", version));
        }
        assert!(supports_named_discovery("26.4.1", "fabric", "0.3.10"));
        assert!(!supports_named_discovery("26.4", "fabric", "0.3.10"));
        assert!(!supports_named_discovery("26.4.1", "neoforge", "0.3.10"));
        assert!(!supports_named_discovery("26.4.1", "fabric", "0.3.11"));
    }
}
