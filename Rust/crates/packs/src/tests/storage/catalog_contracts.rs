//! Test real index and ZIP readers without the desktop reference fixture.
use super::*;

fn index(repo: &str) -> Result<Catalog> {
    Catalog::parse(&serde_json::to_vec(&json!({"schemaVersion":1,"packs":[{
        "id":"test-card", "relativePath":PERSONAL,
        "source":{"owner":"publisher","repo":repo,"tag":"pack-latest"},
        "libraryGroup":"Классика", "requirementsLevel":"high"
    }]}))?)
}

fn content() -> Value {
    json!({
        "schemaVersion":1,"id":"test-card","relativePath":PERSONAL,"revision":"v1",
        "name":"Имя автора","minecraftVersion":"1.20.1","loader":"neoforge",
        "description":"Первая\n  Вторая","mods":[
            {"id":"a","name":"Alpha","websiteUrl":"https://example.org/root"},
            {"id":"b","name":"Bravo"},
            {"id":"child","name":"Addon","parentId":"a","websiteUrl":"https://example.org/addon"},
            {"id":"core","name":"Core","isLibrary":true,"websiteUrl":"https://example.org/core"},
            {"id":"api","name":"Core API","isLibrary":true,"websiteUrl":"https://example.org/core"},
            {"id":"hidden","name":"Hidden"}
        ]
    })
}

fn zip_card(c: &Value) -> Result<Vec<u8>> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    archive.start_file("library.json", options)?;
    archive.write_all(&serde_json::to_vec(c)?)?;
    archive.start_file("preview.jpg", options)?;
    archive.write_all(&[0xff, 0xd8, 0xff, 0xd9])?;
    Ok(archive.finish()?.into_inner())
}

fn decode(c: &Value) -> Result<Card> {
    Card::decode(
        &index("sample")?.packs[0],
        &zip_card(c)?,
        Some("v1"),
        None,
        None,
    )
}

#[test]
fn card_groups_links_and_display_count_are_independent_of_memory_inventory() -> Result<()> {
    let mut c = content();
    let flat = decode(&c)?;
    assert!(flat.groups.is_empty());
    assert_eq!(flat.mod_count, 6);
    assert_eq!(flat.display_mod_count, 4);
    assert_eq!(flat.libraries.len(), 1);
    assert_eq!(flat.libraries[0].id, "core");
    assert_eq!(flat.libraries[0].children[0].id, "api");
    assert_eq!(flat.description, "Первая Вторая");
    assert_eq!(flat.requirements, "high");
    c["visibleModIds"] = json!(["a", "child", "b"]);
    c["modGroups"] = json!([{"title":"II","modIds":["b"]},{"title":"I","modIds":["a"]}]);
    let grouped = decode(&c)?;
    assert!(grouped.libraries.is_empty());
    assert_eq!((grouped.display_mod_count, grouped.mod_count), (3, 6));
    assert_eq!(grouped.version_label, "Minecraft 1.20.1 NeoForge (3 мода)");
    assert_eq!(grouped.groups[0].title, "II");
    assert_eq!(grouped.groups[0].mods[0].id, "b");
    let root = &grouped.groups[1].mods[0];
    assert_eq!(
        root.website_url.as_deref(),
        Some("https://example.org/root")
    );
    assert_eq!(
        root.children[0].website_url.as_deref(),
        Some("https://example.org/addon")
    );
    c["modCountScope"] = json!("all");
    let all = decode(&c)?;
    assert_eq!((all.display_mod_count, all.mod_count), (4, 6));
    c["visibleModIds"] = json!([]);
    c["modGroups"] = json!([]);
    c["modCountScope"] = json!("visible");
    let empty = decode(&c)?;
    assert!(empty.groups.is_empty() && empty.mods.is_empty());
    assert_eq!((empty.display_mod_count, empty.mod_count), (0, 6));
    Ok(())
}

#[test]
fn reject_bad_card_groups_untrusted_links_and_changed_bundle() -> Result<()> {
    let mut c = content();
    c["visibleModIds"] = json!(["a", "child", "b"]);
    for ids in [
        json!(["a"]),
        json!(["a", "a", "b"]),
        json!(["a", "b", "child"]),
        json!(["a", "b", "core"]),
        json!(["a", "b", "hidden"]),
    ] {
        c["modGroups"] = json!([{"title":"Группа","modIds":ids}]);
        assert!(decode(&c).is_err(), "{ids}");
    }
    for (pointer, value) in [
        ("/mods/0/websiteUrl", "http://example.org/mod"),
        ("/mods/0/websiteUrl", "https://name:secret@example.org"),
        ("/mods/0/websiteUrl", "file:///C:/test"),
        ("/mods/2/parentId", "child"),
        ("/mods/2/parentId", "missing"),
        ("/mods/2/parentId", "core"),
        ("/mods/2/id", "a"),
        ("/relativePath", "../bad"),
        ("/revision", "v2"),
    ] {
        let mut modified = content();
        *modified.pointer_mut(pointer).unwrap() = json!(value);
        assert!(decode(&modified).is_err(), "{pointer} {value}");
    }
    let mut invalid = content();
    invalid["modCountScope"] = json!("unknown");
    assert!(decode(&invalid).is_err());
    let bytes = zip_card(&content())?;
    let digest = sha(&bytes);
    let manifest: Manifest = serde_json::from_value(json!({
        "schemaVersion":1,"revision":"v1","files":[],"assets":[],"library":{
            "name":format!("library-{digest}.zip"),"revision":"v1",
            "sha256":digest,"sizeBytes":bytes.len()
        }
    }))?;
    let entry = &index("sample")?.packs[0];
    assert_eq!(Card::verified(entry, &manifest, &bytes)?.name, "Имя автора");
    let mut forged = bytes;
    forged[0] ^= 1;
    assert!(Card::verified(entry, &manifest, &forged).is_err());
    Ok(())
}

#[test]
fn old_cards_use_matching_offline_links_unless_explicitly_disabled() -> Result<()> {
    let lib = Sandbox::new()?;
    let seed = lib.library("test-card.zip")?;
    fs::create_dir_all(seed.parent().unwrap())?;
    write_atomic(&seed, &zip_card(&content())?)?;
    let entry = &index("sample")?.packs[0];
    let mut c = content();
    c["mods"][0]["websiteUrl"] = Value::Null;
    c["mods"][2]["websiteAvailable"] = json!(false);
    let read = || Card::decode(entry, &zip_card(&c)?, None, None, Some(seed.clone()));
    let card = read()?;
    assert_eq!(
        card.mods[0].website_url.as_deref(),
        Some("https://example.org/root")
    );
    assert!(card.mods[0].children[0].website_url.is_none());
    let mut other = content();
    other["id"] = json!("other");
    write_atomic(&seed, &zip_card(&other)?)?;
    assert!(read()?.mods[0].website_url.is_none());
    Ok(())
}

#[test]
fn verified_source_history_respects_forks_and_catalog_retirement_across_restart() -> Result<()> {
    let lib = Sandbox::new()?;
    let first = index("first")?;
    let second = index("second")?;
    managed(&lib, &first.packs[0])?;
    let root = lib.pack(PERSONAL)?;
    let world = lib.dir("Worlds/Сохранение")?;
    put(&world, "level.dat", b"player")?;
    let next = Catalog::decode(&serde_json::to_vec(&second)?, Some(&first), false)?;
    assert_eq!(
        lib.source(&next, PERSONAL)?.as_ref(),
        Some(&second.packs[0].source)
    );
    let recorded = serde_json::to_vec(&next)?;
    let offline = Catalog::decode(&recorded, Some(&first), true)?;
    assert_eq!(offline.source_history.len(), 1);
    assert_eq!(
        lib.source(&offline, PERSONAL)?.as_ref(),
        Some(&second.packs[0].source)
    );
    let fork = index("fork")?.packs[0].source.clone();
    let mut marker = serde_json::to_value(&fork)?;
    marker["schemaVersion"] = json!(1);
    save(&under(&root, MARKER)?, &marker)?;
    assert_eq!(lib.source(&offline, PERSONAL)?, Some(fork.clone()));
    let withdrawn = Catalog::decode(br#"{"schemaVersion":1,"packs":[]}"#, Some(&offline), false)?;
    let cache = Catalog::decode(&serde_json::to_vec(&withdrawn)?, Some(&first), true)?;
    assert!(cache.packs.is_empty() && cache.retired(PERSONAL));
    assert_eq!(lib.source(&cache, PERSONAL)?, None);
    let rows = lib.builds(&cache, &Membership::default())?;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].personal && rows[0].installed);
    assert_eq!(fs::read(world.join("level.dat"))?, b"player");
    let back = Catalog::decode(&recorded, Some(&cache), false)?;
    assert_eq!(lib.source(&back, PERSONAL)?, Some(fork));
    assert_eq!(fs::read(root.join(DESCRIPTOR))?, VANILLA);
    Ok(())
}

#[test]
fn catalog_rejects_ambiguous_paths_and_invalid_requirements_before_publication() -> Result<()> {
    let index = serde_json::to_value(index("first")?)?;
    for (key, value) in [
        ("relativePath", json!("../bad")),
        ("installationPath", json!("CON")),
        ("requirementsLevel", json!("unknown")),
        ("libraryGroup", json!(" bad")),
        ("legacyRelativePaths", json!([PERSONAL.to_uppercase()])),
        ("numberedId", json!("minecraft-01")),
    ] {
        let mut bad = index.clone();
        bad["packs"][0][key] = value;
        assert!(Catalog::parse(&serde_json::to_vec(&bad)?).is_err(), "{key}");
    }
    Ok(())
}

#[test]
fn defaults_preserve_author_and_player_distances() -> Result<()> {
    let lib = Sandbox::new()?;
    let pack = lib.pack(PERSONAL)?;
    put(&pack, DESCRIPTOR, VANILLA)?;
    let author_options = b"lang:ru_RU\nrenderDistance:12\nsimulationDistance:10\n";
    let author_shadows = b"maxShadowRenderDistance=48\nenableShaders=true\n";
    put(&pack, "configureddefaults/options.txt", author_options)?;
    put(&pack, "defaultconfigs/iris.properties", author_shadows)?;
    let descriptor = Descriptor::from_dir(&pack)?;
    let prepare = || lib.prepare_instance(PERSONAL, &descriptor, None, &AtomicBool::new(false));
    let game = prepare()?;
    assert_eq!(
        fs::read(game.join("configureddefaults/options.txt"))?,
        author_options
    );
    assert_eq!(
        fs::read(game.join("defaultconfigs/iris.properties"))?,
        author_shadows
    );
    assert!(!game.join("config/iris.properties").exists());
    let options = fs::read_to_string(game.join("options.txt"))?;
    assert!(options.contains("renderDistance:12") && options.contains("simulationDistance:10"));
    for newline in ["\n", "\r\n"] {
        let options = [
            "lang:ru_RU",
            "renderDistance:32",
            "simulationDistance:24",
            "graphicsMode:2",
            "key_attack:X",
            "",
        ]
        .join(newline);
        let shader = [
            "#maxShadowRenderDistance=16",
            "maxShadowRenderDistance=64",
            "shaderPack=player.zip",
            "",
        ]
        .join(newline);
        let files = [("options.txt", options), ("config/iris.properties", shader)];
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1700000000);
        for (rel, data) in &files {
            put(&game, rel, data.as_bytes())?;
            File::options()
                .write(true)
                .open(game.join(rel))?
                .set_modified(time)?;
        }
        prepare()?;
        prepare()?;
        for (rel, data) in files {
            assert_eq!(fs::read(game.join(rel))?, data.as_bytes());
            assert_eq!(fs::metadata(game.join(rel))?.modified()?, time);
        }
    }
    Ok(())
}

#[test]
fn changed_and_retired_presets_cannot_apply_unconfirmed_controls() -> Result<()> {
    let lib = Sandbox::new()?;
    let pack = lib.pack(PERSONAL)?;
    put(&pack, DESCRIPTOR, VANILLA)?;
    let game = lib.instance(PERSONAL)?;
    let original = b"lang:ru_RU\r\nkey_attack:X\r\n";
    put(&game, "options.txt", original)?;
    let key = "launcher/controls-preset.txt";
    assert!(!lib.preset_status(PERSONAL)?.has_preset);
    put(&pack, key, b"key_attack:A\n")?;
    let request = lib.preset_request(PERSONAL)?;
    put(&pack, key, b"key_attack:B\n")?;
    assert!(lib.apply_preset(request).is_err());
    assert_eq!(
        lib.preset_status(PERSONAL)?.first_difference.as_deref(),
        Some("attack")
    );
    let changed = lib.preset_request(PERSONAL)?;
    fs::remove_file(pack.join(key))?;
    assert!(!lib.preset_status(PERSONAL)?.has_preset);
    assert!(lib.apply_preset(changed).is_err());
    put(&pack, key, b"key_attack:A\n")?;
    assert!(lib.preset_status(PERSONAL)?.has_preset);
    assert_eq!(fs::read(game.join("options.txt"))?, original);
    Ok(())
}

#[tokio::test]
async fn inference_never_overwrites_existing_descriptor_or_publisher_marker() -> Result<()> {
    let lib = Sandbox::new()?;
    let pack = lib.pack(PERSONAL)?;
    let http = Http::new()?;
    let cancel = AtomicBool::new(false);
    put(&pack, DESCRIPTOR, VANILLA)?;
    put(&pack, "mods/not-a-jar.jar", b"broken")?;
    assert!(!lib.ensure_descriptor(PERSONAL, &http, &cancel).await?);
    assert_eq!(fs::read(pack.join(DESCRIPTOR))?, VANILLA);
    fs::remove_file(pack.join(DESCRIPTOR))?;
    put(&pack, MARKER, b"{}")?;
    assert!(!lib.ensure_descriptor(PERSONAL, &http, &cancel).await?);
    assert!(!pack.join(DESCRIPTOR).exists());
    fs::remove_file(pack.join(MARKER))?;
    cancel.store(true, Ordering::Relaxed);
    assert!(
        lib.ensure_descriptor(PERSONAL, &http, &cancel)
            .await
            .is_err()
    );
    assert!(!pack.join(DESCRIPTOR).exists());
    Ok(())
}

#[test]
fn imported_archives_preserve_hash_privacy_and_exact_managed_inventory() -> Result<()> {
    let empty = Catalog::parse(br#"{"schemaVersion":1,"packs":[]}"#)?;
    for is_managed in [false, true] {
        let sender = Sandbox::new()?;
        let receiver = Sandbox::new()?;
        let root = sender.pack(PERSONAL)?;
        if is_managed {
            managed(&sender, &index("first")?.packs[0])?;
            fs::remove_file(root.join(MARKER))?;
            put(&root, "mods/unclaimed.jar", b"not managed")?;
        } else {
            put(&root, DESCRIPTOR, VANILLA)?;
            put(&root, "mods/main.jar", b"mod")?;
        }
        let cancel = AtomicBool::new(false);
        let hash = sender.pack_hash(PERSONAL, &cancel)?;
        put(&root, "saves/Private/level.dat", b"private")?;
        put(&root, "logs/latest.log", b"private")?;
        let archive = sender.dir("test.lanpack")?;
        transfer::export(&sender, &empty, PERSONAL, &archive, &cancel, &|_| {})?;
        if is_managed {
            transfer::tests::verify_lost_ack(
                &Sandbox::new()?.library,
                &index("first")?,
                fs::read(&archive)?,
                PERSONAL,
            )?;
        }
        let import = |expected: &str| {
            transfer::import(
                &receiver,
                &empty,
                &archive,
                Some(expected),
                &cancel,
                &|_| {},
            )
        };
        let dest = receiver.pack(PERSONAL)?;
        assert!(import("Другое имя").is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(import(PERSONAL).is_err() && !dest.exists());
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(import(PERSONAL)?, PERSONAL);
        assert_eq!(import(PERSONAL)?, PERSONAL);
        assert_eq!(receiver.pack_hash(PERSONAL, &cancel)?, hash);
        assert_eq!(dest.join(RECEIPT).is_file(), is_managed);
        for rel in [
            MARKER,
            "mods/unclaimed.jar",
            "saves/Private/level.dat",
            "logs/latest.log",
        ] {
            assert!(!dest.join(rel).exists(), "{rel}");
        }
        assert_eq!(fs::read(root.join("saves/Private/level.dat"))?, b"private");
    }
    Ok(())
}

#[test]
fn archive_conflicts_promote_without_duplicates_or_changes_to_compatibility() -> Result<()> {
    let lib = Sandbox::new()?;
    let root = lib.pack(PERSONAL)?;
    let mut receipt = managed(&lib, &index("one")?.packs[0])?;
    let archive = "shaderpacks/choices.zip";
    put(&root, archive, b"author")?;
    receipt
        .files
        .insert(archive.into(), Stamp::for_file(&root.join(archive))?);
    save(&root.join(RECEIPT), &receipt)?;
    let cancel = AtomicBool::new(false);
    let d = Descriptor::from_dir(&root)?;
    let prepare = || lib.prepare_instance(PERSONAL, &d, Some(&receipt), &cancel);
    let original = lib.pack_hash(PERSONAL, &cancel)?;
    let game = lib.instance(PERSONAL)?;
    put(&game, archive, b"player")?;
    put(&game, "resourcepacks/personal.zip", b"extra")?;
    put(&root, "mods/unlisted.jar", b"unknown")?;
    prepare()?;
    prepare()?;
    assert_eq!(fs::read(root.join("resourcepacks/personal.zip"))?, b"extra");
    for base in [&root, &game] {
        let files = fs::read_dir(base.join("shaderpacks"))?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(files.len(), 2);
        let personal = files
            .iter()
            .find(|item| item.file_name().to_string_lossy().contains(".personal-"))
            .unwrap();
        assert_eq!(fs::read(personal.path())?, b"player");
        assert_eq!(fs::read(base.join(archive))?, b"author");
    }
    assert!(!game.join("mods/unlisted.jar").exists());
    assert_eq!(fs::read(root.join("mods/unlisted.jar"))?, b"unknown");
    assert_eq!(lib.pack_hash(PERSONAL, &cancel)?, original);
    fs::remove_file(game.join(archive))?;
    fs::remove_file(root.join("resourcepacks/personal.zip"))?;
    prepare()?;
    assert_eq!(fs::read(game.join(archive))?, b"author");
    assert!(!game.join("resourcepacks/personal.zip").exists());
    Ok(())
}

#[test]
fn network_keys_and_legacy_stats_are_player_safe_in_both_pack_modes() -> Result<()> {
    let author = b"\xef\xbb\xbfserverIP = \"192.0.2.10\"\r\nserverProxyIP = \"192.0.2.11\"\r\n";
    let personal = b"# personal\nserverIP = \"192.0.2.20\"\n";
    let config = "config/author.toml";
    let user = "config/player/nested/personal.toml";
    let stats = "stats/player.dat";
    for managed_pack in [false, true] {
        let lib = Sandbox::new()?;
        let root = lib.pack(PERSONAL)?;
        let game = lib.instance(PERSONAL)?;
        put(&root, DESCRIPTOR, VANILLA)?;
        put(&root, config, author)?;
        put(&root, stats, b"pack")?;
        put(&game, user, personal)?;
        put(&game, stats, b"player")?;
        let mut receipt = Receipt {
            schema_version: 1,
            revision: "test".into(),
            ..Default::default()
        };
        for file in [config, DESCRIPTOR, stats] {
            receipt
                .files
                .insert(file.into(), Stamp::for_file(&root.join(file))?);
        }
        let d = Descriptor::from_dir(&root)?;
        for _ in 0..2 {
            lib.prepare_instance(
                PERSONAL,
                &d,
                managed_pack.then_some(&receipt),
                &AtomicBool::new(false),
            )?;
            assert_eq!(fs::read(game.join(config))?, author);
            assert_eq!(fs::read(game.join(user))?, personal);
            assert_eq!(fs::read(game.join(stats))?, b"player");
            assert_eq!(fs::read(root.join(stats))?, b"pack");
        }
    }
    Ok(())
}

#[test]
fn instance_revision_and_timestamps_never_hide_changes_to_installed_content() -> Result<()> {
    let lib = Sandbox::new()?;
    let root = lib.pack(PERSONAL)?;
    let mut receipt = managed(&lib, &index("one")?.packs[0])?;
    let d = Descriptor::from_dir(&root)?;
    let cancel = AtomicBool::new(false);
    let game = lib.prepare_instance(PERSONAL, &d, Some(&receipt), &cancel)?;
    let changes = [
        ("config/user.toml", b"edited".as_slice()),
        ("mods/main.jar", b"jar"),
    ];
    for (name, data) in changes {
        let file = root.join(name);
        let old = Stamp::for_file(&file)?;
        let time = file.metadata()?.modified()?;
        // Replace the source atomically, since the previous JAR may be linked.
        put(&root, name, data)?;
        File::options()
            .write(true)
            .open(&file)?
            .set_modified(time)?;
        let changed = Stamp::for_file(&file)?;
        assert_eq!(old.size_bytes, changed.size_bytes);
        assert_eq!(old.last_write_utc_ticks, changed.last_write_utc_ticks);
        assert_ne!(old.sha256, changed.sha256);
        receipt.files.insert(name.into(), changed);
    }
    lib.prepare_instance(PERSONAL, &d, Some(&receipt), &cancel)?;
    for (name, data) in changes {
        assert_eq!(fs::read(game.join(name))?, data);
    }
    put(&game, "config/user.toml", b"choice")?;
    lib.prepare_instance(PERSONAL, &d, Some(&receipt), &cancel)?;
    assert_eq!(fs::read(game.join("config/user.toml"))?, b"choice");
    Ok(())
}

fn preview_release(revision: &str) -> Value {
    json!({
        "schemaVersion":1,"revision":revision,
        "files":[{"path":DESCRIPTOR,"sizeBytes":VANILLA.len(),"sha256":sha(VANILLA)}],
        "assets":[{"kind":"jar","name":"config.json","covers":[DESCRIPTOR],"sha256":sha(VANILLA),"sizeBytes":VANILLA.len()}]
    })
}

#[tokio::test]
async fn preset_refresh_follows_manifest_without_changing_installed_options() -> Result<()> {
    let lib = Sandbox::new()?;
    let catalog = index("controls")?;
    let entry = &catalog.packs[0];
    managed(&lib, entry)?;
    let pack = lib.pack(PERSONAL)?;
    let original = fs::read(pack.join(RECEIPT))?;
    let game = lib.instance(PERSONAL)?;
    let options = b"lang:ru_RU\r\nkey_attack:A\r\n";
    put(&game, "options.txt", options)?;
    let http = Http::new()?;
    let cancel = AtomicBool::new(false);
    let key = "launcher/controls-preset.txt";
    for (i, binding) in [Some("A"), Some("B"), None, Some("A")]
        .into_iter()
        .enumerate()
    {
        let mut manifest = preview_release(&i.to_string());
        let mut responses = HashMap::new();
        if let Some(button) = binding {
            let bytes = format!("key_attack:{button}\n").into_bytes();
            let hash = sha(&bytes);
            manifest["files"] = json!([{"path":key,"sizeBytes":bytes.len(),"sha256":hash}]);
            manifest["assets"] = json!([{"name":"controls.txt","kind":"jar","covers":[key],"sizeBytes":bytes.len(),"sha256":hash}]);
            responses.insert(entry.source.url("controls.txt")?, Arc::new(bytes));
        }
        responses.insert(
            entry.source.url("pack-manifest.json")?,
            Arc::new(serde_json::to_vec(&manifest)?),
        );
        // The startup manifest is pinned only for one session.
        let session = Library::new(lib.minecraft.parent().unwrap())?;
        let (changed, requests) = crate::replies::with_responses(
            responses,
            session.refresh_preset(&catalog, PERSONAL, &http, &cancel),
        )
        .await;
        assert_eq!(changed?, binding.is_some());
        assert_eq!(requests, 1 + u64::from(binding.is_some()));
        let status = session.preset_status(PERSONAL)?;
        assert_eq!(status.has_preset, binding.is_some());
        assert_eq!(status.is_applied, binding == Some("A"));
        assert_eq!(fs::read(game.join("options.txt"))?, options);
        assert_eq!(fs::read(pack.join(RECEIPT))?, original);
        assert!(!pack.join(key).exists());
    }
    Ok(())
}

#[tokio::test]
async fn personal_inference_selects_common_stable_release_and_rechecks_inputs() -> Result<()> {
    let http = Http::new()?;
    let cancel = AtomicBool::new(false);
    let answers = HashMap::from([
        (
            "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json".to_owned(),
            Arc::new(serde_json::to_vec(&json!({"versions":[
                {"id":"1.19.4","type":"release"},{"id":"1.20.4","type":"release"},
                {"id":"1.20.1","type":"release"},{"id":"1.20.2","type":"snapshot"}
            ]}))?),
        ),
        (
            "https://meta.fabricmc.net/v2/versions/loader/1.20.1".to_owned(),
            Arc::new(serde_json::to_vec(&json!([
                {"loader":{"version":"0.15.2","stable":true}},
                {"loader":{"version":"0.16.0","stable":true}},
                {"loader":{"version":"0.15.9","stable":false}},
                {"loader":{"version":"0.15.8","stable":true}}
            ]))?),
        ),
    ]);
    for mode in ["one", "two", "changed", "explicit", "unsupported"] {
        let sandbox = Sandbox::new()?;
        let lib = sandbox
            .library
            .clone()
            .with_steam_catalog(json!({"builds":[{"loaders":[
                if mode == "unsupported" { "forge" } else { "fabric" }
            ]}]}));
        let root = lib.pack(PERSONAL)?;
        let jar = |file: &str, mc: &str, loader: &str| -> Result<()> {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())?;
            zip.write_all(&serde_json::to_vec(
                &json!({"schemaVersion":1,"depends":{"minecraft":mc,"fabricloader":loader}}),
            )?)?;
            put(&root, file, &zip.finish()?.into_inner())
        };
        if mode == "two" {
            jar("mods/a.jar", ">=1.19 <1.21", ">=0.15.0")?;
            jar("mods/b.jar", "<1.20.3", "<0.16.0")?;
        } else {
            jar("mods/a.jar", ">=1.19 <1.20.3", "^0.15.0")?;
        }
        let operation = crate::replies::with_responses(
            answers.clone(),
            lib.ensure_descriptor(PERSONAL, &http, &cancel),
        );
        tokio::pin!(operation);
        if matches!(mode, "changed" | "explicit") {
            // Pause at the first recorded response, after snapshotting the JARs.
            assert!(futures_util::poll!(&mut operation).is_pending());
            if mode == "changed" {
                jar("mods/a.jar", "1.20.4", "0.15.1")?;
            } else {
                put(&root, DESCRIPTOR, VANILLA)?;
            }
        }
        let (result, requests) = operation.await;
        assert_eq!(requests, if mode == "unsupported" { 1 } else { 2 });
        match mode {
            "unsupported" | "changed" => {
                assert!(result.is_err());
                assert!(!root.join(DESCRIPTOR).exists());
            }
            "explicit" => {
                assert!(!result?);
                assert_eq!(fs::read(root.join(DESCRIPTOR))?, VANILLA);
            }
            _ => {
                assert!(result?);
                let d = Descriptor::from_dir(&root)?;
                assert_eq!(d.minecraft_version, "1.20.1");
                assert_eq!(d.loader.kind, "fabric");
                assert_eq!(d.loader.version.as_deref(), Some("0.15.8"));
                assert!(!lib.ensure_descriptor(PERSONAL, &http, &cancel).await?);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn startup_coalesces_requests_and_reuses_only_matching_offline_snapshot() -> Result<()> {
    use crate::replies::with_responses;
    let lib = Sandbox::new()?;
    let http = Http::new()?;
    let cancel = AtomicBool::new(false);
    let original = index("preview")?;
    let entry = &original.packs[0];
    let bytes = serde_json::to_vec(&preview_release("stable"))?;
    let replies = HashMap::from([(entry.source.url("pack-manifest.json")?, Arc::new(bytes))]);
    let worker = lib.library.clone();
    let ((first, second), count) = with_responses(replies, async {
        tokio::join!(
            lib.preview_manifest(&entry.source, Some(entry), &http, &cancel),
            worker.preview_manifest(&entry.source, Some(entry), &http, &cancel)
        )
    })
    .await;
    assert_eq!(first?.revision, "stable");
    assert_eq!(second?.revision, "stable");
    assert_eq!(count, 1);
    let reopened = Library::new(lib.minecraft.parent().unwrap())?;
    let other = index("replacement")?;
    let replacement = &other.packs[0];
    let ((saved, missing), _) = with_responses(HashMap::new(), async {
        tokio::join!(
            reopened.preview_manifest(&entry.source, Some(entry), &http, &cancel),
            reopened.preview_manifest(&replacement.source, Some(replacement), &http, &cancel)
        )
    })
    .await;
    assert_eq!(saved?.revision, "stable");
    assert!(missing.is_err());
    Ok(())
}
