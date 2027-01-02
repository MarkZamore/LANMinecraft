use super::*;
use crate::{Descriptor, LaunchRequest};

fn alter_without_touching_size_or_time(path: &Path) -> Result<()> {
    let before = fs::metadata(path)?;
    let changed = fs::File::options().write(true).open(path)?;
    std::io::Write::write_all(&mut &changed, b"X")?;
    changed.set_modified(before.modified()?)?;
    drop(changed);
    let after = fs::metadata(path)?;
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified()?, before.modified()?);
    Ok(())
}

#[tokio::test]
async fn same_size_and_mtime_cannot_authorize_an_asset_or_derived_copy() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = OwnedPath::directory(exe.parent().unwrap(), "asset-check")?;
    let mut request = LaunchRequest::new(
        &root.0,
        root.0.join("Packs/Test"),
        root.0.join("Personal/Instances/Test"),
        "QA",
        "",
        0,
        2,
    );
    request.offline = true;
    let launcher = root.0.join("Launcher");
    let ctx = Preparation {
        request: &request,
        http: lm_io::Http::new()?,
        progress: &|_| {},
        desc: Descriptor::parse(
            &json!({"schemaVersion":1,"minecraftVersion":"1.6.4","loader":{"type":"vanilla"}}),
        )?,
        shared: launcher.join("Shared"),
        runtime: launcher.join("PackRuntimes/Test"),
        launcher,
    };
    let content = b"asset";
    let hash = format!("{:x}", Sha1::digest(content));
    let object = ctx
        .shared
        .join(format!("assets/objects/{}/{hash}", &hash[..2]));
    let index = ctx.shared.join("assets/indexes/test.json");
    write_atomic(&object, content)?;
    write_json(
        &index,
        &json!({"virtual":true,"map_to_resources":true,
        "objects":{"sound/test.ogg":{"hash":hash,"size":content.len()}}}),
    )?;
    // 558 receipts may pin a derived index, but never authorize its objects.
    let old = json!({"schemaVersion":6, "files":{
        (store_path(&ctx,&index)?):{"sha256":hash_file(&index,false)?},
        (store_path(&ctx,&object)?):{"sha256":sha256(content),"sizeBytes":content.len()},
    }});
    let base = json!({"assetIndex":{"id":"test"}});
    let mut files = BTreeSet::new();
    assert!(assets(&ctx, &base, &mut files, &old, "Minecraft").await?);
    let virtual_copy = ctx.shared.join("assets/virtual/test/sound/test.ogg");
    let resource_copy = ctx.shared.join("resources/sound/test.ogg");
    for p in [&virtual_copy, &resource_copy] {
        assert_eq!(fs::read(p)?, content);
        alter_without_touching_size_or_time(p)?;
    }
    assert!(assets(&ctx, &base, &mut files, &old, "Minecraft").await?);
    alter_without_touching_size_or_time(&object)?;
    assert!(
        assets(&ctx, &base, &mut files, &old, "Minecraft")
            .await
            .is_err()
    );
    for p in [&virtual_copy, &resource_copy] {
        assert_eq!(fs::read(p)?, content);
    }
    write_atomic(&object, content)?;
    assert!(assets(&ctx, &base, &mut files, &old, "Minecraft").await?);
    for name in [
        "../escape",
        "sound/../../exit",
        "C:/outside",
        "sub\\unsafe",
        "/absolute",
    ] {
        write_json(
            &index,
            &json!({"virtual":true,"objects":{(name):{"hash":hash,"size":content.len()}}}),
        )?;
        let old = json!({"files":{(store_path(&ctx,&index)?):{"sha256":hash_file(&index,false)?}}});
        assert!(
            assets(&ctx, &base, &mut files, &old, "Minecraft")
                .await
                .is_err(),
            "{name}"
        );
    }
    write_json(
        &index,
        &json!({"objects":{"modern.ogg":{"hash":hash,"size":content.len()}}}),
    )?;
    let old = json!({"files":{(store_path(&ctx,&index)?):{"sha256":hash_file(&index,false)?}}});
    assert!(!assets(&ctx, &base, &mut files, &old, "Minecraft").await?);
    assert!(!ctx.shared.join("assets/virtual/test/modern.ogg").exists());
    assert!(!ctx.shared.join("resources/modern.ogg").exists());
    Ok(())
}
