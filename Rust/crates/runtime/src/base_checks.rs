//! Mojang reissued the 26.3 base while keeping the same client JAR.
//! Simulate two installations sharing paths but holding different receipts.
use super::*;
use crate::{LaunchRequest, game};
use sha1::{Digest, Sha1};

const VERSION: &str = "26.3";
const PROFILE: &str = "Shared/versions/26.3/26.3.json";
const CLIENT: &str = "Shared/versions/26.3/26.3.jar";
const INDEX: &str = "Shared/assets/indexes/34.json";
const RECEIPT: &str = ".portable-runtime.json";

fn pin(bytes: &[u8]) -> Value {
    json!({"sizeBytes":bytes.len(),"sha256":sha256(bytes)})
}

pub(crate) const INSTANCES: [&str; 3] =
    ["Проверка vanilla", "Проверка fabric", "Проверка neoforge"];

/// Called only by the ignored scratch harness. No prepare(), cleanup, JVM
/// or network requests. Read receipts before the actual offline recheck.
pub(crate) fn staged(mc: &Path, persisted: bool) -> Result<()> {
    let launcher = safe_join(mc, Path::new("Launcher"))?;
    for name in INSTANCES {
        let pack = safe_join(mc, &Path::new("Packs").join(name))?;
        let instance = safe_join(mc, &Path::new("Personal/Instances").join(name))?;
        let mut req = LaunchRequest::new(mc, &pack, instance, "ExamplePlayer", "unused", 0, 4);
        req.offline = true;
        let ctx = Preparation {
            request: &req,
            http: lm_io::Http::new()?,
            progress: &|_| {},
            desc: Descriptor::read(&pack)?,
            launcher: launcher.clone(),
            runtime: safe_join(&launcher, &Path::new("PackRuntimes").join(name))?,
            shared: safe_join(&launcher, Path::new("Shared"))?,
        };
        ensure!(ctx.desc.game == VERSION && name == format!("Проверка {}", ctx.desc.loader));
        let original = json_file(&ctx.runtime.join(RECEIPT), 32 << 20)?;
        let resolved = read(&ctx, &sources(&pack)?.1)?;
        ensure!(resolved["schemaVersion"] == 6 && resolved["profileId"] == ctx.desc.profile_id());
        let profile = ctx.launcher.join(PROFILE);
        let data = cached_profile(&ctx, &profile, &resolved)?;
        ensure!(
            data["id"] == VERSION
                && verified(&ctx, &resolved["files"], CLIENT)
                && verified(&ctx, &resolved["files"], INDEX)
        );
        if persisted {
            ensure!(original["files"][PROFILE] == resolved["files"][PROFILE]);
            ensure!(
                verified(&ctx, &original["files"], PROFILE)
                    && verified(&ctx, &original["files"], INDEX)
            );
        }
        eprintln!(
            "{name} base {} -> {}, index {}",
            text(&original["files"][PROFILE], "sha256")?,
            text(&resolved["files"][PROFILE], "sha256")?,
            text(&resolved["files"][INDEX], "sha256")?
        );
    }
    Ok(())
}

fn setup(loader: &str, run: impl FnOnce(&Preparation<'_>, &Path) -> Result<()>) -> Result<()> {
    let exe = std::env::current_exe()?;
    let scratch = OwnedPath::directory(exe.parent().unwrap(), "base-change")?;
    let root = &scratch.0;
    let mut request = LaunchRequest::new(
        root,
        root.join("Packs/Target"),
        root.join("Personal/Instances/Target"),
        "ExamplePlayer",
        "unused",
        0,
        4,
    );
    request.offline = true;
    let d = Descriptor::parse(&json!({"schemaVersion":1,"minecraftVersion":VERSION,
        "loader":{"type":loader,"version":if loader == "fabric" {"0.20.1"} else {"26.3.0.99"}}}))?;
    let launcher = root.join("Launcher");
    let ctx = Preparation {
        request: &request,
        http: lm_io::Http::new()?,
        progress: &|_| {},
        desc: d,
        shared: launcher.join("Shared"),
        runtime: launcher.join("PackRuntimes/Target"),
        launcher,
    };
    let owner = root.join("Packs/Vanilla");
    write_json(
        &owner.join("portable-pack.json"),
        &json!({
            "schemaVersion":1, "minecraftVersion":VERSION,"loader":{"type":"vanilla"}
        }),
    )?;
    let source = Descriptor::read(&owner)?;
    let client = b"Test client JAR";
    let fresh = serde_json::to_vec(&json!({
        "id":VERSION, "assetIndex":{"id":"34"},
        "downloads":{"client":{
            "url":"https://piston-data.mojang.com/test/client.jar",
            "size":client.len(), "sha1":format!("{:x}",Sha1::digest(client))
        }}
    }))?;
    let id = ctx.desc.profile_id();
    let child_path = format!("Shared/versions/{id}/{id}.json");
    let child = serde_json::to_vec(&json!({"id":id,"inheritsFrom":VERSION}))?;
    for (path, bytes) in [
        (PROFILE, fresh.as_slice()),
        (CLIENT, client.as_slice()),
        (INDEX, b"new index"),
        (&child_path, &child),
    ] {
        lm_io::write_atomic(&ctx.launcher.join(path), bytes)?;
    }
    let donor = ctx.launcher.join("Runtimes/Vanilla").join(RECEIPT);
    write_json(
        &donor,
        &json!({
            "schemaVersion":6,"descriptorHash":source.hash,"profileId":VERSION,
            "files":{(PROFILE):pin(&fresh),(CLIENT):pin(client),(INDEX):pin(b"new index"),
                     "Shared/libraries/foreign.jar":pin(b"foreign")}
        }),
    )?;
    write_json(
        &ctx.runtime.join(RECEIPT),
        &json!({
            "schemaVersion":6,"descriptorHash":ctx.desc.hash,"profileId":id,
            "javaRuntimeId":"old","files":{(PROFILE):pin(b"old metadata"),(CLIENT):pin(client),
                (INDEX):pin(b"old index"),(child_path):pin(&child)}
        }),
    )?;
    run(&ctx, &donor)
}

#[test]
fn verified_base_changes_without_changing_loader_identity() -> Result<()> {
    for loader in ["fabric", "neoforge"] {
        setup(loader, |ctx, _| {
            let before = fs::read(ctx.runtime.join(RECEIPT))?;
            let state = read(ctx, "")?;
            assert_eq!(state["schemaVersion"], 6);
            assert_eq!(state["profileId"], ctx.desc.profile_id());
            assert_eq!(state["descriptorHash"], ctx.desc.hash);
            assert!(state["javaRuntimeId"].is_null());
            assert_eq!(state["files"][INDEX], pin(b"new index"));
            assert!(state["files"]["Shared/libraries/foreign.jar"].is_null());
            let path = ctx.launcher.join(PROFILE);
            assert_eq!(cached_profile(ctx, &path, &state)?["id"], VERSION);
            assert_eq!(fs::read(ctx.runtime.join(RECEIPT))?, before);
            assert!(read(ctx, "different source")?.is_null());
            fs::write(&path, b"changed")?;
            assert!(cached_profile(ctx, &path, &state).is_err());
            assert!(read(ctx, "")?.is_null());
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn shared_client_never_authorizes_a_child_or_an_unrelated_jar() -> Result<()> {
    setup("fabric", |ctx, _| {
        let path = ctx.runtime.join(RECEIPT);
        let original = json_file(&path, 1 << 20)?;
        let mut changed = original.clone();
        changed["files"][CLIENT] = pin(b"Different client");
        write_json(&path, &changed)?;
        assert!(read(ctx, "")?["profileId"].is_null());
        write_json(&path, &original)?;
        let child = game::profile_path(&ctx.shared, &ctx.desc.profile_id())?;
        fs::write(&child, b"modified")?;
        let unlinked = read(ctx, "")?;
        assert!(unlinked["schemaVersion"].is_null() && unlinked["profileId"].is_null());
        fs::remove_file(&path)?;
        assert!(read(ctx, "")?["files"][PROFILE].is_object());
        fs::write(ctx.launcher.join(CLIENT), b"Untrusted bytes")?;
        assert!(read(ctx, "")?.is_null());
        Ok(())
    })
}

#[test]
fn only_an_exact_installed_receipt_can_attest_the_shared_base() -> Result<()> {
    setup("neoforge", |ctx, donor| {
        let original = json_file(donor, 1 << 20)?;
        for (key, value) in [
            ("schemaVersion", json!(1)),
            ("descriptorHash", json!("wrong")),
            ("profileId", json!("26.4")),
            ("librarySourceKey", json!("other")),
        ] {
            let mut row = original.clone();
            row[key] = value;
            write_json(donor, &row)?;
            assert!(read(ctx, "")?.is_null(), "{key}");
        }
        for path in [PROFILE, CLIENT] {
            let mut row = original.clone();
            row["files"][path]["sizeBytes"] = json!(1);
            write_json(donor, &row)?;
            assert!(read(ctx, "")?.is_null(), "size of {path}");
        }
        // Even a matching local file pin cannot substitute another MC
        // release, a non-Mojang client, or a different client SHA-1.
        let path = ctx.launcher.join(PROFILE);
        let bytes = fs::read(&path)?;
        for (key, value) in [
            ("/id", json!("26.4")),
            (
                "/downloads/client/url",
                json!("https://example.org/client.jar"),
            ),
            ("/downloads/client/sha1", json!("0".repeat(40))),
        ] {
            let mut profile: Value = serde_json::from_slice(&bytes)?;
            *profile.pointer_mut(key).unwrap() = value;
            let altered = serde_json::to_vec(&profile)?;
            fs::write(&path, &altered)?;
            let mut row = original.clone();
            row["files"][PROFILE] = pin(&altered);
            write_json(donor, &row)?;
            assert!(read(ctx, "")?.is_null(), "{key}");
        }
        fs::write(&path, bytes)?;
        write_json(donor, &original)?;
        fs::write(ctx.launcher.join(INDEX), b"old index")?;
        assert!(read(ctx, "")?["files"][INDEX].is_null());
        fs::remove_file(donor)?;
        assert!(read(ctx, "")?.is_null());
        Ok(())
    })
}
