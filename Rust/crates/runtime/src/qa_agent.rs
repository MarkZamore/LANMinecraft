//! Legacy clients have no QuickPlay. A test-only agent drives official client
//! methods in an isolated local world and exits before Rust inspects its files.
use super::*;
use qa_world::Level;

pub(super) fn enabled() -> bool {
    std::env::var("LM_RUNTIME_QA_AGENT").is_ok_and(|v| !v.is_empty())
}

fn check_events(evidence: &Path, version: &str, name: &str, prior: &Option<Level>) -> Result<()> {
    let path = safe_join(evidence, Path::new("world-qa.jsonl"))?;
    let events = String::from_utf8(read(&path, 64 << 10)?)?;
    let mut index = 0;
    let entry = if prior.is_some() {
        "world_reopened"
    } else {
        "world_created"
    };
    let expected = ["started", "title", entry, "world_saved", "complete"];
    for line in events.lines() {
        let event: Value = serde_json::from_str(line)?;
        let kind = text(&event, "kind")?;
        ensure!(
            event["world"] == name && event["minecraft"] == version,
            "Different QA event"
        );
        ensure!(kind != "failure", "QA agent failed: {event}");
        ensure!(
            expected.get(index) == Some(&kind),
            "Unexpected QA event: {event}"
        );
        if let Some(level) = prior
            && kind == entry
        {
            ensure!(event["verifiedInputLevelDatSha256"] == level.sha256);
        }
        if kind == "world_saved" {
            verify_hex(text(&event, "levelDatSha256")?, 64)?;
            ensure!(event["levelDatBytes"].as_u64().is_some_and(|n| n > 0));
        }
        index += 1;
    }
    ensure!(index == expected.len(), "Incomplete agent event sequence");
    Ok(())
}

pub(super) async fn play(
    mc: &Path,
    instance: &Path,
    request: impl Fn() -> LaunchRequest,
) -> Result<()> {
    let agent = std::env::var("LM_RUNTIME_QA_AGENT")?;
    let (version, _) = crate::descriptor_summary(&request().pack)?;
    let (id, name) = match (agent.as_str(), version.as_str()) {
        ("forge118", "1.18.2") => ("minecraft-12", "LanMcWorldQa118"),
        ("forge118", "1.19.2") => ("minecraft-18", "LanMcWorldQa119"),
        ("forge165", "1.16.5") => ("minecraft-14", "LanMcWorldQa165"),
        ("forge112", "1.12.2") => ("minecraft-24", "LanMcWorldQa112"),
        ("btw", "1.6.4") => ("minecraft-8", "LanMcWorldQa164"),
        _ => bail!("Mismatched QA agent"),
    };
    ensure!(std::env::var("LM_RUNTIME_MATRIX").as_deref() == Ok(id));
    let run = mc.ancestors().nth(3).context("Expected QA installation")?;
    ensure!(mc == safe_join(run, Path::new("runtime/Игра QA/Minecraft"))?);
    let tools = safe_join(run, &Path::new("runtime/qa-agents").join(&agent))?;
    let jar = safe_join(&tools, Path::new(&format!("{agent}.jar")))?;
    eprintln!("Test agent {agent} {}", hash_file(&jar, false)?);
    let saves = safe_join(mc, &Path::new("Worlds").join(instance.file_name().unwrap()))?;
    ensure!(fs::canonicalize(&saves)? == fs::canonicalize(instance.join("saves"))?);
    let world = safe_join(&saves, Path::new(name))?;
    ensure!(!world.try_exists()?, "QA world already exists");
    // Do not precreate a directory. The game must create it with the exact requested name.
    let world = OwnedPath(world);
    let mut prior: Option<Level> = None;
    for pass in 1..=2 {
        let stage = if pass == 1 { "first" } else { "reopen" };
        let evidence = safe_join(&tools, Path::new(&format!("{version}-{stage}")))?;
        fs::create_dir(&evidence)?;
        let evidence = OwnedPath(evidence);
        let mut req = request();
        req.offline = true;
        req.extra_jvm.push(format!("-javaagent:{}", jar.display()));
        if agent == "btw" {
            req.extra_jvm.push("-Dbtw.qa.hiddenWindow=true".into());
        }
        for (key, value) in [
            ("run", run.display().to_string()),
            ("game", instance.display().to_string()),
            ("evidence", evidence.0.display().to_string()),
            ("minecraftVersion", version.clone()),
            ("worldSuffix", String::new()),
            (
                "reopenLevelSha256",
                prior.as_ref().map(|v| v.sha256.clone()).unwrap_or_default(),
            ),
        ] {
            req.extra_jvm
                .push(format!("-Dlanminecraft.worldqa.{key}={value}"));
        }
        let before = Instant::now();
        let prepared = prepare(req, |_| {}).await?;
        eprintln!("Repeat prepare {:?}", before.elapsed());
        if let Some(level) = &prior {
            ensure!(&Level::read(&world.0, name)? == level);
        }
        let started = Instant::now();
        let exit = super::launch(prepared, mc, None).await;
        let events = check_events(&evidence.0, &version, name, &prior);
        if let Err(ref error) = events {
            eprintln!("{error:#}");
        }
        exit?;
        events?;
        let after = Level::read(&world.0, name)?;
        ensure!(qa_world::has_chunks(&world.0)? && after.ticks > 0);
        if let Some(level) = &prior {
            ensure!(after.sha256 != level.sha256 && after.ticks > level.ticks);
        }
        after.report(&agent, pass, name, started);
        prior = Some(after);
    }
    Ok(())
}
