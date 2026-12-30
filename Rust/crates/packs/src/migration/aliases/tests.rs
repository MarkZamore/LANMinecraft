use super::*;

struct Fixture {
    lib: Library,
    stage: Stage,
}
impl std::ops::Deref for Fixture {
    type Target = Library;
    fn deref(&self) -> &Library {
        &self.lib
    }
}
impl Fixture {
    fn new() -> Result<Self> {
        let stage = Stage::new(std::env::current_exe()?.parent().unwrap())?;
        let lib = Library::new(stage.0.join("Перенос сборок с пробелами"))?;
        Ok(Self { lib, stage })
    }
    fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
        write_atomic(&self.dir(path)?, bytes)
    }
    fn world(&self, path: &str, doc: &[u8]) -> Result<()> {
        self.put(&format!("{path}/level.dat"), b"world data")?;
        self.put(&format!("{path}/region/r.0.0.mca"), b"region data")?;
        self.put(&format!("{path}/{}", lm_worlds::METADATA), doc)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for name in [OLD, NEW] {
            let game = self.instance(name).unwrap();
            let saves = game.join("saves");
            let mut links = vec![saves.clone(), self.minecraft.join("Packs").join(name)];
            if ordinary(&saves).unwrap_or(false) {
                links.push(saves.join("Shared"));
            }
            for link in links {
                if directory_link(&link) {
                    let prefix = format!("{}/", slash(&self.stage.0).unwrap());
                    assert!(link_target(&link).unwrap().starts_with(&prefix));
                    fs::remove_dir(&link).unwrap();
                }
            }
        }
    }
}

const WORLD: &[u8] = br#"{"buildRelativePath":"TerraFirma Rebirth","buildName":"old label","worldId":"same","ownerIdentityId":"owner","packHash":"unchanged","extra":{"keep":7}}"#;
const CHOICE: &[u8] = br#"{"schemaVersion":12,"clientRelativePath":"TerraFirma Rebirth","memoryByPack":{"TerraFirma Rebirth":13,"Other":5},"addedPackRelativePaths":["Other","TerraFirma Rebirth"],"hiddenPackRelativePaths":["TerraFirma Rebirth"],"selectedWorldRelativePath":"TerraFirma Rebirth/World","unknown":{"x":1}}"#;
fn doc(path: &Path) -> Result<Value> {
    load(path, LIMIT)
}

#[test]
fn late_archive_is_routed_by_worlds_without_rewriting_metadata() -> Result<()> {
    let f = Fixture::new()?;
    f.put(&format!("Packs/{OLD}/keep"), b"keep")?;
    f.migrate_legacy_aliases()?;
    f.world("Worlds/Импортированный мир", WORLD)?;
    f.migrate_legacy_aliases()?;
    let game = f.instance(NEW)?;
    lm_worlds::saves::prepare(&f.minecraft, &game, NEW)?;
    let world = game.join("saves/Импортированный мир");
    assert_eq!(fs::read(world.join(lm_worlds::METADATA))?, WORLD);
    assert_eq!(fs::read(world.join("region/r.0.0.mca"))?, b"region data");
    assert!(!f.dir(&format!("Worlds/{OLD}"))?.exists());
    assert!(lm_worlds::saves::belongs(OLD, NEW));
    assert!(lm_worlds::saves::belongs(NEW, OLD));
    assert!(!lm_worlds::saves::belongs(OLD, "Other"));
    Ok(())
}

#[test]
fn invalid_managed_metadata_and_tampered_journal_stop_before_moving() -> Result<()> {
    let f = Fixture::new()?;
    f.put(SETTINGS, CHOICE)?;
    f.world(&format!("Worlds/{OLD}/World"), b"{")?;
    assert!(f.migrate_legacy_aliases().is_err());
    f.world(&format!("Worlds/{OLD}/World"), WORLD)?;
    f.put(PENDING_RENAME, NEW.as_bytes())?;
    f.put(LINK_RECOVERY, br#"{"child":"..","suffix":"../other"}"#)?;
    assert!(f.migrate_legacy_aliases().is_err());
    assert_eq!(fs::read(f.dir(SETTINGS)?)?, CHOICE);
    assert!(f.dir(&format!("Worlds/{OLD}/World"))?.is_dir());
    assert!(!f.dir(&format!("Worlds/{NEW}"))?.exists());
    assert!(f.dir(PENDING_RENAME)?.is_file());
    Ok(())
}

#[test]
fn installed_copy_moves_content_settings_junction_and_runtime_once() -> Result<()> {
    let f = Fixture::new()?;
    f.put(SETTINGS, CHOICE)?;
    f.put(&format!("Packs/{OLD}/mods/same.jar"), b"same bytes")?;
    f.put(
        &format!("Packs/{OLD}/{MARKER}"),
        br#"{"owner":"MarkZamore","repo":"TerraFirma-Rebirth","tag":"pack-latest","extra":"keep"}"#,
    )?;
    f.put(
        &format!("Personal/Instances/{OLD}/{INSTANCE}"),
        br#"{"packRelativePath":"TerraFirma Rebirth","files":{"x":42},"extra":123}"#,
    )?;
    f.put(
        &format!("Personal/Instances/{OLD}/options.txt"),
        b"my hotkeys",
    )?;
    f.put(
        &format!("Personal/Instances/{OLD}/screenshots/1.png"),
        b"my image",
    )?;
    f.world(&format!("Worlds/{OLD}/World"), WORLD)?;
    f.world("Worlds/Плоский мир", WORLD)?;
    for runtime in ["Runtimes", "PackRuntimes"] {
        f.put(&format!("Launcher/{runtime}/{OLD}/{RUNTIME}"),
            br#"{"javaPathRelativePath":"PackRuntimes\\TerraFirma Rebirth\\bin\\java.exe","clientJarRelativePath":"Runtimes/TerraFirma Rebirth/versions/client.jar","files":{"Runtimes/TerraFirma Rebirth/client.jar":{"sha256":"abc"},"Shared/keep.jar":5}}"#)?;
    }
    junction::create(
        f.dir(&format!("Worlds/{OLD}"))?,
        f.instance(OLD)?.join("saves"),
    )?;
    f.migrate_legacy_aliases()?;
    for root in DIRECTORIES {
        assert!(!f.dir(&format!("{root}/{OLD}"))?.exists());
        assert!(f.dir(&format!("{root}/{NEW}"))?.is_dir());
    }
    let pack = f.pack(NEW)?;
    assert_eq!(fs::read(pack.join("mods/same.jar"))?, b"same bytes");
    let marker = doc(&pack.join(MARKER))?;
    assert_eq!(marker["repo"], "TerraFirma-Rebirth-2");
    assert_eq!(marker["extra"], "keep");
    let game = f.instance(NEW)?;
    let state = doc(&game.join(INSTANCE))?;
    assert_eq!(state["packRelativePath"], NEW);
    assert_eq!(state["files"]["x"], 42);
    assert_eq!(fs::read(game.join("options.txt"))?, b"my hotkeys");
    assert_eq!(fs::read(game.join("screenshots/1.png"))?, b"my image");
    let saves = game.join("saves");
    assert!(directory_link(&saves));
    assert_eq!(
        link_target(&saves)?,
        slash(&lm_worlds::for_build(&f.minecraft, OLD)?)?
    );
    for world in [saves.join("World"), f.dir("Worlds/Плоский мир")?] {
        assert_eq!(fs::read(world.join("level.dat"))?, b"world data");
        assert_eq!(fs::read(world.join("region/r.0.0.mca"))?, b"region data");
        let mut expected: Value = parse(WORLD)?;
        expected["buildRelativePath"] = json!(NEW);
        expected["buildName"] = json!(NEW);
        assert_eq!(doc(&world.join(lm_worlds::METADATA))?, expected);
    }
    for runtime in ["Runtimes", "PackRuntimes"] {
        let state = doc(&f.dir(&format!("Launcher/{runtime}/{NEW}/{RUNTIME}"))?)?;
        assert_eq!(
            state["files"][format!("Runtimes/{NEW}/client.jar")]["sha256"],
            "abc"
        );
        assert_eq!(state["files"]["Shared/keep.jar"], 5);
        assert_eq!(
            state["clientJarRelativePath"],
            format!("Runtimes/{NEW}/versions/client.jar")
        );
        assert_eq!(
            state["javaPathRelativePath"],
            format!("PackRuntimes\\{NEW}\\bin\\java.exe")
        );
    }
    let path = f.dir(SETTINGS)?;
    let data = doc(&path)?;
    assert_eq!(data["clientRelativePath"], NEW);
    assert_eq!(data["memoryByPack"][NEW], 13);
    assert!(data["memoryByPack"].get(OLD).is_none());
    assert_eq!(data["addedPackRelativePaths"][1], NEW);
    assert_eq!(data["hiddenPackRelativePaths"][0], NEW);
    assert_eq!(data["selectedWorldRelativePath"], format!("{NEW}/World"));
    assert_eq!(data["unknown"]["x"], 1);
    assert_eq!(
        fs::read(f.dir(&format!("Personal/Backups/PackRenames/{NEW}/{SETTINGS}"))?)?,
        CHOICE
    );
    let bytes = fs::read(&path)?;
    let stamp = path.metadata()?.modified()?;
    f.migrate_legacy_aliases()?;
    assert_eq!(fs::read(&path)?, bytes);
    assert_eq!(path.metadata()?.modified()?, stamp);
    assert!(!f.dir(PENDING_RENAME)?.exists());
    Ok(())
}

#[test]
fn conflicting_directories_or_runtime_keys_do_not_move_data() -> Result<()> {
    for root in DIRECTORIES {
        let f = Fixture::new()?;
        f.put(SETTINGS, CHOICE)?;
        f.put(&format!("Packs/{OLD}/file"), b"keep")?;
        f.put(&format!("{root}/{OLD}/left"), b"original")?;
        f.put(&format!("{root}/{NEW}/right"), b"unrelated")?;
        assert!(f.migrate_legacy_aliases().is_err());
        assert_eq!(fs::read(f.dir(SETTINGS)?)?, CHOICE);
        assert_eq!(fs::read(f.pack(OLD)?.join("file"))?, b"keep");
        assert_eq!(
            fs::read(f.dir(&format!("{root}/{NEW}/right"))?)?,
            b"unrelated"
        );
        assert!(!f.dir(PENDING_RENAME)?.exists());
    }
    let f = Fixture::new()?;
    f.put(SETTINGS, CHOICE)?;
    f.put(&format!("Launcher/Runtimes/{OLD}/{RUNTIME}"),
        br#"{"files":{"Runtimes/TerraFirma Rebirth/file":1,"Runtimes/TerraFirma Rebirth 2/file":2}}"#)?;
    assert!(f.migrate_legacy_aliases().is_err());
    assert_eq!(fs::read(f.dir(SETTINGS)?)?, CHOICE);
    Ok(())
}

#[test]
fn running_game_open_world_and_competing_launcher_prevent_moves() -> Result<()> {
    let f = Fixture::new()?;
    f.put(&format!("Packs/{OLD}/keep"), b"pack")?;
    f.world(&format!("Worlds/{OLD}/World"), WORLD)?;
    let session = f.dir("Personal/ClientSessions/session.json")?;
    for name in [OLD, NEW] {
        save(
            &session,
            &json!({"packRelativePath":name,"processId":std::process::id()}),
        )?;
        assert!(f.migrate_legacy_aliases().is_err());
        fs::remove_file(&session)?;
    }
    for lock in [
        f.dir("Personal/.terrafirma-rename.lock")?,
        f.dir(&format!("Worlds/{OLD}/World/session.lock"))?,
    ] {
        let _busy = Lease::new(&lock)?;
        assert!(f.migrate_legacy_aliases().is_err());
        assert!(f.pack(OLD)?.is_dir());
        assert!(!f.pack(NEW)?.exists());
    }
    f.migrate_legacy_aliases()
}

#[test]
fn resume_after_partial_or_complete_move_and_dangling_saves() -> Result<()> {
    for complete in [false, true] {
        let f = Fixture::new()?;
        let current = if complete { NEW } else { OLD };
        f.world(&format!("Worlds/{NEW}/World"), WORLD)?;
        f.put(&format!("Packs/{NEW}/already-moved"), b"pack")?;
        f.put(
            &format!("Personal/Instances/{current}/options.txt"),
            b"personal",
        )?;
        junction::create(
            f.dir(&format!("Worlds/{OLD}"))?,
            f.instance(current)?.join("saves"),
        )?;
        if complete {
            f.put(PENDING_RENAME, NEW.as_bytes())?;
        }
        f.migrate_legacy_aliases()?;
        let world = f.instance(NEW)?.join("saves/World");
        assert_eq!(fs::read(world.join("level.dat"))?, b"world data");
        assert_eq!(
            doc(&world.join(lm_worlds::METADATA))?["buildRelativePath"],
            NEW
        );
        assert!(!f.dir(PENDING_RENAME)?.exists());
        f.migrate_legacy_aliases()?;
    }
    Ok(())
}

#[test]
fn per_world_links_keep_local_saves_and_can_resume_after_unlink() -> Result<()> {
    for after_unlink in [false, true] {
        let f = Fixture::new()?;
        let unrelated = format!("Personal/PackRenames/{}.json", "A".repeat(64));
        f.put(&unrelated, b"existing journal")?;
        let name = if after_unlink { NEW } else { OLD };
        f.world(&format!("Worlds/{name}/Shared"), WORLD)?;
        f.world(&format!("Personal/Instances/{name}/saves/Local"), WORLD)?;
        if after_unlink {
            f.put(PENDING_RENAME, NEW.as_bytes())?;
            f.put(LINK_RECOVERY, br#"{"child":"Shared","suffix":"Shared"}"#)?;
        } else {
            junction::create(
                f.dir(&format!("Worlds/{name}/Shared"))?,
                f.instance(name)?.join("saves/Shared"),
            )?;
        }
        f.migrate_legacy_aliases()?;
        let saves = f.instance(NEW)?.join("saves");
        assert!(!directory_link(&saves));
        assert!(directory_link(&saves.join("Shared")));
        assert!(!directory_link(&saves.join("Local")));
        for name in ["Shared", "Local"] {
            let world = saves.join(name);
            assert_eq!(fs::read(world.join("level.dat"))?, b"world data");
            assert_eq!(
                doc(&world.join(lm_worlds::METADATA))?["buildRelativePath"],
                NEW
            );
        }
        assert!(!f.dir(LINK_RECOVERY)?.exists());
        assert_eq!(fs::read(f.dir(&unrelated)?)?, b"existing journal");
        assert!(!f.dir("Personal/.terrafirma-rename.link.json")?.exists());
    }
    Ok(())
}

#[test]
fn corrupt_unrelated_data_and_custom_sources_are_not_rewritten() -> Result<()> {
    let f = Fixture::new()?;
    f.put(SETTINGS, b"{")?;
    f.migrate_legacy_aliases()?;
    let path = format!("Launcher/Runtimes/{NEW}/{RUNTIME}");
    f.put(&path, b"{")?;
    f.put(
        SETTINGS,
        br#"{"clientRelativePath":"TerraFirma Rebirth 2"}"#,
    )?;
    f.migrate_legacy_aliases()?;
    assert_eq!(fs::read(f.dir(&path)?)?, b"{");
    fs::remove_file(f.dir(&path)?)?;
    let custom = br#"{"owner":"OtherOwner","repo":"TerraFirma-Rebirth","tag":"pack-latest"}"#;
    f.put(&format!("Packs/{OLD}/{MARKER}"), custom)?;
    f.world("Worlds/Other/World", WORLD)?;
    f.world("Worlds/Invalid", b"{")?;
    f.migrate_legacy_aliases()?;
    assert_eq!(fs::read(f.pack(NEW)?.join(MARKER))?, custom);
    assert_eq!(
        fs::read(f.dir("Worlds/Other/World")?.join(lm_worlds::METADATA))?,
        WORLD
    );
    assert_eq!(
        fs::read(f.dir("Worlds/Invalid")?.join(lm_worlds::METADATA))?,
        b"{"
    );
    Ok(())
}

#[test]
fn damaged_active_data_future_schema_and_untrusted_paths_never_overwrite() -> Result<()> {
    let f = Fixture::new()?;
    f.put(SETTINGS, b"{")?;
    f.put(PENDING_RENAME, NEW.as_bytes())?;
    assert!(f.migrate_legacy_aliases().is_err());
    fs::remove_file(f.dir(PENDING_RENAME)?)?;
    f.put(&format!("Packs/{OLD}/keep"), b"personal")?;
    assert!(f.migrate_legacy_aliases().is_err());
    assert_eq!(fs::read(f.dir(SETTINGS)?)?, b"{");
    let future = br#"{"SchemaVersion":13,"clientRelativePath":"TerraFirma Rebirth"}"#;
    f.put(SETTINGS, future)?;
    f.migrate_legacy_aliases()?;
    assert!(f.pack(OLD)?.is_dir());
    assert_eq!(fs::read(f.dir(SETTINGS)?)?, future);
    f.put(SETTINGS, CHOICE)?;
    let outside = f.stage.0.join("unrelated");
    let old = f.pack(OLD)?;
    fs::rename(&old, &outside)?;
    junction::create(&outside, &old)?;
    assert!(f.migrate_legacy_aliases().is_err());
    assert_eq!(fs::read(outside.join("keep"))?, b"personal");
    assert!(!f.pack(NEW)?.exists());
    assert_eq!(fs::read(f.dir(SETTINGS)?)?, CHOICE);
    Ok(())
}

#[test]
fn settings_only_rename_preserves_newer_memory_and_rejects_foreign_saves() -> Result<()> {
    let f = Fixture::new()?;
    f.put(SETTINGS,br#"{"ClientRelativePath":" /terrafirma rebirth/ ","memoryByPack":{"TerraFirma Rebirth":8,"TerraFirma Rebirth 2":14},"selectedWorldRelativePath":"TerraFirma Rebirth\\World"}"#)?;
    f.migrate_legacy_aliases()?;
    let doc = doc(&f.dir(SETTINGS)?)?;
    assert_eq!(doc["ClientRelativePath"], NEW);
    assert_eq!(doc["memoryByPack"][NEW], 14);
    assert!(doc["memoryByPack"].get(OLD).is_none());
    assert_eq!(doc["selectedWorldRelativePath"], format!("{NEW}\\World"));
    f.put(&format!("Personal/Instances/{OLD}/options.txt"), b"keys")?;
    let elsewhere = f.stage.0.join("other");
    fs::create_dir(&elsewhere)?;
    junction::create(&elsewhere, f.instance(OLD)?.join("saves"))?;
    assert!(f.migrate_legacy_aliases().is_err());
    assert!(f.instance(OLD)?.is_dir());
    Ok(())
}
