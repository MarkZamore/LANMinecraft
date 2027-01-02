//! S12. Only synthetic files inside the test executable's owned sandbox.
use super::{
    adapter_checks::{fixture, request},
    *,
};

const CURRENT: &str = "e4steam-current.jar";
const PREVIOUS: &str = "e4steam-old.jar";

fn pin(name: &str) -> Value {
    json!({"fileName":name, "sizeBytes":3, "sha256":sha256(b"OLD"),
        "downloadUrl":format!("https://github.com/Kamilhik/e4steam/releases/download/v0/{name}")})
}
fn steam() -> Value {
    json!({"profile":"fixture", "builds":[{
        "fileName": CURRENT, "sizeBytes":3, "sha256":sha256(b"NEW"), "version":"0.3.4",
        "authorVersion":"0.3.4", "deliveryTag":"v1", "cacheFileId":42, "profile":"fixture",
        "loaders":["Forge"],
        "downloadUrl":format!("https://github.com/MarkZamore/e4steam/releases/download/v1/{CURRENT}")}],
        "history":[pin(PREVIOUS),pin(CURRENT)]})
}
fn paths(ctx: &Preparation<'_>) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let mods = ctx.request.instance.join("mods");
    (
        mods.join(CURRENT),
        mods.join(PREVIOUS),
        ctx.launcher
            .join("ManagedComponents/e4steam/42")
            .join(CURRENT),
        ctx.request.minecraft.join("Personal/PackConflicts/Demo"),
    )
}

#[tokio::test]
async fn keep_previous_until_published_then_recover_missing_cache() -> Result<()> {
    use std::sync::atomic::Ordering;
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s12-upgrade")?;
    let req = request(&root.0);
    let (ctx, _, _) = fixture(&req)?;
    let (current, previous, cache, conflicts) = paths(&ctx);
    write_atomic(&previous, b"OLD")?;
    write_atomic(&current, b"OLD")?;
    write_atomic(&cache, b"BAD")?;
    assert!(install_transport(&ctx, &steam(), false).await.is_err());
    assert_eq!(fs::read(&previous)?, b"OLD");
    assert_eq!(fs::read(&current)?, b"OLD");
    write_atomic(&cache, b"NEW")?;
    req.cancel.store(true, Ordering::Release);
    assert!(install_transport(&ctx, &steam(), false).await.is_err());
    assert_eq!(fs::read(&previous)?, b"OLD");
    assert_eq!(fs::read(&current)?, b"OLD");
    req.cancel.store(false, Ordering::Release);
    let fingerprint = install_transport(&ctx, &steam(), false).await?;
    assert!(!previous.try_exists()?);
    assert_eq!(fs::read(&current)?, b"NEW");
    assert!(!conflicts.try_exists()?);
    fs::remove_file(&cache)?;
    assert_eq!(install_transport(&ctx, &steam(), false).await?, fingerprint);
    assert_eq!(fs::read(&cache)?, b"NEW");
    Ok(())
}

#[tokio::test]
async fn reject_wrong_hash_origin_other_profile_and_e4mc_without_deleting() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s12-conflict")?;
    let req = request(&root.0);
    let (ctx, _, _) = fixture(&req)?;
    let (current, previous, cache, _) = paths(&ctx);
    write_atomic(&cache, b"NEW")?;
    write_atomic(&previous, b"OWN")?;
    assert!(install_transport(&ctx, &steam(), false).await.is_err());
    assert_eq!(fs::read(&previous)?, b"OWN");
    write_atomic(&previous, b"OLD")?;
    for (key, value) in [
        (
            "downloadUrl",
            json!("https://github.com/Other/e4steam/releases/download/v0/e4steam-old.jar"),
        ),
        ("cacheFileId", json!(0)),
        ("sizeBytes", json!(2)),
        ("sizeBytes", Value::Null),
        ("sha256", json!(sha256(b"OWN"))),
    ] {
        let mut catalog = steam();
        catalog["history"][0][key] = value;
        assert!(install_transport(&ctx, &catalog, false).await.is_err());
        assert_eq!(fs::read(&previous)?, b"OLD");
    }
    let mut catalog = steam();
    catalog["java8Builds"] = catalog["history"].take();
    catalog.as_object_mut().unwrap().remove("history");
    assert!(install_transport(&ctx, &catalog, false).await.is_err());
    let other = previous.with_file_name("E4MC.jar");
    write_atomic(&other, b"OWN")?;
    assert!(install_transport(&ctx, &steam(), false).await.is_err());
    assert_eq!(fs::read(&other)?, b"OWN");
    assert_eq!(fs::read(&previous)?, b"OLD");
    assert!(!current.try_exists()?);
    Ok(())
}

#[tokio::test]
async fn preserve_reserved_name_once_and_never_modify_original() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s12-backup")?;
    let req = request(&root.0);
    let (ctx, _, _) = fixture(&req)?;
    let (current, _, cache, conflicts) = paths(&ctx);
    let original = req.pack.join("mods").join(CURRENT);
    write_atomic(&cache, b"NEW")?;
    write_atomic(&original, b"PACK")?;
    fs::create_dir_all(current.parent().unwrap())?;
    fs::hard_link(&original, &current)?;
    install_transport(&ctx, &steam(), false).await?;
    assert_eq!(fs::read(&original)?, b"PACK");
    assert_eq!(fs::read(&current)?, b"NEW");
    assert!(!conflicts.try_exists()?);
    for _ in 0..2 {
        write_atomic(&current, b"OWN")?;
        install_transport(&ctx, &steam(), false).await?;
        assert_eq!(fs::read(&current)?, b"NEW");
        assert_eq!(fs::read(&original)?, b"PACK");
        let mut entries = fs::read_dir(&conflicts)?;
        let entry = entries.next().unwrap()?;
        assert!(entries.next().is_none());
        let stamp = entry.file_name().into_string().unwrap();
        assert_eq!(stamp.len(), 23);
        assert!(
            stamp
                .bytes()
                .enumerate()
                .all(|(i, b)| if matches!(i, 8 | 15) {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                })
        );
        assert_eq!(
            fs::read(entry.path().join("mods-local").join(CURRENT))?,
            b"OWN"
        );
    }
    Ok(())
}

#[tokio::test]
async fn reject_foreign_links_and_bad_backup_location_without_replacement() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "s12-links")?;
    let req = request(&root.0);
    let (ctx, _, _) = fixture(&req)?;
    let (current, previous, cache, conflicts) = paths(&ctx);
    let link = root.0.join("user.jar");
    write_atomic(&cache, b"NEW")?;
    write_atomic(&link, b"OLD")?;
    fs::create_dir_all(current.parent().unwrap())?;
    for dest in [&previous, &current] {
        fs::hard_link(&link, dest)?;
        assert!(install_transport(&ctx, &steam(), false).await.is_err());
        assert_eq!(fs::read(dest)?, b"OLD");
        assert_eq!(fs::read(&link)?, b"OLD");
        fs::remove_file(dest)?;
    }
    write_atomic(&current, b"OWN")?;
    write_atomic(&conflicts, b"blocked")?;
    assert!(install_transport(&ctx, &steam(), false).await.is_err());
    assert_eq!(fs::read(&current)?, b"OWN");
    assert_eq!(fs::read(&conflicts)?, b"blocked");
    Ok(())
}

#[tokio::test]
async fn refuse_redirected_transport_cache_and_instance_before_any_writes() -> Result<()> {
    for instance in [false, true] {
        let root = OwnedPath::directory(
            std::env::current_exe()?.parent().unwrap(),
            "transport-junction",
        )?;
        let req = request(&root.0.join("Minecraft"));
        let (ctx, _, _) = fixture(&req)?;
        let (current, _, cache, _) = paths(&ctx);
        let redirected = root.0.join("external");
        let (link, relative, seed) = if instance {
            (req.minecraft.join("Personal/Instances"), "Demo/mods", cache)
        } else {
            (
                ctx.launcher.join("ManagedComponents"),
                "e4steam/42",
                current,
            )
        };
        write_atomic(&seed, b"NEW")?;
        let outside = redirected.join(relative);
        write_atomic(&outside.join(CURRENT), b"PERSONAL")?;
        write_atomic(&outside.join(PREVIOUS), b"OLD")?;
        fs::create_dir_all(link.parent().unwrap())?;
        junction::create(&redirected, &link)?;
        let outcome = install_transport(&ctx, &steam(), false).await;
        junction::delete(&link)?;
        assert!(outcome.is_err());
        assert_eq!(fs::read(outside.join(CURRENT))?, b"PERSONAL");
        assert_eq!(fs::read(outside.join(PREVIOUS))?, b"OLD");
        assert_eq!(fs::read(seed)?, b"NEW");
    }
    Ok(())
}

#[tokio::test]
async fn bad_current_pin_never_retires_a_working_transport() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "transport-pins")?;
    let req = request(&root.0);
    let (ctx, _, _) = fixture(&req)?;
    let (current, previous, cache, _) = paths(&ctx);
    write_atomic(&previous, b"OLD")?;
    write_atomic(&cache, b"NEW")?;
    let valid = steam();
    let url = valid["builds"][0]["downloadUrl"].as_str().unwrap();
    for (key, value) in [
        ("fileName", json!("../e4steam-current.jar")),
        ("sha256", json!("g".repeat(64))),
        ("sha256", json!(sha256(b"BAD"))),
        (
            "downloadUrl",
            json!(url.replace("github.com", "example.invalid")),
        ),
        ("downloadUrl", json!(url.replace("https:", "http:"))),
        ("downloadUrl", json!(url.replace("MarkZamore", "Kamilhik"))),
        ("downloadUrl", json!(url.replace("/v1/", "/v1/../"))),
        ("downloadUrl", json!(url.replace(CURRENT, PREVIOUS))),
        ("downloadUrl", json!(format!("{url}?version=1"))),
        ("deliveryTag", json!("different")),
        ("sizeBytes", json!(0)),
        ("cacheFileId", json!(0)),
        ("profile", json!("other")),
        ("authorVersion", json!("0.3.3")),
    ] {
        let mut candidate = valid.clone();
        candidate["builds"][0][key] = value;
        assert!(
            install_transport(&ctx, &candidate, false).await.is_err(),
            "{key}"
        );
        assert_eq!(fs::read(&previous)?, b"OLD");
        assert_eq!(fs::read(&cache)?, b"NEW");
        assert!(!current.try_exists()?);
    }
    install_transport(&ctx, &valid, false).await?;
    assert_eq!(fs::read(&current)?, b"NEW");
    assert!(!previous.try_exists()?);
    Ok(())
}

#[tokio::test]
async fn offline_catalog_requires_intact_snapshot_and_reviewed_capabilities() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "steam-index")?;
    let mc = &root.0;
    let cache = mc.join("Launcher/Components/catalog.json");
    assert!(cached_steam_catalog(mc, 559).is_none());
    let doc = json!({
        "schemaVersion":1,"componentApiVersion":1,"minimumLauncherRelease":559,
        "sourceCommit":"e".repeat(40),"revision":"fixture",
        "artifacts":[{"id":"core","fileName":"core.jar","sizeBytes":3,
          "sha256":sha256(b"NEW"),"url":"https://github.com/MarkZamore/LANMinecraft-Components/releases/download/fixture/core.jar"}],
        "componentRules":[{"runtimeKind":"java","componentIds":["core"]}],
        "javaCatalog":{"schemaVersion":1,"rules":[],"defaultMajorVersion":17,"releases":[{"majorVersion":17,"runtimeId":"jre-17"}]},
        "steamCatalog":{"schemaVersion":2,"publisher":"MarkZamore","componentId":"e4steam","profile":"fixture","builds":steam()["builds"],
        "capabilities":["native-lan-settings-ui-hidden-or-absent","modern-configured-online-mode-at-native-publish","author-steam-authentication-retained"]}
    });
    let envelope = |catalog: &Value| {
        let raw = catalog.to_string();
        json!({"schemaVersion":1,"catalogJson":raw,"catalogSha256":sha256(raw.as_bytes())})
    };
    let good = envelope(&doc);
    for field in ["schemaVersion", "catalogJson", "catalogSha256"] {
        let mut entry = good.clone();
        entry[field] = json!("invalid");
        write_json(&cache, &entry)?;
        let before = fs::read(&cache)?;
        assert!(cached_steam_catalog(mc, 559).is_none());
        assert_eq!(fs::read(&cache)?, before);
    }
    write_json(&cache, &good)?;
    let before = fs::read(&cache)?;
    assert_eq!(verified_cache(mc, 559), Some(doc.clone()));
    assert!(verified_cache(mc, 558).is_none());
    let req = request(mc);
    let (mut ctx, _, _) = fixture(&req)?;
    ctx.desc.sharing = false;
    let selection = ctx.launcher.join("Components/packs/Demo/selection.json");
    let (_, _, pin, _) = paths(&ctx);
    write_atomic(&pin, b"NEW")?;
    write_atomic(
        &ctx.launcher
            .join("Components/objects")
            .join(sha256(b"NEW"))
            .join("core.jar"),
        b"NEW",
    )?;
    let mut failure = None;
    assert!(
        prepare_remote(&ctx, "{", &cache, &selection, &mut failure)
            .await?
            .is_none()
    );
    assert_eq!(fs::read(&cache)?, before);
    for field in [
        "/componentApiVersion",
        "/steamCatalog/publisher",
        "/steamCatalog/componentId",
        "/steamCatalog/schemaVersion",
        "/steamCatalog/capabilities/0",
        "/steamCatalog/capabilities/1",
        "/steamCatalog/capabilities/2",
    ] {
        let mut invalid = doc.clone();
        *invalid.pointer_mut(field).unwrap() = json!("invalid");
        assert!(
            prepare_remote(&ctx, &invalid.to_string(), &cache, &selection, &mut failure)
                .await?
                .is_none(),
            "{field}"
        );
        assert_eq!(fs::read(&cache)?, before);
    }
    assert!(failure.is_none());
    let mut candidate = doc.clone();
    candidate["revision"] = json!("updated");
    candidate["steamCatalog"]["history"] = json!([null]);
    assert!(
        prepare_remote(
            &ctx,
            &candidate.to_string(),
            &cache,
            &selection,
            &mut failure
        )
        .await?
        .is_none()
    );
    assert!(failure.take().is_some());
    assert_eq!(fs::read(&cache)?, before);
    candidate["steamCatalog"]["history"] = json!([]);
    let next = prepare_remote(
        &ctx,
        &candidate.to_string(),
        &cache,
        &selection,
        &mut failure,
    )
    .await?
    .context("valid candidate not accepted")?;
    assert_eq!(next.revision, "updated");
    assert_eq!(next.transport_version.as_deref(), Some("0.3.4"));
    assert_eq!(verified_cache(mc, 559), Some(candidate));
    assert!(!selection.try_exists()?);
    Ok(())
}

#[test]
fn notice_session_rejects_redirected_ancestor_before_font_or_ipc_writes() -> Result<()> {
    let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "notice-ipc")?;
    let external = root.0.join("external");
    let launcher = root.0.join("Launcher");
    let link = launcher.join("NoticeOverlay");
    let session = Path::new("Sessions").join("a".repeat(32));
    fs::create_dir_all(external.join(&session))?;
    fs::create_dir_all(launcher)?;
    junction::create(&external, &link)?;
    let outcome = lm_steam::notices::prepare(&link.join(&session));
    junction::delete(&link)?;
    assert!(outcome.is_err());
    assert!(fs::read_dir(external.join(&session))?.next().is_none());
    let dir = link.join(session);
    fs::create_dir_all(&dir)?;
    lm_steam::notices::prepare(&dir)?;
    assert!(dir.join("Roboto-Regular.ttf").is_file());
    assert!(dir.join("notices.properties").is_file());
    Ok(())
}
