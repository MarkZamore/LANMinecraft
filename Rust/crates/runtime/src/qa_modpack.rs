//! Test only published files from pinned receipts. Never copy a user's
//! saved settings, saves, custom JARs or skin files.
use super::*;
use std::sync::atomic::AtomicBool;

pub(super) fn enabled() -> bool {
    qa_matrix::enabled() || std::env::var("LM_RUNTIME_PACK").is_ok_and(|id| !id.is_empty())
}

pub(super) fn verify_placeholder(file: &Path, pack: &Path) -> Result<()> {
    let receipt = json_file(
        &safe_join(pack, Path::new(".portable-pack-sync.json"))?,
        16 << 20,
    )?;
    let pin = &receipt["files"]["mods/.gitkeep"];
    ensure!(
        file.file_name().and_then(|n| n.to_str()) == Some(".gitkeep")
            && file.is_file()
            && pin["sizeBytes"] == 0
            && pin["sha256"] == sha256(&[])
            && matches(file, Some(0), Some(text(pin, "sha256")?)),
        "Unverified file in the test instance"
    );
    Ok(())
}

#[test]
fn only_an_empty_pinned_placeholder_is_accepted() -> Result<()> {
    let exe = std::env::current_exe()?;
    let pack = OwnedPath::directory(exe.parent().unwrap(), "placeholder")?;
    let file = pack.0.join("mods/.gitkeep");
    let receipt = pack.0.join(".portable-pack-sync.json");
    lm_io::write_atomic(&file, b"")?;
    write_json(&receipt, &serde_json::json!({"files":{}}))?;
    ensure!(verify_placeholder(&file, &pack.0).is_err());
    write_json(
        &receipt,
        &serde_json::json!({
            "files":{"mods/.gitkeep":{"sizeBytes":0,"sha256":sha256(&[])}}
        }),
    )?;
    verify_placeholder(&file, &pack.0)?;
    fs::write(&file, b"untrusted")?;
    ensure!(verify_placeholder(&file, &pack.0).is_err());
    Ok(())
}

// Old Forge also scans mods/<minecraft-version>. Permit only the pinned
// package JARs there and fail closed if a transport is nested.
pub(super) fn verify_version_mods(dir: &Path, pack: &Path) -> Result<()> {
    let (game, _) = crate::descriptor_summary(pack)?;
    ensure!(dir.file_name().and_then(|v| v.to_str()) == Some(game.as_str()));
    let receipt = json_file(
        &safe_join(pack, Path::new(".portable-pack-sync.json"))?,
        16 << 20,
    )?;
    for entry in fs::read_dir(dir)? {
        let item = entry?;
        let name = item.file_name();
        let name = name.to_str().context("Non-Unicode versioned mod")?;
        let lower = name.to_ascii_lowercase();
        ensure!(
            item.file_type()?.is_file()
                && lower.ends_with(".jar")
                && !lower.starts_with("e4steam-")
        );
        let pin = &receipt["files"][format!("mods/{game}/{name}")];
        let file = safe_join(dir, Path::new(name))?;
        let size = pin["sizeBytes"]
            .as_u64()
            .context("Unpinned versioned mod")?;
        ensure!(matches(&file, Some(size), Some(text(pin, "sha256")?)));
    }
    Ok(())
}

#[test]
fn versioned_fixture_accepts_only_verified_pack_files() -> Result<()> {
    let exe = std::env::current_exe()?;
    let pack = OwnedPath::directory(exe.parent().unwrap(), "versioned-mods")?;
    let dir = pack.0.join("mods/1.12.2");
    fs::create_dir_all(&dir)?;
    write_json(
        &pack.0.join("portable-pack.json"),
        &serde_json::json!({
            "schemaVersion":1,"minecraftVersion":"1.12.2","loader":{"type":"forge","version":"14.23.5.2859"}
        }),
    )?;
    write_json(
        &pack.0.join(".portable-pack-sync.json"),
        &serde_json::json!({
            "files":{"mods/1.12.2/scala.jar":{"sizeBytes":3,"sha256":sha256(b"jar")}}
        }),
    )?;
    fs::write(dir.join("scala.jar"), b"jar")?;
    verify_version_mods(&dir, &pack.0)?;
    fs::write(dir.join("scala.jar"), b"bad")?;
    ensure!(verify_version_mods(&dir, &pack.0).is_err());
    fs::write(dir.join("scala.jar"), b"jar")?;
    fs::write(dir.join("e4steam-test.jar"), b"jar")?;
    ensure!(verify_version_mods(&dir, &pack.0).is_err());
    Ok(())
}

/// The fixture has no peers. Disable Simple Voice Chat before the renderer
/// can initialise audio capture. Never modify a manifest file or a hard link.
pub(super) fn disable_voice(instance: &Path) -> Result<()> {
    let prefs = safe_join(
        instance,
        Path::new("config/voicechat/voicechat-client.properties"),
    )?;
    if !prefs.try_exists()? {
        let mods = safe_join(instance, Path::new("mods"))?;
        if !mods.is_dir()
            || !fs::read_dir(mods)?.any(|item| {
                item.is_ok_and(|entry| {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    name.ends_with(".jar") && name.contains("voicechat")
                })
            })
        {
            return Ok(());
        }
    }
    // java.util.Properties uses the last value. Preserve unmodified bytes,
    // including non-UTF-8 strings written by old clients.
    let mut body = if prefs.try_exists()? {
        read(&prefs, 1 << 20)?
    } else {
        vec![]
    };
    // Simple Voice Chat 2.6.22 can still initialise its local channel with
    // muted and disabled set. Keep the single-player voice server off too.
    let tail = b"\n\ndisabled=true\nmuted=true\nrun_local_server=false\n";
    if !body.ends_with(tail) {
        body.extend_from_slice(tail);
        lm_io::write_atomic(&prefs, &body)?;
    }
    eprintln!("QA Simple Voice Chat disabled=true muted=true run_local_server=false");
    Ok(())
}

#[test]
fn voice_is_disabled_only_in_test_instances_with_the_mod() -> Result<()> {
    let exe = std::env::current_exe()?;
    let game = OwnedPath::directory(exe.parent().unwrap(), "isolated-voice")?;
    let prefs = game.0.join("config/voicechat/voicechat-client.properties");
    disable_voice(&game.0)?;
    ensure!(!prefs.exists());
    lm_io::write_atomic(&game.0.join("mods/voicechat-fabric-1.21.1.jar"), b"sample")?;
    disable_voice(&game.0)?;
    ensure!(fs::read(&prefs)?.ends_with(b"disabled=true\nmuted=true\nrun_local_server=false\n"));
    fs::write(
        &prefs,
        b"other=\xff\ndisabled=false\nmuted=false\nrun_local_server=true",
    )?;
    disable_voice(&game.0)?;
    let once = fs::read(&prefs)?;
    disable_voice(&game.0)?;
    ensure!(once == fs::read(&prefs)? && once.starts_with(b"other=\xff"));
    ensure!(once.ends_with(b"disabled=true\nmuted=true\nrun_local_server=false\n"));
    Ok(())
}

struct Pack {
    name: &'static str,
    mode: &'static str,
    receipt: &'static str,
    revision: &'static str,
    files: usize,
    mods: usize,
}
fn fixture() -> Result<Pack> {
    Ok(match std::env::var("LM_RUNTIME_PACK")?.as_str() {
        "better-vanilla" => Pack {
            name: "Better Vanilla",
            mode: "fabric",
            files: 110,
            mods: 85,
            receipt: "d65c1f7045e2e734b7c774978df6ffd87a60f16cee1e20760539c9aca6410743",
            revision: "5ff322ba5521562b92d50e82f5bdc12baafb9663",
        },
        "minecraft" => Pack {
            name: "Minecraft Java Edition",
            mode: "neoforge",
            files: 13,
            mods: 3,
            receipt: "84ce62bff3af91c2d083a7220e860a8d1657a2be290becbf2db52a750b64b4c7",
            revision: "8ec58c2dda19cda4ad081117bb21c240d0c2dc7a",
        },
        "hide" => Pack {
            name: "Hide and Hunt",
            mode: "hide",
            files: 12,
            mods: 2,
            receipt: "341ddb6e6e4d2475764bc74783c7a7c8eba196f9ca828d5cffe866ad3ef6a371",
            revision: "5ed940ead2de88f1c3756f3a03a34df102113c2b",
        },
        "universio" => Pack {
            name: "UniversIO",
            mode: "forge19",
            files: 7342,
            mods: 176,
            receipt: "7aed3162d14d1f2785106509f054bca876253e0881b06b757623421ddf4d0cb7",
            revision: "fc70c7a0965f7cb0ad54fd4764513fd8ca38ea2c",
        },
        "orbit" => Pack {
            name: "Adventure in Orbit",
            mode: "forge",
            files: 116,
            mods: 95,
            receipt: "61a1646c40872b745f76549d377b7442f7cbebf46b6340b75b64c5355a27aeda",
            revision: "a5c6c80b817dd0c82989ef4234813971481b2043",
        },
        _ => bail!("Unknown test receipt"),
    })
}

pub(super) struct SavesLink {
    path: PathBuf,
    target: PathBuf,
}
impl SavesLink {
    pub(super) fn new(mc: &Path, name: &str) -> Result<Self> {
        Ok(Self {
            path: safe_join(mc, &Path::new("Personal/Instances").join(name))?.join("saves"),
            target: safe_join(mc, &Path::new("Worlds").join(name))?,
        })
    }
}
impl Drop for SavesLink {
    fn drop(&mut self) {
        // Remove the junction generated by lm-worlds itself, without touching its target.
        if fs::read_link(&self.path).is_ok()
            && let (Ok(actual), Ok(expected)) =
                (fs::canonicalize(&self.path), fs::canonicalize(&self.target))
            && actual == expected
        {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

pub(super) async fn stage(
    launcher: &Path,
    mc: &Path,
    name: &str,
) -> Result<lm_packs::PreparedPack> {
    if qa_matrix::enabled() {
        return qa_matrix::prepare(mc).await;
    }
    let pin = fixture()?;
    ensure!(name == format!("Проверка {}", pin.mode));
    let source = safe_join(
        launcher.parent().context("Missing Minecraft directory")?,
        &Path::new("Packs").join(pin.name),
    )?;
    let dest = safe_join(mc, &Path::new("Packs").join(name))?;
    let receipt = ".portable-pack-sync.json";
    let raw = read(&safe_join(&source, Path::new(receipt))?, 4 << 20)?;
    ensure!(
        sha256(&raw) == pin.receipt,
        "Unexpected local pack revision"
    );
    let data: Value = serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))?;
    ensure!(data["revision"] == pin.revision);
    let rows = data["files"].as_object().context("Bad receipt")?;
    ensure!(rows.len() == pin.files);
    let mut count = 0;
    for (rel, row) in rows {
        let hash = text(row, "sha256")?;
        verify_hex(hash, 64)?;
        let size = row["sizeBytes"].as_u64().context("Bad length")?;
        let dst = safe_join(&dest, Path::new(rel))?;
        if rel.starts_with("mods/") && rel.ends_with(".jar") {
            count += 1;
        }
        if matches(&dst, Some(size), Some(hash)) {
            continue;
        }
        let src = safe_join(&source, Path::new(rel))?;
        if !matches(&src, Some(size), Some(hash)) {
            // Launcher overlays may have advanced on disk since the pinned
            // receipt. Only two known text blobs are read from the same commit.
            ensure!(
                pin.mode == "neoforge"
                    && matches!(
                        rel.as_str(),
                        "launcher/jvm-args.txt" | "launcher/pack-owned.txt"
                    )
            );
            let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(3)
                .unwrap()
                .join("LocalSources/Minecraft Java Edition");
            let blob = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["cat-file", "blob", &format!("{}:{rel}", pin.revision)])
                .output()?;
            ensure!(
                blob.status.success()
                    && blob.stdout.len() as u64 == size
                    && sha256(&blob.stdout) == hash
            );
            lm_io::write_atomic(&dst, &blob.stdout)?;
        } else {
            fs::create_dir_all(dst.parent().unwrap())?;
            fs::copy(&src, &dst)?;
            ensure!(matches(&dst, Some(size), Some(hash)));
        }
    }
    ensure!(count == pin.mods);
    lm_io::write_atomic(&safe_join(&dest, Path::new(receipt))?, &raw)?;
    // The synthetic name has no origin in the catalogue. This deliberately
    // exercises the verified local receipt branch and never updates the original.
    let catalog = lm_packs::Catalog::seed()?;
    let lib = lm_packs::Library::new(mc.parent().unwrap())?;
    ensure!(lib.source(&catalog, name)?.is_none());
    let result = lib
        .prepare(
            &catalog,
            name,
            &lm_io::Http::new()?,
            &|_| {},
            &AtomicBool::new(false),
        )
        .await?;
    ensure!(result.revision.as_deref() == Some(pin.revision) && result.pack_dir == dest);
    for (rel, row) in rows.iter().filter(|(k, _)| k.starts_with("mods/")) {
        let path = safe_join(&result.instance_dir, Path::new(rel))?;
        ensure!(
            matches(&path, row["sizeBytes"].as_u64(), row["sha256"].as_str()),
            "Missing mod {rel}"
        );
    }
    eprintln!(
        "{} {}: {} files, {count} JARs, pack hash {}",
        pin.name, pin.revision, pin.files, result.hash
    );
    Ok(result)
}
