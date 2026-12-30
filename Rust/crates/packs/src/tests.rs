use super::*;
mod storage;

#[test]
fn seed_identity_is_stable_and_remote_empty_removes_cards() -> Result<()> {
    let seed = Catalog::seed()?;
    assert!(!seed.packs.is_empty());
    let catalog = Catalog::parse(br#"{"schemaVersion":1,"packs":[]}"#)?;
    assert!(catalog.packs.is_empty());
    assert!(catalog.retired(&seed.packs[0].relative_path));
    Ok(())
}

#[test]
fn bad_paths_and_duplicate_features_are_rejected() {
    for s in [
        "../a",
        "/etc",
        "a//b",
        "CON",
        "a/b. ",
        "a:b",
        "a\\..\\b",
        "COM1.bak",
        "LPT³.txt",
        MARKER,
        RECEIPT,
        PENDING,
        "launcher-runtime/key",
    ] {
        assert!(payload(s).is_err(), "{s}");
    }
    assert!(features(&["unknown".into()]).is_err());
    assert!(features(&["legacy-steam-v1".into(); 1]).is_ok());
    assert!(features(&["legacy-steam-v1".into(), "legacy-steam-v1".into()]).is_err());
}
#[test]
fn controls_repair_preserves_order_and_line_breaks() -> Result<()> {
    let p = Preset::parse("# preset\nkey_Speed Module:x  # note\nkey_a:b\n")?;
    assert!(Preset::parse("key_a:b\nkey_a:c").is_err());
    assert!(Preset::parse("key_a:foo bar").is_err());
    let (after, count) = p.merge("foo:true\r\nkey_a:x\r\nkey_a:c\r\nkey_b:v\r\nlang:en_us");
    assert_eq!(
        after,
        "foo:true\r\nkey_a:b\r\nkey_b:v\r\nkey_Speed Module:x\r\nlang:en_us"
    );
    assert_eq!(count, 3);
    assert_eq!(p.merge(&after).1, 0);
    Ok(())
}
#[test]
fn transfer_never_shares_private_payload() {
    for s in [
        "mods/saves/client",
        "config/usercache.json",
        "config/jei/world/server/db",
        "config/x.lock",
        "mods/logs/secret",
        "launcher/steam-identity.json",
        "screenshots/a",
        "data/.git/head",
    ] {
        assert!(transfer::private(s), "{s}");
    }
    assert!(!transfer::private("config/options.txt"));
}
#[test]
fn membership_tracks_explicitly_empty_list() {
    let mut m = Membership::default();
    assert!(m.add("Имя с пробелами"));
    assert!(!m.add("имя с Пробелами"));
    assert!(m.remove("ИМЯ С ПРОБЕЛАМИ"));
    assert!(
        m.added_pack_relative_paths
            .as_ref()
            .is_some_and(Vec::is_empty)
    );
    assert!(m.add("Имя с пробелами"));
    assert!(m.hidden_pack_relative_paths.is_empty());
}

#[cfg(reference_qa)]
mod reference {
    use super::*;

    fn qa() -> Result<PathBuf> {
        let dir = fs::canonicalize(std::env::var("LM_PACK_QA_ROOT")?)?;
        ensure!(dir.ends_with("artifacts/agent-runs/rust-migration/packs"));
        Ok(dir)
    }
    fn catalog(root: &Path) -> Result<Catalog> {
        Catalog::parse(&read(&root.join("catalog.json"), LIMIT)?)
    }
    #[test]
    fn source_history_survives_seed_cache_replay_without_duplicates() -> Result<()> {
        let dir = qa()?;
        let remote = read(&dir.join("catalog.json"), LIMIT)?;
        let seed = Catalog::seed()?;
        let current = Catalog::parse(&remote)?;
        assert_eq!(current.source_history.len(), 2);
        assert!(
            current
                .source_history
                .iter()
                .any(|e| e.source.repo == "All-The-Mods-10")
        );
        let stable = serde_json::to_vec(&current)?;
        let mut old = current.clone();
        for _ in 0..8 {
            old.source_history.extend(current.source_history.clone());
        }
        let mut cache = serde_json::to_vec(&old)?;
        for _ in 0..20 {
            let previous = Catalog::decode(&cache, Some(&seed), true)?;
            let active = Catalog::decode(&remote, Some(&previous), false)?;
            cache = serde_json::to_vec(&active)?;
            assert_eq!(cache, stable);
        }
        Ok(())
    }
    #[test]
    fn pinned_ai_metadata_and_budget() -> Result<()> {
        let dir = qa()?;
        let manifest = Manifest::decode(&read(&dir.join("2.json"), LIMIT)?)?;
        let asset = manifest
            .assets
            .iter()
            .find(|a| contains(&a.covers, "launcher/local-ai.json"))
            .context("No AI metadata")?;
        let zip = dir.join("ai-metadata.zip");
        assert_eq!(asset.sha256, hash_file(&zip)?);
        let local = Stage::new(&dir)?;
        let library = Library::new(&local.0)?;
        let root = library.pack("AI")?;
        let files = manifest
            .files
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        sync::unpack(&zip, &root, asset, &files, &AtomicBool::new(false))?;
        let plan = ai::Plan::read(&library, &manifest.files, &root, None)?.context("AI missing")?;
        assert_eq!(plan.pending()?, 2960751580);
        fs::write(root.join("launcher/ollama-recipe.json"), b"{}")?;
        assert!(ai::Plan::read(&library, &manifest.files, &root, None).is_err());
        Ok(())
    }
    #[test]
    fn parse_all_reference_cards() -> Result<()> {
        let dir = qa()?;
        let catalog = catalog(&dir)?;
        let rows: Vec<Value> = load(&dir.join("cards-baseline.json"), LIMIT)?;
        assert_eq!(catalog.packs.len(), rows.len());
        for (i, (entry, expected)) in catalog.packs.iter().zip(rows).enumerate() {
            let raw = read(&dir.join(format!("{i}.json")), LIMIT)?;
            let zip = read(&dir.join(format!("{i}.zip")), LIMIT)?;
            let manifest = Manifest::decode(&raw).with_context(|| format!("manifest {i}"))?;
            let card =
                Card::verified(entry, &manifest, &zip).with_context(|| format!("card {i}"))?;
            let actual = json!({"id":entry.id,"path":entry.relative_path,"source":entry.source.repo,"name":card.name,"version":card.version_label,
                "req":card.requirements,"mods":card.mod_count,"display":card.display_mod_count,"roots":card.mods.len(),
                "libraries":card.libraries.len(),"groups":card.groups.len(),"files":manifest.files.len(),"assets":manifest.assets.len(),
                "manifestSha256":sha(&raw),"revision":manifest.revision,"zipSha256":sha(&zip)});
            assert_eq!(actual, expected, "card {i}");
        }
        Ok(())
    }
    #[test]
    fn read_legacy_installed_hashes() -> Result<()> {
        let dir = qa()?;
        let legacy = Library::new(dir.join("Эталон 558"))?;
        let rows: Vec<Value> = load(&dir.join("sync-baseline.json"), LIMIT)?;
        let path = legacy.dir("Personal/pack-hashes.json")?;
        let before = fs::read(&path)?;
        let modified = path.metadata()?.modified()?;
        for row in rows {
            let path = row["name"].as_str().unwrap();
            let hash = legacy.pack_hash(path, &AtomicBool::new(false))?;
            assert_eq!(row["hash"], hash);
            let descriptor = Descriptor::from_dir(&legacy.pack(path)?)?;
            assert_eq!(row["descriptor"], descriptor.hash());
        }
        assert_eq!(
            before,
            fs::read(&path)?,
            "unchanged 558 cache must remain byte identical"
        );
        assert_eq!(modified, path.metadata()?.modified()?);
        Ok(())
    }
    #[tokio::test]
    async fn infer_real_personal_fabric_folder_once() -> Result<()> {
        let dir = qa()?;
        let legacy = Library::new(dir.join("Эталон 558"))?;
        let context: Value = load(&legacy.dir("Launcher/Components/catalog.json")?, 16 << 20)?;
        let components: Value = serde_json::from_str(
            context["catalogJson"]
                .as_str()
                .context("Нет каталога компонентов")?,
        )?;
        let local = Stage::new(&dir)?;
        let library =
            Library::new(&local.0)?.with_steam_catalog(components["steamCatalog"].clone());
        let path = "Мои моды";
        let source = legacy.pack("Hide and Hunt")?;
        let dest = library.pack(path)?;
        fs::create_dir_all(under(&dest, "mods")?)?;
        for file in fs::read_dir(under(&source, "mods")?)? {
            let file = file?;
            let rel = file.file_name().into_string().unwrap();
            ensure!(segment(&rel));
            fs::copy(file.path(), under(&dest, &format!("mods/{rel}"))?)?;
        }
        let cancel = AtomicBool::new(false);
        let http = Http::new()?;
        assert!(library.ensure_descriptor(path, &http, &cancel).await?);
        let d = Descriptor::from_dir(&dest)?;
        assert_eq!(d.minecraft_version, "26.3");
        assert_eq!(d.loader.kind, "fabric");
        assert_eq!(d.loader.version.as_deref(), Some("0.20.1"));
        assert!(!library.ensure_descriptor(path, &http, &cancel).await?);
        Ok(())
    }
    #[test]
    fn managed_lanpack_558_import_and_reexport() -> Result<()> {
        let dir = qa()?;
        let local = Stage::new(&dir)?;
        let library = Library::new(&local.0)?;
        let catalog = catalog(&dir)?;
        let archive = dir.join("558.lanpack");
        let cancel = AtomicBool::new(false);
        let run = || {
            transfer::import(
                &library,
                &catalog,
                &archive,
                Some("Hide and Hunt"),
                &cancel,
                &|_| {},
            )
        };
        let name = run()?;
        assert_eq!(name, "Hide and Hunt (2)");
        assert_eq!(run()?, name);
        let rows: Vec<Value> = load(&dir.join("sync-baseline.json"), LIMIT)?;
        assert_eq!(rows[0]["hash"], library.pack_hash(&name, &cancel)?);
        let output = dir.join("rust.lanpack");
        if output.is_file() {
            fs::remove_file(&output)?;
        }
        transfer::export(&library, &catalog, &name, &output, &cancel, &|_| {})?;
        assert_eq!(transfer::inspect(&output)?, name);
        Ok(())
    }
    struct Links(Vec<PathBuf>);
    impl Drop for Links {
        fn drop(&mut self) {
            for p in &self.0 {
                if junction::exists(p).unwrap_or(false) {
                    let _ = junction::delete(p);
                }
            }
        }
    }
    #[tokio::test]
    async fn sync_live_and_repair() -> Result<()> {
        let dir = qa()?;
        let local = Stage::new(&dir)?;
        let library = Library::new(&local.0)?;
        let http = Http::new()?;
        let catalog = catalog(&dir)?;
        let cancel = AtomicBool::new(false);
        let rows: Vec<Value> = load(&dir.join("sync-baseline.json"), LIMIT)?;
        let mut links = Links(vec![]);
        for row in rows {
            let path = row["name"].as_str().unwrap();
            links.0.push(library.instance(path)?.join("saves"));
            let card = library.card(catalog.find(path).unwrap(), &http).await?;
            assert_eq!(card.name, path);
            assert_eq!(library.cached_card(catalog.find(path).unwrap())?.name, path);
            let pack = library
                .prepare(&catalog, path, &http, &|_| {}, &cancel)
                .await?;
            assert!(pack.warning.is_none());
            assert_eq!(row["hash"], pack.hash);
            assert_eq!(row["descriptor"], pack.descriptor.hash());
            assert_eq!(row["revision"], pack.revision.as_deref().unwrap());
            let root = pack.pack_dir.clone();
            let instance = pack.instance_dir.clone();
            assert!(junction::exists(instance.join("saves"))?);
            assert_eq!(library.pack_hash(path, &cancel)?, pack.hash);
            drop(pack);
            let personal = root.join("resourcepacks/Личный архив.zip");
            fs::write(&personal, b"player bytes")?;
            let damaged = root.join("config/log4j2.xml");
            let original = read(&damaged, LIMIT)?;
            fs::write(&damaged, vec![0u8; original.len()])?;
            fs::write(root.join(PENDING), b"{}")?;
            assert!(library.pack_hash(path, &cancel).is_err());
            let repaired = library
                .prepare(&catalog, path, &http, &|_| {}, &cancel)
                .await?;
            assert!(repaired.warning.is_none());
            assert_eq!(row["hash"], repaired.hash);
            assert_eq!(fs::read(damaged)?, original);
            assert_eq!(fs::read(personal)?, b"player bytes");
            assert_eq!(
                fs::read(instance.join("resourcepacks/Личный архив.zip"))?,
                b"player bytes"
            );
            drop(repaired);
            let current = AtomicBool::new(false);
            let unchanged = |p: Progress| {
                if p.message == "Сборка актуальна" && p.fraction == Some(1.) {
                    current.store(true, Ordering::Relaxed);
                }
            };
            let state = under(&root, RECEIPT)?;
            let timestamp = state.metadata()?.modified()?;
            let again = library
                .prepare(&catalog, path, &http, &unchanged, &cancel)
                .await?;
            assert!(again.warning.is_none());
            assert_eq!(row["hash"], again.hash);
            assert!(current.load(Ordering::Relaxed));
            assert_eq!(state.metadata()?.modified()?, timestamp);
        }
        Ok(())
    }
}
