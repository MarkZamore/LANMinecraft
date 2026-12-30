//! Small independent rerun after changing the ZIP dependency. The cache is
//! read-only. All fetched archives are verified before reaching the parser.
use super::*;

fn invoke_558(dll: &Path, stage: &Stage, mode: &str) -> Result<()> {
    let output = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("qa/Compare-Lanpack.ps1"))
        .arg(dll)
        .arg(&stage.0)
        .arg(mode)
        .env("TEMP", &stage.0)
        .env("TMP", &stage.0)
        .output()?;
    let result = String::from_utf8_lossy(&output.stdout);
    ensure!(
        output.status.success() && result.contains("PASS"),
        "{result} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{result}");
    Ok(())
}

#[test]
fn round_trip_558() -> Result<()> {
    ensure!(std::env::var("LM_PACK_MATRIX")? == "lanpack");
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let run = under(project, "artifacts/agent-runs/rust-migration")?;
    let root = under(&run, "packs")?;
    ensure!(
        under(&run, "RUN.json")?.is_file()
            && root == std::path::absolute(std::env::var_os("LM_PACK_QA_ROOT").unwrap())?
    );
    let dll = PathBuf::from(std::env::var_os("LM_PACK_DLL").context("Missing DLL 558")?);
    ensure!(safe_join(&run, dll.strip_prefix(&run)?)? == dll);
    let snapshot = Library::new(under(&run, "Лаунчер Rust")?)?;
    let catalog = snapshot.cached_catalog()?;
    let name = "Hide and Hunt";
    let key = sha(catalog.find(name).unwrap().source.key().as_bytes());
    let cache: Value = load(&snapshot.library(&format!("Launch/{key}.json"))?, LIMIT)?;
    let raw = cache["manifest"].as_str().unwrap().as_bytes();
    ensure!(sha(raw) == "c6156684985e647d786093f9dc381564615c6f2d1d83299bd9dca38bdfb52b9b");
    let manifest = Manifest::decode(raw)?;
    let stage = Stage::new(&root)?;
    let source = Library::new(stage.0.join("Export"))?;
    let dest = source.pack(name)?;
    let mut receipt = Receipt {
        schema_version: 1,
        revision: manifest.revision,
        has_complete_launcher_paths: true,
        ..Default::default()
    };
    for file in &manifest.files {
        let target = under(&dest, &file.path)?;
        for parent in ["LocalSources", "Minecraft/Packs"] {
            let path = under(project, &format!("{parent}/{name}/{}", file.path))?;
            if ordinary(&path)?
                && path.metadata()?.len() == file.size_bytes
                && ai::cache_qa::verified_copy(&path, &target, file.size_bytes, &file.sha256)?
            {
                break;
            }
        }
        ensure!(file.matches(&dest)?);
        receipt
            .files
            .insert(file.path.clone(), Stamp::for_file(&target)?);
    }
    save(&under(&dest, RECEIPT)?, &receipt)?;
    invoke_558(&dll, &stage, "Export")?;
    let lib = Library::new(stage.0.join("Проверка Rust"))?;
    let from = under(&stage.0, "558.lanpack")?;
    let to = under(&stage.0, "rust.lanpack")?;
    let cancel = AtomicBool::new(false);
    let receive = || transfer::import(&lib, &catalog, &from, Some(name), &cancel, &|_| {});
    let imported = receive()?;
    ensure!(imported == "Hide and Hunt (2)" && receive()? == imported);
    ensure!(
        lib.pack_hash(&imported, &cancel)?
            == "478886982531b3079f7a2100a3ba8e4619f63cb7b28de5285faf16525570343e"
    );
    transfer::export(&lib, &catalog, &imported, &to, &cancel, &|_| {})?;
    ensure!(transfer::inspect(&to)? == imported);
    invoke_558(&dll, &stage, "Import")?;
    println!(
        "ARCHIVES 558={} rust={}",
        from.metadata()?.len(),
        to.metadata()?.len()
    );
    let path = stage.0.clone();
    drop(stage);
    ensure!(!path.exists());
    Ok(())
}

#[test]
fn personal_metadata() -> Result<()> {
    ensure!(std::env::var("LM_PACK_MATRIX")? == "metadata");
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let run = under(project, "artifacts/agent-runs/rust-migration")?;
    let root = under(&run, "packs")?;
    ensure!(under(&run, "RUN.json")?.is_file());
    ensure!(root == std::path::absolute(std::env::var_os("LM_PACK_QA_ROOT").unwrap())?);
    let dll = PathBuf::from(std::env::var_os("LM_PACK_DLL").context("Missing DLL 558")?);
    ensure!(safe_join(&run, dll.strip_prefix(&run)?)? == dll);
    let stage = Stage::new(&root)?;
    let snapshot = Library::new(under(&run, "Лаунчер Rust")?)?;
    let catalog = snapshot.cached_catalog()?;
    let stub = "kubejsarsnouveau-1.3.2.jar";
    let corrupt = r#"{"pack":{"pack_format":${pack_format_number}}}"#;
    for (case, name, data, broken) in [
        ("broken", stub, corrupt, true),
        (
            "description",
            stub,
            r#"{"pack":{"description":"${mod_id}","pack_format":34}}"#,
            false,
        ),
        (
            "valid",
            stub,
            r#"{"pack":{"description":"valid","pack_format":34}}"#,
            false,
        ),
        ("other", "different.jar", corrupt, true),
    ] {
        let path = under(&stage.0, &format!("{case}/mods/{name}"))?;
        fs::create_dir_all(path.parent().unwrap())?;
        let mut jar = zip::ZipWriter::new(File::create_new(&path)?);
        jar.start_file("pack.mcmeta", zip::write::SimpleFileOptions::default())?;
        jar.write_all(data.as_bytes())?;
        drop(jar.finish()?);
        let hash = hash_file(&path)?;
        ensure!(snapshot.metadata.check(&path, name, &hash).is_err() == broken);
        ensure!(hash == hash_file(&path)?);
        println!("RUST {case} blocked={broken}");
    }
    invoke_558(&dll, &stage, "Metadata")?;
    let mut proof = vec![];
    let mut samples = vec![];
    for entry in &catalog.packs {
        let key = sha(entry.source.key().as_bytes());
        let cache: Value = load(&snapshot.library(&format!("Launch/{key}.json"))?, LIMIT)?;
        let raw = cache["manifest"]
            .as_str()
            .context("Missing snapshot")?
            .as_bytes();
        proof.push(format!("{} {}", entry.id, sha(raw)));
        let dir = under(project, &format!("LocalSources/{}", entry.relative_path))?;
        for f in Manifest::decode(raw)?.files {
            if f.path.starts_with("mods/")
                && f.path.ends_with(".jar")
                && f.path.matches('/').count() == 1
            {
                samples.push((under(&dir, &f.path)?, f));
            }
        }
    }
    proof.sort();
    ensure!(
        sha(proof.join("\n").as_bytes())
            == "fe8c171afc12ac1b9b5afdd4c4f5859b2d6601b22cbc1bb605cce02cf24751f2"
    );
    let mut examined = 0;
    let mut with_metadata = 0;
    let mut bytes = 0;
    let mut unique = HashSet::new();
    let file = under(&stage.0, "sample.jar")?;
    for (src, f) in samples {
        if !ordinary(&src)? || src.metadata()?.len() != f.size_bytes || f.size_bytes > 128 << 20 {
            continue;
        }
        if !ai::cache_qa::verified_copy(&src, &file, f.size_bytes, &f.sha256)? {
            continue;
        }
        bytes += f.size_bytes;
        let mut zip = zip::ZipArchive::new(std::io::BufReader::new(File::open(&file)?))?;
        if zip.by_name("pack.mcmeta").is_ok() {
            with_metadata += 1;
        }
        ensure!(metadata::inspect(&mut zip) == Some(false), "{}", f.path);
        drop(zip);
        snapshot.metadata.check(&file, "sample.jar", &f.sha256)?;
        unique.insert(f.sha256);
        fs::remove_file(&file)?;
        examined += 1;
    }
    println!(
        "LOCAL entries={examined} unique={} metadata={with_metadata} bytes={bytes}",
        unique.len()
    );
    ensure!(examined > 0 && with_metadata > 0);
    let path = stage.0.clone();
    drop(stage);
    ensure!(!path.exists());
    Ok(())
}

#[tokio::test]
async fn verify_archives() -> Result<()> {
    ensure!(std::env::var("LM_PACK_MATRIX")? == "archives");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let run = under(dir, "artifacts/agent-runs/rust-migration")?;
    let root = under(&run, "packs")?;
    ensure!(under(&run, "RUN.json")?.is_file());
    ensure!(std::path::absolute(std::env::var_os("LM_PACK_QA_ROOT").unwrap())? == root);
    let lib = Library::new(under(&run, "Лаунчер Rust")?)?;
    let catalog = lib.cached_catalog()?;
    ensure!(catalog.packs.len() == 25);
    let mut proof = vec![];
    let mut snapshots = Vec::new();
    for e in &catalog.packs {
        ensure!(e.source.owner == "MarkZamore" && e.source.tag == "pack-latest");
        let card = lib.cached_card(e)?;
        ensure!(!card.preview.is_empty());
        let key = sha(e.source.key().as_bytes());
        let cache: Value = load(&lib.library(&format!("{key}.json"))?, 3 * LIMIT)?;
        let raw = cache["manifest"]
            .as_str()
            .context("No manifest")?
            .as_bytes()
            .to_vec();
        proof.push(format!("{} {}", e.id, sha(&raw)));
        snapshots.push((e, Manifest::decode(&raw)?, raw));
    }
    proof.sort();
    ensure!(
        sha(proof.join("\n").as_bytes())
            == "fe8c171afc12ac1b9b5afdd4c4f5859b2d6601b22cbc1bb605cce02cf24751f2"
    );
    let cancel = AtomicBool::new(false);
    let stage = Stage::new(&root)?;
    let http = Http::new()?;
    let mut fixture = Replies {
        bytes: HashMap::new(),
        n: 0.into(),
        total: 0.into(),
        delay: Duration::ZERO,
    };
    let mut rows = vec![];
    let mut bytes = 0;
    let mut archives = 0;
    let mut files = 0;
    for (entry, m, raw) in snapshots {
        let expected = match entry.id.as_str() {
            "minecraft-11" => Some((
                "478886982531b3079f7a2100a3ba8e4619f63cb7b28de5285faf16525570343e",
                "a4d8485d33875a4f4eac9ce4496fae4cac3043371cf31b964ccb680964360101",
            )),
            "minecraft-3" => Some((
                "0ba868a6afcc5160de6e236b19e13fcbf33b44efe825cf55267545bbb79edc53",
                "c0619cc6286933ae1d48c588c6eef26aed215e958c40c0dbfd17cbaacbb4808e",
            )),
            _ => None,
        };
        if let Some((hash, descriptor)) = expected {
            rows.push(json!({"name":entry.relative_path,"revision":m.revision,"hash":hash,"descriptor":descriptor}));
            fixture
                .bytes
                .insert(entry.source.url("pack-manifest.json")?, Arc::new(raw));
        }
        let group = under(&stage.0, &entry.id)?;
        let unpack = under(&group, "payload")?;
        let index: HashMap<_, _> = m.files.iter().map(|f| (f.path.as_str(), f)).collect();
        let mut checked = 0;
        for a in &m.assets {
            if expected.is_none()
                && (a.kind != "zipRoot" || !a.covers.iter().any(|p| p.starts_with("launcher/")))
            {
                continue;
            }
            bytes += a.size_bytes;
            ensure!(bytes <= 14_000_000);
            let local = under(&group, &a.name)?;
            let url = entry.source.url(&a.name)?;
            http.download(
                &url,
                &local,
                Some(a.size_bytes),
                Some(&a.sha256),
                &cancel,
                &|_| {},
            )
            .await?;
            if expected.is_some() {
                fixture.bytes.insert(url, Arc::new(read(&local, LIMIT)?));
            }
            if a.kind == "zipRoot" {
                sync::unpack(&local, &unpack, a, &index, &cancel)?;
                for path in &a.covers {
                    ensure!(index[path.as_str()].matches(&unpack)?);
                }
                files += a.covers.len();
                archives += 1;
                checked += 1;
            }
        }
        ensure!(checked > 0);
    }
    ensure!(archives == 42 && files == 103 && bytes == 13_121_896 && rows.len() == 2);
    println!("ZIP cards=25 archives={archives} files={files} bytes={bytes}");
    compare_in(stage.0.clone(), catalog, rows, fixture).await?;
    let path = stage.0.clone();
    drop(stage);
    ensure!(!path.exists());
    Ok(())
}
