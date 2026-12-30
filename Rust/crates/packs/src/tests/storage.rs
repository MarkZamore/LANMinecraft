use super::*;

struct Sandbox {
    library: Library,
    _stage: Stage,
}
impl std::ops::Deref for Sandbox {
    type Target = Library;
    fn deref(&self) -> &Self::Target {
        &self.library
    }
}
impl Sandbox {
    fn new() -> Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap()
            .join("artifacts/agent-runs/rust-migration/packs");
        let stage = Stage::new(&root)?;
        let library = Library::new(stage.0.join("Стенд игры с пробелами"))?;
        Ok(Self {
            library,
            _stage: stage,
        })
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(self.minecraft.join("Personal/Instances")) {
            for item in entries.flatten() {
                if ordinary(&item.path()).is_ok() {
                    let link = item.path().join("saves");
                    if directory_link(&link) {
                        let _ = fs::remove_dir(&link);
                    }
                }
            }
        }
    }
}
const PERSONAL: &str = "Моя сборка";
const VANILLA: &[u8] =
    br#"{"schemaVersion":1,"minecraftVersion":"1.10.2","loader":{"type":"vanilla"}}"#;
fn put(root: &Path, path: &str, bytes: &[u8]) -> Result<()> {
    let f = under(root, path)?;
    fs::create_dir_all(f.parent().unwrap())?;
    write_atomic(&f, bytes)?;
    Ok(())
}
fn managed(library: &Library, entry: &CatalogEntry) -> Result<Receipt> {
    let root = library.pack(&entry.relative_path)?;
    let mut marker = serde_json::to_value(&entry.source)?;
    marker["schemaVersion"] = json!(1);
    save(&under(&root, MARKER)?, &marker)?;
    let mut r = Receipt {
        schema_version: 1,
        revision: "test-01".into(),
        has_complete_launcher_paths: true,
        ..Default::default()
    };
    for (name, bytes) in [
        (DESCRIPTOR, VANILLA),
        ("mods/main.jar", b"mod".as_slice()),
        ("launcher/pack-owned.txt", b"config/policy.*\n".as_slice()),
        ("config/policy.toml", b"policy"),
        ("config/user.toml", b"choice"),
    ] {
        put(&root, name, bytes)?;
        r.files
            .insert(name.into(), Stamp::for_file(&under(&root, name)?)?);
    }
    save(&under(&root, RECEIPT)?, &r)?;
    Ok(r)
}
#[tokio::test]
async fn personal_launch_merges_defaults_and_keeps_user_choices() -> Result<()> {
    let library = Sandbox::new()?;
    let root = library.pack(PERSONAL)?;
    put(&root, DESCRIPTOR, VANILLA)?;
    put(
        &root,
        "launcher/controls-preset.txt",
        b"key_attack:A\nkey_unused:B\n",
    )?;
    put(
        &root,
        "config/yosbr/options.txt",
        b"lang:en_us\nkey_attack:K\nkey_attack:L\nrenderDistance:31\n",
    )?;
    put(
        &root,
        "launcher/options-default.txt",
        b"!lang:de_de\nfov:70\n",
    )?;
    put(
        &root,
        "launcher/resourcepacks-default.txt",
        b"!file/mandatory.zip\n?file/default-on.zip\n-file/default-off.zip\n",
    )?;
    let catalog = Catalog::seed()?;
    let http = Http::new()?;
    let stop = AtomicBool::new(false);
    let pack = library
        .prepare(&catalog, PERSONAL, &http, &|_| {}, &stop)
        .await?;
    let game = pack.instance_dir.clone();
    assert!(library.apply_preset(PERSONAL).is_err());
    drop(pack);
    let initial = fs::read_to_string(game.join("options.txt"))?;
    assert!(
        initial.contains("lang:ru_RU\n")
            && initial.contains("renderDistance:31")
            && initial.contains("fov:70")
    );
    assert!(
        initial.contains("default-on")
            && !initial.contains("default-off")
            && !initial.contains("key_attack:L")
    );
    assert!(!library.preset_status(PERSONAL)?.is_applied);
    assert_eq!(library.apply_preset(PERSONAL)?, 2);
    assert_eq!(library.apply_preset(PERSONAL)?, 0);
    let custom = b"key_attack:A\nlang:de_de\nrenderDistance:41\nresourcePacks:[\"file/my.zip\"]\n";
    put(&game, "options.txt", custom)?;
    assert!(library.preset_status(PERSONAL)?.is_applied);
    let _pack = library
        .prepare(&catalog, PERSONAL, &http, &|_| {}, &stop)
        .await?;
    let next = fs::read_to_string(game.join("options.txt"))?;
    assert!(
        next.contains("lang:de_de")
            && next.contains("renderDistance:41")
            && next.contains("my.zip")
            && next.contains("mandatory.zip")
            && !next.contains("default-on")
    );
    Ok(())
}

#[test]
fn conflict_retention_only_prunes_timestamped_backups_of_verified_packs() -> Result<()> {
    let library = Sandbox::new()?;
    let catalog = Catalog::seed()?;
    let entry = &catalog.packs[0];
    managed(&library, entry)?;
    let base = library.dir(&format!("Personal/PackConflicts/{}", entry.relative_path))?;
    for i in 0..7 {
        put(
            &base,
            &format!("20261230-142500-{i:07}/config/a.user-file"),
            &[i],
        )?;
    }
    put(&base, "Сохранил вручную/config/a.user-file", b"manual")?;
    assert!(
        library
            .maintain(&catalog, &AtomicBool::new(false))?
            .is_empty()
    );
    assert_eq!(fs::read_dir(&base)?.count(), 6);
    assert!(!base.join("20261230-142500-0000001").exists());
    assert_eq!(
        fs::read(base.join("20261230-142500-0000002/config/a.user-file"))?,
        [2]
    );
    assert_eq!(
        fs::read(base.join("Сохранил вручную/config/a.user-file"))?,
        b"manual"
    );
    Ok(())
}

#[test]
fn verified_maintenance_excludes_personal_pending_and_retired() -> Result<()> {
    let library = Sandbox::new()?;
    let catalog = Catalog::seed()?;
    let entry = &catalog.packs[0];
    managed(&library, entry)?;
    let name = &entry.relative_path;
    let root = library.pack(name)?;
    let game = library.instance(name)?;
    let custom = library.pack(PERSONAL)?;
    let stop = AtomicBool::new(false);
    put(&root, "mods/old.jar", b"foreign")?;
    put(&root, "shaderpacks/personal.zip", b"personal")?;
    put(&root, "config/resourcepacks/test.dat", b"personal")?;
    put(&game, "resourcepacks/instance.zip", b"instance")?;
    put(&custom, "mods/old.jar", b"keep")?;
    put(&root, PENDING, b"{}")?;
    assert!(!published_pack(&library.minecraft, &catalog, name)?);
    assert!(library.maintain(&catalog, &stop)?.is_empty());
    fs::remove_file(root.join(PENDING))?;
    assert!(published_pack(&library.minecraft, &catalog, name)?);
    let withdrawn = Catalog::parse(br#"{"schemaVersion":1,"packs":[]}"#)?;
    library.maintain(&withdrawn, &stop)?;
    assert!(root.join("mods/old.jar").exists());
    {
        let _guard = maintenance_lease(&library.minecraft, name)?;
        assert!(library.lease(name).is_err());
        assert!(!library.maintain(&catalog, &stop)?.is_empty());
    }
    assert!(library.maintain(&catalog, &stop)?.is_empty());
    assert!(game.join("shaderpacks/personal.zip").exists());
    assert!(root.join("resourcepacks/instance.zip").exists());
    assert!(root.join("config/resourcepacks/test.dat").exists());
    assert!(!root.join("mods/old.jar").exists());
    assert!(custom.join("mods/old.jar").exists());
    assert!(root.join("mods/main.jar").exists());
    Ok(())
}

#[test]
fn files_owned_by_pack_and_local_edits_are_reconciled() -> Result<()> {
    let library = Sandbox::new()?;
    let catalog = Catalog::seed()?;
    let entry = &catalog.packs[0];
    let name = &entry.relative_path;
    let root = library.pack(name)?;
    let mut receipt = managed(&library, entry)?;
    let d = Descriptor::from_dir(&root)?;
    let stop = AtomicBool::new(false);
    let game = library.prepare_instance(name, &d, Some(&receipt), &stop)?;
    put(&game, "config/policy.toml", b"local policy")?;
    put(&game, "config/user.toml", b"local user")?;
    put(&game, "mods/not-active.jar", b"unknown mod")?;
    put(&root, "config/user.toml", b"new default")?;
    receipt.files.insert(
        "config/user.toml".into(),
        Stamp::for_file(&root.join("config/user.toml"))?,
    );
    library.prepare_instance(name, &d, Some(&receipt), &stop)?;
    assert_eq!(fs::read(game.join("config/user.toml"))?, b"local user");
    assert_eq!(fs::read(game.join("config/policy.toml"))?, b"policy");
    assert!(!game.join("mods/not-active.jar").exists());
    let backup = library.dir(&format!("Personal/PackConflicts/{name}"))?;
    let snapshots = fs::read_dir(&backup)?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(snapshots.len(), 1);
    let snapshot = snapshots[0].path();
    assert_eq!(
        fs::read(snapshot.join("config/policy.toml.user-file"))?,
        b"local policy"
    );
    assert_eq!(fs::read(snapshot.join("config/user.toml"))?, b"new default");
    assert_eq!(
        fs::read(snapshot.join("mods-local/not-active.jar"))?,
        b"unknown mod"
    );
    Ok(())
}

#[test]
fn physical_removal_does_not_touch_worlds_without_approval() -> Result<()> {
    let library = Sandbox::new()?;
    let root = library.pack(PERSONAL)?;
    put(&root, DESCRIPTOR, VANILLA)?;
    let names = [PERSONAL.to_owned()];
    let plan = RemovalPlan::new(&library, &names, false)?;
    let world = lm_worlds::for_build(&library.minecraft, PERSONAL)?;
    put(&world, "Мир/level.dat", b"world")?;
    assert!(plan.remove(&library).is_err());
    let plan = RemovalPlan::new(&library, &names, false)?;
    assert_eq!(plan.worlds(), 1);
    assert!(plan.remove(&library)?.is_empty());
    assert!(world.join("Мир/level.dat").exists() && !root.exists());
    Ok(())
}

#[test]
fn migration_rebinds_selection_and_saves_without_merging_trees() -> Result<()> {
    let library = Sandbox::new()?;
    let cat=Catalog::parse(br#"{"schemaVersion":1,"packs":[{"id":"example","relativePath":"Old","installationPath":"New","source":{"owner":"owner","repo":"repo","tag":"tag"}}]}"#)?;
    let old = library.pack("Old")?;
    put(&old, DESCRIPTOR, VANILLA)?;
    let instance = library.instance("Old")?;
    fs::create_dir_all(&instance)?;
    let world = lm_worlds::for_build(&library.minecraft, "Old")?;
    put(&world, "Saved/level.dat", b"saved")?;
    junction::create(&world, instance.join("saves"))?;
    let settings = library.dir("Personal/settings.json")?;
    save(
        &settings,
        &json!({"clientRelativePath":"Old","addedPackRelativePaths":["Old"],"selectedWorldRelativePath":"Old/Saved","memoryByPack":{"Old":6},"custom":45}),
    )?;
    fs::create_dir_all(library.pack("New")?)?;
    assert!(library.rename_packs(&cat).is_err());
    assert!(old.join(DESCRIPTOR).exists());
    fs::remove_dir(library.pack("New")?)?;
    library.rename_packs(&cat)?;
    library.rename_packs(&cat)?;
    let settings: Value = load(&settings, LIMIT)?;
    assert_eq!(settings["memoryByPack"]["New"], 6);
    assert_eq!(settings["clientRelativePath"], "New");
    assert_eq!(settings["selectedWorldRelativePath"], "New/Saved");
    assert_eq!(settings["custom"], 45);
    assert_eq!(
        fs::read(library.instance("New")?.join("saves/Saved/level.dat"))?,
        b"saved"
    );
    Ok(())
}
