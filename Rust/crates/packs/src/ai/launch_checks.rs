//! Small offline fixtures exercise the real recipe, context and instance contracts.
use super::*;
use zip::{ZipWriter, write::SimpleFileOptions};

fn archive(name: &str, contents: &[u8]) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file(name, SimpleFileOptions::default())?;
    zip.write_all(contents)?;
    Ok(zip.finish()?.into_inner())
}

fn fixture() -> Result<(Stage, Library, PreparedPack)> {
    let exe = std::env::current_exe()?;
    let stage = Stage::new(exe.parent().unwrap())?;
    let library = Library::new(&stage.0)?;
    let root = library.pack("Test")?;
    write_atomic(
        &root.join(DESCRIPTOR),
        br#"{"schemaVersion":1,"minecraftVersion":"1.20.1","loader":{"type":"vanilla"}}"#,
    )?;
    let pack = PreparedPack {
        descriptor: Descriptor::from_dir(&root)?,
        pack_dir: root,
        instance_dir: library.instance("Test")?,
        revision: None,
        source: None,
        warning: None,
        ai: None,
        hash: String::new(),
        _lease: Arc::new(library.lease("Test")?),
    };
    Ok((stage, library, pack))
}

#[test]
fn instance_preserves_pack_logging_and_private_context() -> Result<()> {
    struct SavesLink(PathBuf);
    impl Drop for SavesLink {
        fn drop(&mut self) {
            if directory_link(&self.0) {
                let _ = fs::remove_dir(&self.0);
            }
        }
    }
    let (_stage, lib, pack) = fixture()?;
    let _link = SavesLink(pack.instance_dir.join("saves"));
    let prepare = || lib.prepare_instance("Test", &pack.descriptor, None, &AtomicBool::new(false));
    let game = prepare()?;
    let xml = "config/log4j2.xml";
    assert!(!game.join(xml).exists());
    let original = b"\xef\xbb\xbf<Configuration status=\"WARN\"/>\r\n";
    write_atomic(&pack.pack_dir.join(xml), original)?;
    write_atomic(
        &game.join("launcher-runtime/launch-context.json"),
        b"private",
    )?;
    write_atomic(
        &pack.pack_dir.join("launcher-runtime/launch-context.json"),
        b"foreign",
    )?;
    prepare()?;
    for folder in [&game, &pack.pack_dir] {
        assert_eq!(fs::read(folder.join(xml))?, original);
    }
    assert_eq!(
        fs::read(game.join("launcher-runtime/launch-context.json"))?,
        b"private"
    );
    Ok(())
}

#[test]
fn launch_context_refuses_missing_bindings_and_malformed_descriptors() -> Result<()> {
    let (_stage, lib, pack) = fixture()?;
    let home = lib.dir("Personal/Home")?;
    let target = pack
        .instance_dir
        .join("launcher-runtime/launch-context.json");
    let descriptor = pack.pack_dir.join(CONTEXT);
    for bytes in [
        b"{".to_vec(),
        vec![b' '; 65537],
        br#"{"schemaVersion":1,"requests":["localAi.endpoint"]}"#.to_vec(),
        br#"{"schemaVersion":1,"requests":["../unsafe"]}"#.to_vec(),
    ] {
        write_atomic(&descriptor, &bytes)?;
        assert!(pack.prepare_ai(&home).is_err());
        assert!(!target.exists());
    }
    fs::remove_file(descriptor)?;
    write_atomic(&target, b"stale")?;
    write_atomic(&target.with_file_name("keep"), b"user")?;
    assert!(pack.prepare_ai(&home)?.is_empty());
    assert!(!target.exists());
    assert_eq!(fs::read(target.with_file_name("keep"))?, b"user");
    Ok(())
}

#[test]
fn pinned_ai_plan_repairs_cached_runtime_and_revalidates_inputs_before_binding() -> Result<()> {
    let (_stage, lib, mut pack) = fixture()?;
    let home = lib.dir("Personal/Home")?;
    let jar = archive("META-INF/mods.toml", b"[[mods]]\nmodId=\"fixture\"\n")?;
    let runtime = archive("ollama.exe", b"test")?;
    let config = b"config";
    let model = b"layer";
    let manifest = serde_json::to_vec(&json!({"schemaVersion":2,
        "config":{"size":config.len(),"digest":format!("sha256:{}",sha(config))},
        "layers":[{"size":model.len(),"digest":format!("sha256:{}",sha(model))}]}))?;
    let recipe = serde_json::to_vec(&json!({"schemaVersion":1,"provider":"ollama",
        "runtime":{"version":"1.0","archiveUrl":"https://example.invalid/qa.zip",
            "sizeBytes":runtime.len(),"sha256":sha(&runtime),"installDirectory":"qa-runtime"},
        "model":{"reference":"qa:test","registryUrl":"https://example.invalid/",
            "manifestSha256":sha(&manifest),"manifestBase64":STANDARD.encode(&manifest)}}))?;
    let descriptor = serde_json::to_vec(
        &json!({"schemaVersion":1,"provider":"ollama","model":"qa:test",
        "modId":"fixture","modPath":"mods/test.jar","modSha256":sha(&jar),"reserveMemoryMb":1024,
        "recipeFile":"launcher/recipe.json","recipeSha256":sha(&recipe)}),
    )?;
    let mut files = Vec::new();
    for (path, data) in [
        (LOCAL, &descriptor),
        ("launcher/recipe.json", &recipe),
        ("mods/test.jar", &jar),
    ] {
        write_atomic(&pack.pack_dir.join(path), data)?;
        files.push(PackFile {
            path: path.into(),
            size_bytes: data.len() as u64,
            sha256: sha(data),
        });
    }
    write_atomic(&pack.instance_dir.join("mods/test.jar"), &jar)?;
    let custom = pack.instance_dir.join("config/private.toml");
    write_atomic(&custom, b"retain=true")?;
    save(
        &pack.pack_dir.join(CONTEXT),
        &json!({"schemaVersion":1,"requests":["localAi.endpoint"]}),
    )?;
    let plan = Plan::read(&lib, &files, &pack.pack_dir, None)?.unwrap();
    assert_eq!(
        plan.pending()?,
        (runtime.len() + config.len() + model.len()) as u64
    );
    for (item, bytes) in
        plan.files
            .iter()
            .zip([runtime.as_slice(), config.as_slice(), model.as_slice()])
    {
        write_atomic(&item.path, bytes)?;
    }
    assert_eq!(plan.pending()?, 0);
    pack.ai = Some(plan);
    assert_eq!(pack.reserve_memory_mb(), 1024);
    let context = pack
        .instance_dir
        .join("launcher-runtime/launch-context.json");
    let installed = home.join("qa-runtime/current/ollama.exe");
    for _ in 0..2 {
        let env = pack.prepare_ai(&home)?;
        let address = env["OLLAMA_HOST"].parse::<std::net::SocketAddr>()?;
        assert!(address.ip().is_loopback() && address.port() != 0);
        assert_eq!(env["OLLAMA_NO_CLOUD"], "true");
        assert_eq!(
            load::<Value>(&context, 65536)?,
            json!({"schemaVersion":1,"values":{"localAi.endpoint":format!("http://{address}")}})
        );
        assert_eq!(fs::read(&installed)?, b"test");
        assert_eq!(fs::read(&custom)?, b"retain=true");
        fs::write(&installed, b"bad!")?;
    }
    let previous = fs::read(&context)?;
    for (path, bytes) in [
        (LOCAL, &descriptor),
        ("launcher/recipe.json", &recipe),
        ("mods/test.jar", &jar),
    ] {
        let file = pack.pack_dir.join(path);
        fs::write(&file, b"changed")?;
        assert!(pack.prepare_ai(&home).is_err());
        assert!(Plan::read(&lib, &files, &pack.pack_dir, None).is_err() || path == "mods/test.jar");
        assert_eq!(fs::read(&context)?, previous);
        fs::write(&file, bytes)?;
    }
    Ok(())
}
