use super::*;

fn file(path: &str, size_bytes: u64) -> PackFile {
    PackFile {
        path: path.into(),
        size_bytes,
        sha256: sha(path.as_bytes()),
    }
}

#[test]
fn published_sizes_and_nested_mod_fallback() -> Result<()> {
    let files = [
        file("mods/create.jar", 20_000_000),
        file("MODS\\sub\\sodium.JAR", 2_000_000),
        file("mods/notes.txt", 900),
        file("config/config.json", 4000),
        file("resourcepacks/pretty.zip", 8_000_000),
        file("shaderpacks/shiny.zip", 1_000_000),
        file("minecraft-client.jar", 26_000_000),
    ];
    for (declared, expected) in [(None, 2), (Some(1), 2), (Some(287), 287)] {
        let preview = published(&files, Some("1.21.1"), declared)?.unwrap();
        assert_eq!(preview.mod_count, expected);
        assert_eq!(preview.mod_bytes, 22_000_000);
        assert_eq!(preview.asset_bytes, 9_000_000);
        assert_eq!(preview.minecraft_version, "1.21.1");
        assert_eq!(preview.ai_reserve_mb, 0);
    }
    assert!(published(&files[2..], None, Some(3))?.is_none());
    Ok(())
}

#[test]
fn metadata_sources_are_bounded_before_download() -> Result<()> {
    let local = Stage::new(std::env::current_exe()?.parent().unwrap())?;
    let root = local.0.join("not-installed");
    let ai = file("launcher/local-ai.json", 300);
    let recipe = file("launcher/recipe.json", 200);
    let jar = file("mods/main.jar", 8_000_000);
    let raw = json!({
        "schemaVersion":1, "files":[ai,recipe,jar], "assets":[
            {"name":"launcher.zip","kind":"zipRoot","sizeBytes":500,
             "sha256":sha(b"zip"),"covers":[ai.path,recipe.path]},
            {"name":"mod.jar","kind":"jar","sizeBytes":jar.size_bytes,
             "sha256":jar.sha256,"covers":[jar.path]}
        ]
    });
    let mut manifest = Manifest::decode(&serde_json::to_vec(&raw)?)?;
    let selected = metadata_assets(&manifest, &root)?;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "launcher.zip");
    manifest.assets[0].size_bytes = LIMIT + 1;
    assert!(metadata_assets(&manifest, &root).is_err());
    manifest.assets[0].size_bytes = 500;
    manifest.files[0].size_bytes = LIMIT;
    assert!(metadata_assets(&manifest, &root).is_err());
    manifest.files[0].size_bytes = 300;
    manifest.assets[0].covers.push(jar.path);
    assert!(metadata_assets(&manifest, &root).is_err());
    assert!(!root.exists());
    Ok(())
}

#[test]
fn deferred_metadata_checks_archive_and_file_integrity_without_staging() -> Result<()> {
    let path = "launcher/local-ai.json";
    let data = b"{}";
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file(path, zip::write::SimpleFileOptions::default())?;
    zip.write_all(data)?;
    let bytes = zip.finish()?.into_inner();
    let raw = json!({
        "schemaVersion":1, "files":[{"path":path,"sizeBytes":data.len(),"sha256":sha(data)}],
        "assets":[{"name":"launcher.zip","kind":"zipRoot","sizeBytes":bytes.len(),
                   "sha256":sha(&bytes),"covers":[path]}]
    });
    let mut manifest = Manifest::decode(&serde_json::to_vec(&raw)?)?;
    let cancel = AtomicBool::new(false);
    let extract = |m: &Manifest, archive: Vec<u8>| -> Result<_> {
        let mut out = HashMap::new();
        unpack_metadata(m, &m.assets[0], archive, &mut out, &cancel)?;
        Ok(out)
    };
    assert_eq!(extract(&manifest, bytes.clone())?[path], data);
    assert!(extract(&manifest, vec![0; bytes.len()]).is_err());
    manifest.files[0].sha256 = sha(b"invalid");
    assert!(extract(&manifest, bytes).is_err());
    Ok(())
}

#[tokio::test]
async fn cancellation_and_missing_source_leave_no_installation() -> Result<()> {
    let local = Stage::new(std::env::current_exe()?.parent().unwrap())?;
    let library = Library::new(&local.0)?;
    let catalog = Catalog::seed()?;
    let http = Http::new()?;
    let stop = AtomicBool::new(true);
    assert!(
        library
            .preview_memory(&catalog, &catalog.packs[0].relative_path, &http, &stop)
            .await
            .is_err()
    );
    stop.store(false, Ordering::Release);
    assert!(
        library
            .preview_memory(&catalog, "Моя локальная сборка", &http, &stop)
            .await?
            .is_none()
    );
    assert!(!library.dir("Packs")?.exists());
    Ok(())
}

#[cfg(reference_qa)]
#[tokio::test]
async fn reference_profiles_only_fetch_declared_launcher_metadata() -> Result<()> {
    let dir = fs::canonicalize(std::env::var("LM_PACK_QA_ROOT")?)?;
    ensure!(dir.ends_with("artifacts/agent-runs/rust-migration/packs"));
    let local = Stage::new(&dir)?;
    let library = Library::new(&local.0)?;
    let catalog = Catalog::parse(&read(&dir.join("catalog.json"), LIMIT)?)?;
    let http = Http::new()?;
    let stop = AtomicBool::new(false);
    let mut profiles = vec![];
    for (i, entry) in catalog.packs.iter().enumerate() {
        let manifest = Manifest::decode(&read(&dir.join(format!("{i}.json")), LIMIT)?)?;
        let job = sync::Job {
            source: &entry.source,
            http: &http,
            cancel: &stop,
            progress: &|_| {},
        };
        let root = library.pack(&entry.relative_path)?;
        let mut assets = HashMap::new();
        let ai = manifest
            .files
            .iter()
            .any(|f| f.path == "launcher/local-ai.json");
        if ai {
            let names = metadata_assets(&manifest, &root)?;
            assert_eq!(names.len(), 1);
            let zip = read(&dir.join("ai-metadata.zip"), LIMIT)?;
            assets.insert(entry.source.url(&names[0].name)?, Arc::new(zip));
        }
        let (result, requests) =
            replay::with_responses(assets.clone(), library.weigh(&manifest, &root, &job)).await;
        let p = result?.context("Нет весов сборки")?;
        assert_eq!(requests, u64::from(ai));
        assert_eq!(p.ai_reserve_mb, if ai { 3072 } else { 0 });
        profiles.push(format!(
            "{i}|{}|{}|{}|{}|{}",
            p.minecraft_version, p.mod_count, p.mod_bytes, p.asset_bytes, p.ai_reserve_mb
        ));
        if ai {
            // Keep the archive unchanged and alter only the declared mod binding.
            let mut invalid = manifest.clone();
            for file in &mut invalid.files {
                if file.path.starts_with("mods/") {
                    file.sha256 = sha(b"wrong mod");
                }
            }
            let (result, _) =
                replay::with_responses(assets, library.weigh(&invalid, &root, &job)).await;
            assert!(result.is_err());
        }
    }
    let checksum = sha(profiles.join("\n").as_bytes());
    if let Ok(expected) = std::env::var("LM_MEMORY_DIGEST") {
        assert_eq!(checksum, expected);
    }
    println!("Profiles: {} SHA256={checksum}", profiles.len());
    assert!(!library.dir("Packs")?.exists());
    assert!(!library.dir("Launcher/LocalAI")?.exists());
    assert_eq!(fs::read_dir(library.dir("Personal/Temp")?)?.count(), 0);
    Ok(())
}
