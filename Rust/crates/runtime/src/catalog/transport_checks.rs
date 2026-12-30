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
