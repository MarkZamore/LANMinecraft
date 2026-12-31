//! S14. No JVM. Synthetic ZIP entries exercise selection and cache validation,
//! never Java bytecode transformation. The Java path is deliberately absent.
use super::*;
use crate::{LaunchRequest, game::Profile, identity, remap};
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

const HANDSHAKE: &str = "net/minecraftforge/network/HandshakeHandler";
const FORGE: &str = "1.18.2-40.2.34";
const REQUIRED: [&str; 4] = [
    "lanPublishEnabled",
    "lanPreserveWorldSettingsEnabled",
    "steamDiscoveryEnabled",
    "pauseLegacyReportingEnabled",
];
fn jar(path: &Path, classes: &[&str]) -> Result<()> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for class in classes {
        zip.start_file(format!("{class}.class"), SimpleFileOptions::default())?;
        zip.write_all(b"synthetic")?;
    }
    write_atomic(path, &zip.finish()?.into_inner())
}
pub(super) fn request(root: &Path) -> LaunchRequest {
    let mut request = LaunchRequest::new(
        root,
        root.join("Packs/Demo"),
        root.join("Personal/Instances/Demo"),
        "QA",
        "",
        0,
        2,
    );
    request.offline = true;
    request
}
pub(super) fn fixture(request: &LaunchRequest) -> Result<(Preparation<'_>, Components, Profile)> {
    let launcher = request.minecraft.join("Launcher");
    let shared = launcher.join("Shared");
    let agent = launcher.join("Components/agent.jar");
    jar(&agent, &[])?;
    jar(&shared.join("versions/1.18.2/1.18.2.jar"), &[])?;
    write_json(
        &shared.join("assets/indexes/test.json"),
        &json!({"objects":{}}),
    )?;
    let ctx = Preparation {
        request,
        http: lm_io::Http::new()?,
        progress: &|_| {},
        desc: Descriptor::parse(&json!({"schemaVersion":1,"minecraftVersion":"1.18.2",
            "loader":{"type":"forge","version":"40.2.34"},"preserveWorldSettingsOnShare":true}))?,
        shared,
        runtime: launcher.join("PackRuntimes/Demo"),
        launcher,
    };
    let c = Components {
        major: 17,
        java: Value::Null,
        installer_uses_game_java: false,
        files: BTreeMap::from([("identity-adapter".into(), agent)]),
        catalog_sha: sha256(b"catalog"),
        revision: "fixture".into(),
        transport_fingerprint: sha256(b"transport"),
        transport_version: Some("0.3.4".into()),
        hashes: vec![],
        selection: PathBuf::new(),
        snapshot: Value::Null,
        _leases: vec![],
    };
    let profile = Profile {
        id: ctx.desc.profile_id(),
        base: json!({"assetIndex":{"id":"test"}}),
        child: Value::Null,
        classpath: vec![],
        natives: PathBuf::new(),
        virtual_assets: false,
        openal: None,
    };
    Ok((ctx, c, profile))
}
fn universal(ctx: &Preparation<'_>, version: &str) -> PathBuf {
    ctx.shared.join(format!(
        "libraries/net/minecraftforge/forge/{version}/forge-{version}-universal.jar"
    ))
}

#[test]
fn handshake_binds_only_the_exact_class_in_selected_universal() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s14-jar")?;
    let request = request(&root.0);
    let (ctx, _, _) = fixture(&request)?;
    let client = ctx.shared.join("versions/1.18.2/1.18.2.jar");
    let selected = universal(&ctx, FORGE);
    // A class in the base client or another version must not enable this hook.
    jar(&client, &[HANDSHAKE])?;
    jar(&universal(&ctx, "1.18.2-40.2.33"), &[HANDSHAKE])?;
    let check = |enabled: bool| -> Result<()> {
        let mut props = BTreeMap::new();
        let mut targets = BTreeMap::new();
        remap::extend(
            &ctx,
            &client,
            Some("0.3.4"),
            &mut props,
            &mut targets,
            &mut BTreeMap::new(),
        )?;
        assert_eq!(targets.get(HANDSHAKE), enabled.then_some(&selected));
        assert_eq!(
            props.get("forgeHandshakeSyncEnabled").map(String::as_str),
            enabled.then_some("true")
        );
        Ok(())
    };
    check(false)?;
    jar(
        &selected,
        &["net/minecraftforge/network/HandshakeHandler$Inner"],
    )?;
    check(false)?;
    jar(&selected, &[HANDSHAKE])?;
    check(true)?;
    jar(&selected, &[])?;
    check(false)?;
    Ok(())
}

fn pin(path: &Path, name: &str) -> Result<Value> {
    Ok(
        json!({"className":name,"jarPath":path,"sizeBytes":path.metadata()?.len(),
        "sha256":hash_file(path,false)?}),
    )
}
fn state(ctx: &Preparation<'_>, c: &Components) -> Result<Value> {
    let selected = universal(ctx, FORGE);
    let source = ctx.shared.join("source.jar");
    let support = ctx.shared.join("support.jar");
    let mapping = ctx.shared.join("mapping.txt");
    jar(&selected, &[HANDSHAKE])?;
    jar(&source, &["PlayerList", "IntegratedServer", "PauseScreen"])?;
    jar(&support, &["MinecraftServer"])?;
    write_atomic(&mapping, b"fixture")?;
    let mut state = json!({
        "schemaVersion":16, "descriptorHash":ctx.desc.hash, "targetRoot":ctx.request.instance,
        "componentCatalogRevision":c.revision, "componentCatalogSha256":c.catalog_sha,
        "adapterSha256":hash_file(&c.files["identity-adapter"],false)?,
        "mappingPath":mapping, "mappingSizeBytes":mapping.metadata()?.len(),
        "mappingSha256":hash_file(&mapping,false)?,
        "properties":{"enabled":"true","steamDiscoveryClientEnabled":"true",
            "windowTitleEnabled":"true","windowTitleText":"Demo",
            "windowTitleConfigSha256":sha256(b"pack-name-v1\0Demo"),
            "managedTransportFingerprint":c.transport_fingerprint,
            "integratedServerClasses":"alias, IntegratedServer",
            "playerListClasses":"PlayerList",
            "pauseScreenClasses":"PauseScreen",
            "forgeHandshakeSyncEnabled":"true"},
        "targets":[pin(&selected,HANDSHAKE)?,pin(&source,"PlayerList")?,
            pin(&source,"IntegratedServer")?,pin(&source,"PauseScreen")?],
        "preflightSources":[pin(&support,"MinecraftServer")?],
    });
    for flag in REQUIRED {
        state["properties"][flag] = json!("true");
    }
    Ok(state)
}
async fn prepare(
    ctx: &Preparation<'_>,
    c: &Components,
    profile: &Profile,
    mut state: Value,
) -> Result<identity::Hooks> {
    // Even a correctly checksummed cache must satisfy the requested sharing policy.
    state["configurationSha256"] = json!(identity::config_hash(&state)?);
    write_json(&identity::state_path(ctx)?, &state)?;
    identity::prepare(ctx, c, profile, &ctx.shared.join("missing-java")).await
}

#[tokio::test]
async fn network_features_follow_the_selected_adapter_not_the_launcher_version() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "network-hooks")?;
    let request = request(&root.0);
    let (ctx, mut c, profile) = fixture(&request)?;
    c.files
        .insert("notice-overlay".into(), ctx.launcher.join("notice.jar"));
    for enabled in [false, true] {
        if enabled {
            jar(
                &c.files["identity-adapter"],
                &["minecraft/portable/identity/PortableTrafficTransformer"],
            )?;
        }
        let hooks = prepare(&ctx, &c, &profile, state(&ctx, &c)?).await?;
        for key in ["telemetry", "tickets"] {
            assert_eq!(
                hooks.args.contains(&format!("-Dlanminecraft.{key}=true")),
                enabled
            );
        }
        let notice = hooks
            .args
            .iter()
            .find_map(|a| a.strip_prefix("-Dlanminecraft.notice.directory="))
            .context("notice directory missing")?;
        assert!(Path::new(notice).is_absolute());
    }
    Ok(())
}

#[tokio::test]
async fn sharing_rejects_each_missing_or_false_flag_even_in_consistent_state() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s14-flags")?;
    let request = request(&root.0);
    let (mut ctx, c, profile) = fixture(&request)?;
    let valid = state(&ctx, &c)?;
    let hooks = prepare(&ctx, &c, &profile, valid.clone()).await?;
    for flag in REQUIRED {
        assert!(
            hooks
                .args
                .contains(&format!("-Dminecraft.portable.identity.{flag}=true"))
        );
        for omit in [true, false] {
            let mut invalid = valid.clone();
            if omit {
                invalid["properties"].as_object_mut().unwrap().remove(flag);
            } else {
                invalid["properties"][flag] = json!("false");
            }
            let error = prepare(&ctx, &c, &profile, invalid)
                .await
                .err()
                .context("accepted incomplete policy")?;
            assert!(
                format!("{error:#}").contains("отсутствует authlib"),
                "{flag}: {error:#}"
            );
        }
    }
    for index in 1..4 {
        let mut bad = valid.clone();
        bad["targets"].as_array_mut().unwrap().remove(index);
        let error = prepare(&ctx, &c, &profile, bad)
            .await
            .err()
            .context("accepted missing target")?;
        assert!(format!("{error:#}").contains("отсутствует authlib"));
    }
    for (key, bad_alias) in [
        ("integratedServerClasses", ""),
        ("playerListClasses", "playerlist"),
        ("pauseScreenClasses", "MinecraftServer"),
    ] {
        let mut bad = valid.clone();
        bad["properties"][key] = json!(bad_alias);
        assert!(prepare(&ctx, &c, &profile, bad).await.is_err());
    }
    prepare(&ctx, &c, &profile, valid).await?;
    // 1.19.2 has no legacy pause hook. This must remain sufficient.
    ctx.desc.game = "1.19.2".into();
    jar(&ctx.shared.join("versions/1.19.2/1.19.2.jar"), &[])?;
    let mut modern = state(&ctx, &c)?;
    modern["properties"]["pauseLegacyReportingEnabled"] = json!("false");
    modern["targets"].as_array_mut().unwrap().remove(3);
    prepare(&ctx, &c, &profile, modern).await?;
    Ok(())
}

#[tokio::test]
async fn missing_identity_adapter_requires_an_explicit_modern_sharing_policy_to_block() -> Result<()>
{
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s14-adapter")?;
    let request = request(&root.0);
    let (mut ctx, mut c, profile) = fixture(&request)?;
    c.files.clear();
    let java = ctx.shared.join("missing-java");
    assert!(identity::prepare(&ctx, &c, &profile, &java).await.is_err());
    ctx.desc.sharing = false;
    identity::prepare(&ctx, &c, &profile, &java).await?;
    ctx.desc.sharing = true;
    c.major = 8;
    let hooks = identity::prepare(&ctx, &c, &profile, &java).await?;
    assert!(
        hooks
            .args
            .iter()
            .any(|v| v == "-Dlink.e4steam.launcherManagedLan=true")
    );
    c.major = 17;
    ctx.desc.game = "1.6.4".into();
    ctx.desc.loader = "legacyfabric".into();
    ctx.desc.sharing = false;
    jar(&ctx.shared.join("versions/1.6.4/1.6.4.jar"), &[])?;
    let hooks = identity::prepare(&ctx, &c, &profile, &java).await?;
    assert!(
        hooks
            .args
            .iter()
            .any(|v| v == "-Dminecraft.portable.legacy.enabled=true")
    );
    Ok(())
}

#[tokio::test]
async fn missing_target_or_source_forces_fresh_resolution_before_java() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s14-cache")?;
    let request = request(&root.0);
    let (ctx, c, mut profile) = fixture(&request)?;
    for field in ["targets", "preflightSources"] {
        let valid = state(&ctx, &c)?;
        prepare(&ctx, &c, &profile, valid.clone()).await?;
        let file = Path::new(text(&valid[field][0], "jarPath")?);
        fs::remove_file(file)?;
        // Deliberately no authlib: guarantees a cache miss stops before Java.
        let error = prepare(&ctx, &c, &profile, valid)
            .await
            .err()
            .context("accepted missing jar")?;
        assert!(format!("{error:#}").contains("отсутствует authlib"));
    }
    let valid = state(&ctx, &c)?;
    let auth = ctx.shared.join("authlib-fixture.jar");
    profile.classpath.push(auth.clone());
    let game = "com/mojang/authlib/GameProfile";
    let service = "com/mojang/authlib/yggdrasil/YggdrasilMinecraftSessionService";
    let modern = "com/mojang/authlib/services/MinecraftServicesSessionService";
    let discovery = "com/mojang/authlib/services/MinecraftServicesDiscoveryService";
    for incomplete in [
        vec![service],
        vec![game],
        vec![game, modern],
        vec![game, discovery],
    ] {
        jar(&auth, &incomplete)?;
        let mut bad = valid.clone();
        bad["targets"] = json!([]);
        let error = prepare(&ctx, &c, &profile, bad)
            .await
            .err()
            .context("accepted incomplete authlib")?;
        assert!(format!("{error:#}").contains("Неизвестная версия authlib"));
    }
    Ok(())
}
