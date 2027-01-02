use super::*;
use crate::{Descriptor, LaunchRequest};
use std::{future::ready, sync::atomic::Ordering};

fn request() -> LaunchRequest {
    LaunchRequest::new(".", "Packs/QA", "Personal/Instances/QA", "QA", "", 0, 2)
}
fn context<'a>(
    request: &'a LaunchRequest,
    loader: &str,
    game: &str,
    version: &str,
) -> Result<Preparation<'a>> {
    Ok(Preparation {
        request,
        http: lm_io::Http::new()?,
        progress: &|_| {},
        desc: Descriptor::parse(&json!({"schemaVersion":1,"minecraftVersion":game,
            "loader":{"type":loader,"version":version}}))?,
        launcher: PathBuf::new(),
        shared: PathBuf::new(),
        runtime: PathBuf::new(),
    })
}

#[test]
fn fabric_and_legacy_allow_only_their_own_meta_failures() -> Result<()> {
    let req = request();
    let legacy = context(&req, "legacyfabric", "1.6.4", "0.18.2")?;
    let fabric = context(&req, "fabric", "1.21.1", "0.19.5")?;
    let maven = context(&req, "fabric", "1.21.1", "0.19.4")?;
    let quilt = context(&req, "quilt", "26.3", "0.30.2")?;
    let other = context(&req, "legacyfabric", "1.6.4", "0.18.1")?;
    for code in 200..=599 {
        let err = anyhow::Error::new(HttpFailure::Status(code)).context("path/404/503");
        let transient = matches!(code, 408 | 429 | 500..=599);
        assert_eq!(
            meta_mirror(&fabric, 0, &err)?,
            transient.then_some(Mirror::Bundled(FABRIC_121))
        );
        assert_eq!(
            meta_mirror(&maven, 0, &err)?,
            transient.then_some(Mirror::Maven)
        );
        assert_eq!(meta_mirror(&quilt, 2, &err)?, None);
        assert_eq!(meta_mirror(&other, 2, &err)?, None);
        for attempt in 0..3 {
            let fallback = attempt == 2 && matches!(code, 500 | 502 | 503 | 504);
            assert_eq!(
                meta_mirror(&legacy, attempt, &err)?,
                fallback.then_some(Mirror::Bundled(LEGACY))
            );
        }
    }
    let transport = anyhow::Error::new(HttpFailure::Transport);
    assert_eq!(meta_mirror(&maven, 0, &transport)?, Some(Mirror::Maven));
    assert_eq!(meta_mirror(&legacy, 2, &transport)?, None);
    for ctx in [&legacy, &fabric, &maven] {
        let err = anyhow::anyhow!("size or digest mismatch at URL /500/502/503/504");
        assert_eq!(meta_mirror(ctx, 2, &err)?, None);
    }
    Ok(())
}

#[tokio::test]
async fn legacy_uses_only_the_final_meta_response_after_two_retries() -> Result<()> {
    let req = request();
    let ctx = context(&req, "legacyfabric", "1.6.4", "0.18.2")?;
    let run = async |statuses: [u16; 3]| {
        let mut sequence = statuses.into_iter();
        let value = knot_profile(&ctx, &Value::Null, || {
            let status = sequence.next().expect("more than three attempts");
            ready(Err(
                anyhow::Error::new(HttpFailure::Status(status)).context("archive/503")
            ))
        })
        .await;
        assert!(sequence.next().is_none());
        value
    };
    let (restored, denied) = tokio::join!(run([500, 502, 503]), run([503, 504, 404]));
    assert_eq!(restored?["inheritsFrom"], "1.6.4");
    assert_eq!(
        HttpFailure::classify(&denied.unwrap_err()),
        Some(HttpFailure::Status(404))
    );
    Ok(())
}

#[tokio::test]
async fn meta_snapshot_never_replaces_invalid_success_or_cancelled_request() -> Result<()> {
    let mut req = request();
    let ctx = context(&req, "fabric", "26.3", "0.20.1")?;
    let received = |data: &[u8]| ready(Ok(data.to_vec()));
    let bad = knot_profile(&ctx, &Value::Null, || received(b"{")).await;
    assert!(bad.unwrap_err().is::<serde_json::Error>());
    let wrong = knot_profile(&ctx, &Value::Null, || {
        received(br#"{"inheritsFrom":"other"}"#)
    })
    .await?;
    assert_eq!(wrong["inheritsFrom"], "other"); // prepare rejects mismatches before publishing
    let mirror = knot_profile(&ctx, &Value::Null, || {
        ready(Err(HttpFailure::Status(429).into()))
    })
    .await?;
    assert_eq!(mirror["id"], ctx.desc.profile_id());
    let interrupted = knot_profile(&ctx, &Value::Null, || {
        req.cancel.store(true, Ordering::Release);
        ready(Err(HttpFailure::Status(503).into()))
    })
    .await;
    assert!(interrupted.unwrap_err().to_string().contains("отменена"));
    req.cancel.store(false, Ordering::Release);
    req.offline = true;
    for (game, version, can_restore) in [
        ("26.3", "0.20.1", true),
        ("1.21.1", "0.19.5", true),
        ("26.3", "0.20.0", false),
    ] {
        let ctx = context(&req, "fabric", game, version)?;
        let result = knot_profile(&ctx, &Value::Null, || async { panic!("offline request") }).await;
        if can_restore {
            assert_eq!(result?["id"], ctx.desc.profile_id());
        } else {
            assert!(result.is_err());
        }
    }
    Ok(())
}

#[test]
fn unsigned_patched_client_is_required_and_declared_sha_is_binding() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = OwnedPath::directory(exe.parent().unwrap(), "loader-recipe")?;
    let req = request();
    let mut ctx = context(&req, "neoforge", "1.21.1", "21.1.1")?;
    ctx.shared = root.0.clone();
    let module = "net.neoforged:neoforge:21.1.1:client";
    let path = ctx
        .shared
        .join("libraries")
        .join(game::maven_path(module, None)?);
    let mut info = json!({"data":{"PATCHED":{"client":format!("[{module}]")}}});
    assert!(outputs(&ctx, &info).is_err());
    lm_io::write_atomic(&path, b"abc")?;
    assert_eq!(
        outputs(&ctx, &info)?.as_slice(),
        std::slice::from_ref(&path)
    );
    info["data"]["PATCHED_SHA"] = json!({"client":format!("'{}'",hash_file(&path,true)?)});
    assert_eq!(outputs(&ctx, &info)?.len(), 1);
    std::fs::write(path, b"bad")?;
    assert!(outputs(&ctx, &info).is_err());
    Ok(())
}
