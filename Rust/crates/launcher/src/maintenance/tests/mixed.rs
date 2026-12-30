//! Mixed-installation fixture. The optional DLL is only ever loaded by the
//! test runner, after checking the published reference digest.
use super::*;
use crate::settings::Settings;

// A complete 64 x 32 grayscale PNG with white pixels, including IDAT and CRCs.
const SKIN: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 64, 0, 0, 0, 32, 8, 0,
    0, 0, 0, 135, 246, 33, 88, 0, 0, 0, 31, 73, 68, 65, 84, 120, 156, 99, 248, 79, 33, 96, 24, 53,
    96, 212, 128, 81, 3, 70, 13, 24, 53, 96, 212, 128, 81, 3, 134, 155, 1, 0, 109, 207, 248, 106,
    39, 183, 64, 59, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

pub(super) fn qa_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .join("artifacts/agent-runs/rust-migration/mixed-qa")
}

fn reference(lease: &str, mode: &str) {
    let output = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/maintenance/tests/Sweep-558.ps1"))
        .args(["-Lease", lease, "-Mode", mode])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{mode}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{}", String::from_utf8_lossy(&output.stdout).trim_end());
}

struct Junction(PathBuf);
impl Drop for Junction {
    fn drop(&mut self) {
        // Windows RemoveDirectory unlinks the junction only.
        if fs::symlink_metadata(&self.0).is_ok_and(|m| !regular(&m)) {
            let _ = fs::remove_dir(&self.0);
        }
    }
}

fn snapshot(mc: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut todo = vec![mc.to_owned()];
    while let Some(dir) = todo.pop() {
        let _lock = guard(&dir).unwrap();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if !regular(&meta) {
                assert_eq!(path, mc.join("Personal/Instances/Моя сборка/saves"));
            } else if meta.is_dir() {
                todo.push(path);
            } else {
                files.insert(
                    path.strip_prefix(mc).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    files
}

fn populate(s: &Stand) -> Junction {
    for relative in [
        "Packs/Моя сборка/portable-pack.json",
        "Packs/Моя сборка/launcher/controls-preset.txt",
        "Packs/Моя сборка/config/client.toml",
        "Packs/Моя сборка/mods/private.jar",
        "Packs/Моя сборка/resourcepacks/Мой набор.zip",
        "Packs/Моя сборка/shaderpacks/b.zip",
        "Packs/Моя сборка/texturepacks/c.zip",
        "Packs/Другая сборка/.portable-pack-sync.json",
        "Packs/Другая сборка/.portable-pack-apply.json",
        "Packs/.pack-sync-stage-plan-123/file",
        "Worlds/Моя сборка/Мир 1/level.dat",
        "Worlds/Моя сборка/Мир 1/level.dat_old",
        "Worlds/Моя сборка/Мир 1/region/r.0.0.mca",
        "Worlds/Моя сборка/Мир 1/playerdata/uuid.dat",
        "Worlds/Моя сборка/Мир 1/players/Player_QA.dat",
        "Worlds/Моя сборка/Мир 1/advancements/uuid.json",
        "Worlds/Моя сборка/Мир 1/stats/uuid.json",
        "Worlds/Моя сборка/Мир 1/.minecraft-portable-players.json",
        "Worlds/Моя сборка/Мир 1/.minecraft-portable-world.json",
        "Personal/Instances/Моя сборка/.portable-instance.json",
        "Personal/Instances/Моя сборка/options.txt",
        "Personal/Instances/Моя сборка/servers.dat",
        "Personal/Instances/Моя сборка/logs/latest.log",
        "Personal/Instances/Моя сборка/screenshots/1.png",
        "Personal/Instances/Моя сборка/XaeroWaypoints/Мир 1/waypoints.txt",
        "Personal/Backups/Identity/world.dat",
        "Personal/Backups/settings-corrupt-1.json",
        "Personal/Transfers/one/world.zip",
        "Personal/Transfers/one/transaction.json",
        "Personal/PackRenames/terrafirma-saves.json",
        "Personal/PackRenames/migration.lock",
        "Personal/ProfileTransactions/one/transaction.json",
        "Personal/ProfileTransactions/one/level.dat.old",
        "Personal/PackConflicts/Моя сборка/private.jar",
        "Personal/WaypointConflicts/Моя сборка/waypoints.txt",
        "Personal/BugReports/report.zip",
        "Personal/Updates/install-journal.json",
        "Personal/Updates/rust-install.json",
        "Personal/Updates/failed-target.json",
        "Personal/Updates/LANMinecraft.exe.bak",
        "Personal/Updates/LANMinecraft.exe.candidate",
        "Personal/Updates/Ready/LANMinecraft.exe",
        "Personal/Updates/Ready/update.json",
        "Personal/Logs/logs-20261230-001100.log",
        "Personal/.terrafirma-rename.pending",
        "Personal/.terrafirma-rename.lock",
        "Personal/.deployment-prep.lock",
        "Personal/transfer-pacing.json",
        "Personal/waypoint-sync.json",
        "Personal/pack-hashes.json",
        "Personal/pack-weights.json",
        "Personal/memory-measurements.json",
        "Personal/window-placement.json",
        "Personal/minecraft-window-placement.json",
        "Personal/skin-profiles.properties",
        "Personal/legacy-skin-profiles.properties",
        "Personal/identity-profiles.properties",
        "Personal/legacy-identity-profiles.properties",
        "Personal/UUID.json",
        "Personal/steam-identity.json",
        "Launcher/PackRuntimes/Моя сборка/.portable-runtime.json",
        "Launcher/JavaRuntimes/java-21/bin/javaw.exe",
        "Launcher/LauncherRuntime/v1/file.dll",
        "Launcher/Shared/assets/objects/a",
        "Launcher/Components/identity.jar",
        "Launcher/ComponentCatalog/index.json",
        "Launcher/Library/Launch/manifest.json",
        "Launcher/Steam/steam_api64.dll",
        "Launcher/Bootstrap/assets/bg.jpg",
        "Launcher/LocalAI/models/test.gguf",
        "Launcher/Changelog.md",
        "Launcher/LaunchArguments/run.txt",
        "Launcher/bootstrap.log",
        "LooseFolder/options.txt",
        "LooseFolder/saves/Мир 2/level.dat",
        "Personal/.settings.json.0123456789abcdef0123456789abcdef.tmp",
    ] {
        s.put(relative, relative.as_bytes());
    }
    s.put("Personal/Home/Skins/player.png", SKIN);
    s.put("Personal/time.json", br#"{"pack-A":73011,"pack-B":84022}"#);
    s.put("Launcher/.shared-runtime.lock", b"");
    s.put(
        &format!("Personal/PackRenames/{}.json", "A".repeat(64)),
        b"{}",
    );
    let download = s.put("Personal/Updates/LANMinecraft.exe.download", b"partial");
    File::options()
        .write(true)
        .open(download)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    let link = s.mc.join("Personal/Instances/Моя сборка/saves");
    lm_worlds::saves::create_junction(&link, &s.mc.join("Worlds/Моя сборка")).unwrap();
    Junction(link)
}

fn assert_intact(s: &Stand, before: &BTreeMap<PathBuf, Vec<u8>>, link: &Junction) {
    let after = snapshot(&s.mc);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    for (path, bytes) in before {
        assert_eq!(&after[path], bytes, "{}", path.display());
    }
    assert!(!regular(&fs::symlink_metadata(&link.0).unwrap()));
    assert_eq!(
        fs::canonicalize(&link.0).unwrap(),
        fs::canonicalize(s.mc.join("Worlds/Моя сборка")).unwrap()
    );
    let time = lm_bootstrap::playtime::read(s.mc.parent().unwrap()).unwrap();
    assert_eq!(time.total, 157033);
    assert_eq!(time.get("pack-A"), 73011);
    let settings = Settings::open(&s.mc).unwrap();
    assert_eq!(
        lm_steam::inspect_skin(&settings.skin_source(&s.mc))
            .unwrap()
            .model,
        "classic"
    );
    let data = settings.data;
    assert_eq!(data["playerName"], "Player_QA");
    assert_eq!(data["clientRelativePath"], "Моя сборка");
    assert_eq!(data["selectedWorldRelativePath"], "Моя сборка/Мир 1");
    assert_eq!(
        Path::new(data["skinPath"].as_str().unwrap()),
        s.mc.join("Personal/Home/Skins/player.png")
    );
}

fn verify_custom_skin(s: &Stand) {
    // A manually selected arbitrary source, outside 558's storage vocabulary.
    // The Rust launcher reads it directly and must not create a new PNG copy.
    let skin = s.put("Personal/Skin/avatar.png", SKIN);
    let info = lm_steam::inspect_skin(&skin).unwrap();
    let before = snapshot(&s.mc);
    let mut settings = Settings::open(&s.mc).unwrap();
    settings.set_skin_source(&s.mc, &skin).unwrap();
    for _ in 0..2 {
        prestart(&s.mc).unwrap();
        assert!(maintain(&s.mc, &s.stop).unwrap().is_empty());
        let source = Settings::open(&s.mc).unwrap().skin_source(&s.mc);
        assert_eq!(source, skin);
        assert_eq!(lm_steam::inspect_skin(&source).unwrap(), info);
        let after = snapshot(&s.mc);
        assert_eq!(before.len(), after.len());
        for (key, value) in &before {
            if key != Path::new("Personal/settings.json") {
                assert_eq!(&after[key], value, "{}", key.display());
            }
        }
    }
}

#[test]
fn mixed_layout_preserves_files_and_recovery_state() {
    let root = qa_root();
    let cross = std::env::var_os("LM_SWEEP_558").is_some();
    let _parents = cross.then(|| parents(root.parent().unwrap(), &root).unwrap());
    for legacy_first in [false, true] {
        if legacy_first && !cross {
            break;
        }
        let lease = fresh();
        let s = if cross {
            assert!(root.parent().unwrap().join("RUN.json").is_file());
            fs::create_dir(&root).unwrap();
            let s = Stand {
                mc: root.join("Minecraft"),
                stop: AtomicBool::new(false),
            };
            fs::write(root.join(".mixed-owner"), &lease).unwrap();
            fs::create_dir(&s.mc).unwrap();
            s
        } else {
            Stand::new()
        };
        let _root = guard(s.mc.parent().unwrap()).unwrap();
        if legacy_first {
            reference(&lease, "Prepare");
        } else {
            prestart(&s.mc).unwrap();
            let mut settings = Settings::open(&s.mc).unwrap();
            settings.data["playerName"] = "Player_QA".into();
            settings.data["clientRelativePath"] = "Моя сборка".into();
            settings.data["selectedWorldRelativePath"] = "Моя сборка/Мир 1".into();
            settings.data["skinPath"] =
                s.mc.join("Personal/Home/Skins/player.png")
                    .to_string_lossy()
                    .as_ref()
                    .into();
            settings.data["skinRelativePath"] = "Personal/Home/Skins/player.png".into();
            settings.data["extra"] = serde_json::json!({"future":true});
            settings.save().unwrap();
        }
        assert!(current(&s.mc).unwrap());
        let link = populate(&s);
        let before = snapshot(&s.mc);
        if cross {
            // These are sacrificial controls. The old unshipped journal location is
            // intentionally NOT used in production, because 558 deletes it.
            let controls = [
                s.put("old-service.bin", b"1"),
                s.put("Launcher/old-launcher.bin", b"2"),
                s.put("Personal/.terrafirma-rename.link.json", b"3"),
                s.put("Personal/Skin/avatar.png", SKIN),
            ];
            reference(&lease, "Sweep");
            assert!(controls.iter().all(|p| !p.exists()));
            assert_intact(&s, &before, &link);
        }
        let old = s.put("Launcher/standalone-jvmargs.txt", b"obsolete");
        s.put(
            CHECKPOINT,
            br#"{"Format":1,"Release":558,"CompletedSteps":[],"DeferredPacks":[],"Cursors":{}}"#,
        );
        for _ in 0..2 {
            prestart(&s.mc).unwrap();
            let warnings = maintain(&s.mc, &s.stop).unwrap();
            assert!(warnings.is_empty(), "{warnings:?}");
            assert!(!old.exists());
            assert_intact(&s, &before, &link);
        }
        println!(
            "legacy_first={legacy_first}, real_558={cross}, intact_files={}",
            before.len()
        );
        verify_custom_skin(&s);
        s.put(SCHEMA, br#"{"schemaVersion":2,"future":true}"#);
        s.put("Launcher/standalone-jvmargs.txt", b"unknown ownership");
        let future = snapshot(&s.mc);
        if cross {
            reference(&lease, "Unsupported");
        }
        prestart(&s.mc).unwrap();
        assert!(maintain(&s.mc, &s.stop).is_err());
        assert_eq!(snapshot(&s.mc), future);
        println!(
            "custom_skin_preserved=true, future_schema_intact={}",
            future.len()
        );
    }
    assert!(!cross || !root.exists());
}
