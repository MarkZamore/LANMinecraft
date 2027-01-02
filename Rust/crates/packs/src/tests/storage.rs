use super::*;
mod catalog_contracts;
mod sync_contracts;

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

#[test]
fn personal_jar_metadata_uses_full_hash_and_never_edits_the_source() -> Result<()> {
    let library = Sandbox::new()?;
    let root = library.pack(PERSONAL)?;
    put(&root, DESCRIPTOR, VANILLA)?;
    let path = "mods/Тест.JAR";
    let jar = under(&root, path)?;
    let write_jar = |format: &str| -> Result<()> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("pack.mcmeta", options)?;
        let text = r#"{"pack":{"description":"${mod_id}","pack_format":VALUE}}"#;
        z.write_all(text.replace("VALUE", format).as_bytes())?;
        put(&root, path, &z.finish()?.into_inner())
    };
    let placeholder = "${pack_format_number}";
    write_jar(placeholder)?;
    let broken = Stamp::for_file(&jar)?;
    let original_time = jar.metadata()?.modified()?;
    let descriptor = Descriptor::from_dir(&root)?;
    let prepare = || library.prepare_instance(PERSONAL, &descriptor, None, &AtomicBool::new(false));
    let error = prepare().unwrap_err().to_string();
    assert!(error.contains("Тест.JAR") && error.contains("pack.mcmeta"));
    assert!(broken.file(path).matches(&root)?);
    assert!(
        library
            .metadata
            .lookup(&broken.sha256, || panic!("not cached"))
    );
    write_jar(&format!("{:width$}", "34", width = placeholder.len()))?;
    File::options()
        .write(true)
        .open(&jar)?
        .set_modified(original_time)?;
    let valid = Stamp::for_file(&jar)?;
    assert_eq!(valid.size_bytes, broken.size_bytes);
    assert_eq!(valid.last_write_utc_ticks, broken.last_write_utc_ticks);
    assert!(valid.file(path).matches(&prepare()?)?);
    assert!(
        !library
            .metadata
            .lookup(&valid.sha256, || panic!("not cached"))
    );
    Ok(())
}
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
    let apply = || library.apply_preset(library.preset_request(PERSONAL)?);
    assert!(apply().is_err());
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
    let stale = library.preset_request(PERSONAL)?;
    put(&game, "options.txt", b"key_attack:R\n")?;
    assert!(library.apply_preset(stale).is_err());
    assert_eq!(fs::read(game.join("options.txt"))?, b"key_attack:R\n");
    put(&game, "options.txt", initial.as_bytes())?;
    assert_eq!(apply()?, 2);
    assert_eq!(apply()?, 0);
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
fn compatibility_cache_is_558_generation_two_and_never_authorizes_changed_files() -> Result<()> {
    let library = Sandbox::new()?;
    let root = library.pack(PERSONAL)?;
    put(&root, "mods/Тест.JAR", b"abc")?;
    put(&root, "config/local/secret", b"one")?;
    put(&root, "config/normal.lock", b"locked")?;
    let cancel = AtomicBool::new(false);
    let path = library.dir("Personal/pack-hashes.json")?;
    let hash = library.pack_hash(PERSONAL, &cancel)?;
    let folder_key = PERSONAL.to_lowercase();
    let file_key = sha("mods/тест.jar".as_bytes());
    assert_eq!(
        hash,
        sha(format!("mods/тест.jar|{}", sha(b"abc")).as_bytes())
    );
    let mut cache: Value = load(&path, LIMIT)?;
    assert_eq!(cache["schemaVersion"], 2);
    assert_eq!(cache["packs"][&folder_key]["hash"], hash);
    assert_eq!(
        cache["packs"][&folder_key]["files"][&file_key]["sha256"],
        sha(b"abc")
    );
    let modified = path.metadata()?.modified()?;
    put(&root, "config/local/secret", b"two")?;
    assert_eq!(library.pack_hash(PERSONAL, &cancel)?, hash);
    assert_eq!(path.metadata()?.modified()?, modified);
    cache["packs"][&folder_key]["files"][&file_key]["sha256"] = json!(sha(b"lie"));
    save(&path, &cache)?;
    assert_eq!(library.pack_hash(PERSONAL, &cancel)?, hash);
    let jar = root.join("mods/Тест.JAR");
    let stamp = jar.metadata()?.modified()?;
    fs::write(&jar, b"def")?;
    File::options()
        .write(true)
        .open(&jar)?
        .set_modified(stamp)?;
    let after = library.pack_hash(PERSONAL, &cancel)?;
    assert_ne!(after, hash);
    let before = fs::read(&path)?;
    put(&root, PENDING, b"{}")?;
    assert!(library.pack_hash(PERSONAL, &cancel).is_err());
    assert_eq!(fs::read(&path)?, before);
    fs::remove_file(root.join(PENDING))?;
    put(&root, RECEIPT, b"{")?;
    assert!(library.pack_hash(PERSONAL, &cancel).is_err());
    assert_eq!(fs::read(&path)?, before);
    fs::remove_file(root.join(RECEIPT))?;
    let catalog = Catalog::seed()?;
    let entry = &catalog.packs[0];
    managed(&library, entry)?;
    let name = &entry.relative_path;
    let managed = library.pack_hash(name, &cancel)?;
    let file = library.pack(name)?.join("mods/main.jar");
    let stamp = file.metadata()?.modified()?;
    fs::write(&file, b"BAD")?;
    File::options()
        .write(true)
        .open(&file)?
        .set_modified(stamp)?;
    assert_ne!(library.pack_hash(name, &cancel)?, managed);
    fs::remove_file(file)?;
    assert!(library.pack_hash(name, &cancel).is_err());
    library.forget_hashes(std::slice::from_ref(name))?;
    let final_cache: Value = load(&path, LIMIT)?;
    assert!(final_cache["packs"].get(name.to_lowercase()).is_none());
    assert_eq!(final_cache["packs"][&folder_key]["hash"], after);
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
fn cleanup_distinguishes_owned_files_from_directories_and_rechecks_each_run() -> Result<()> {
    let library = Sandbox::new()?;
    let catalog = Catalog::seed()?;
    let entry = &catalog.packs[0];
    let mut receipt = managed(&library, entry)?;
    let root = library.pack(&entry.relative_path)?;
    let state = under(&root, RECEIPT)?;
    let stop = AtomicBool::new(false);
    let jar = root.join("mods/main.jar");
    fs::write(&jar, b"local edit")?;
    let stamp = receipt.files.remove("mods/main.jar").unwrap();
    receipt.files.insert("MODS/Main.JAR".into(), stamp.clone());
    save(&state, &receipt)?;
    assert!(library.maintain(&catalog, &stop)?.is_empty());
    assert_eq!(fs::read(&jar)?, b"local edit");

    fs::remove_file(&jar)?;
    put(&root, "mods/main.jar/old.tmp", b"obsolete")?;
    let stale = jar.join("old.tmp");
    receipt.files.insert("mods/main.jar".into(), stamp);
    save(&state, &receipt)?;
    assert!(!library.maintain(&catalog, &stop)?.is_empty());
    assert!(stale.exists());
    receipt.files.remove("mods/main.jar");
    let stamp = receipt.files.get_mut("MODS/Main.JAR").unwrap();
    let hash = std::mem::take(&mut stamp.sha256);
    save(&state, &receipt)?;
    assert!(!library.maintain(&catalog, &stop)?.is_empty());
    assert!(stale.exists());
    receipt.files.get_mut("MODS/Main.JAR").unwrap().sha256 = hash;
    save(&state, &receipt)?;
    assert!(library.maintain(&catalog, &stop)?.is_empty());
    assert!(jar.is_dir() && !stale.exists());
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
fn batch_removal_uses_each_world_once_and_preserves_unrelated_data() -> Result<()> {
    let library = Sandbox::new()?;
    let names = [
        "TerraFirma Rebirth".to_owned(),
        "TerraFirma Rebirth 2".to_owned(),
    ];
    let cancel = AtomicBool::new(false);
    for name in names.iter().map(String::as_str).chain([PERSONAL]) {
        put(&library.pack(name)?, DESCRIPTOR, VANILLA)?;
        library.pack_hash(name, &cancel)?;
        for folder in [
            "Personal/Instances",
            "Launcher/Runtimes",
            "Launcher/PackRuntimes",
            "Personal/PackConflicts",
            "Personal/WaypointConflicts",
            "Personal/Temp/Java",
            "Personal/Temp/RuntimeDownloads",
        ] {
            put(&library.dir(&format!("{folder}/{name}"))?, "data", b"test")?;
        }
    }
    let world = lm_worlds::for_build(&library.minecraft, &names[0])?;
    put(&world, "Saved/level.dat", b"saved")?;
    let personal = lm_worlds::for_build(&library.minecraft, PERSONAL)?;
    put(&personal, "Saved/level.dat", b"private")?;
    let plan = RemovalPlan::new(&library, &names, true)?;
    assert_eq!(plan.worlds(), 1);
    let lease = library.lease(&names[0])?;
    assert!(plan.remove(&library).is_err());
    assert!(world.join("Saved/level.dat").is_file());
    drop(lease);
    assert!(plan.remove(&library)?.is_empty());
    assert_eq!(plan.directories().len(), 16);
    assert!(plan.directories().iter().all(|p| !p.exists()));
    assert!(!world.join("Saved/level.dat").exists());
    assert!(library.pack(PERSONAL)?.is_dir());
    assert_eq!(fs::read(personal.join("Saved/level.dat"))?, b"private");
    let cache: Value = load(&library.dir("Personal/pack-hashes.json")?, LIMIT)?;
    assert_eq!(cache["packs"].as_object().unwrap().len(), 1);
    assert!(cache["packs"].get(PERSONAL.to_lowercase()).is_some());
    Ok(())
}

#[test]
fn partial_removal_reports_locked_pack_and_retries_without_losing_worlds() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let library = Sandbox::new()?;
    let names = ["Мой клиент", "Второй", "МОЙ КЛИЕНТ"].map(str::to_owned);
    for name in &names[..2] {
        put(&library.pack(name)?, "mods/file.jar", b"mod")?;
        let world = lm_worlds::for_build(&library.minecraft, name)?;
        put(&world, "Мир/level.dat", name.as_bytes())?;
    }
    let time = library.dir("Personal/time.json")?;
    put(&library.minecraft, "Personal/time.json", br#"{"other":99}"#)?;
    let first = library.pack(&names[0])?;
    let second = library.pack(&names[1])?;
    let path = first.join("mods/file.jar");
    let plan = RemovalPlan::new(&library, &names, false)?;
    assert_eq!(plan.worlds(), 2);
    assert_eq!(plan.directories().len(), 2);
    let lock = fs::File::options().read(true).share_mode(1).open(&path)?;
    assert_eq!(plan.remove(&library)?, vec![first.clone()]);
    assert!(!second.exists());
    assert_eq!(fs::read(&path)?, b"mod");
    drop(lock);
    assert!(plan.remove(&library).is_err());
    let retry = RemovalPlan::new(&library, &names[..1], false)?;
    assert!(retry.remove(&library)?.is_empty());
    assert!(!first.exists());
    for name in &names[..2] {
        let world = lm_worlds::for_build(&library.minecraft, name)?;
        assert_eq!(fs::read(world.join("Мир/level.dat"))?, name.as_bytes());
    }
    assert_eq!(fs::read(time)?, br#"{"other":99}"#);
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

#[test]
fn payload_checks_cover_the_buffer_boundary_and_same_size_changes() -> Result<()> {
    let sandbox = Sandbox::new()?;
    let root = &sandbox.minecraft;
    fs::create_dir_all(root)?;
    let path = "контроль размера.bin";
    let target = under(root, path)?;
    for n in [0, 1, 131071, 131072, 131073, 524289] {
        let mut data = vec![53u8; n];
        let file = PackFile {
            path: path.into(),
            size_bytes: n as u64,
            sha256: sha(&data),
        };
        assert!(!file.matches(root)?);
        fs::write(&target, &data)?;
        let stamp = Stamp::for_file(&target)?;
        assert_eq!(stamp.size_bytes, n as u64);
        assert_eq!(stamp.sha256, file.sha256);
        assert!(file.matches(root)?);
        if let Some(last) = data.last_mut() {
            *last ^= 1;
            fs::write(&target, &data)?;
            assert!(!file.matches(root)?);
        }
        data.push(0);
        fs::write(&target, &data)?;
        assert!(!file.matches(root)?);
        fs::remove_file(&target)?;
    }
    Ok(())
}
