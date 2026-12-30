//! Explicit local QA only. The source tree is never an execution or staging root.
#[cfg(ai_cache_qa)]
mod ollama;
use super::*;
use std::{
    io::Seek,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES, SetFileTime,
    },
};

fn times(m: &fs::Metadata) -> (u64, u64, u64, u64) {
    (
        m.creation_time(),
        m.last_write_time(),
        m.last_access_time(),
        m.len(),
    )
}

pub(crate) fn verified_copy(source: &Path, dest: &Path, expected: u64, hash: &str) -> Result<bool> {
    let before = fs::symlink_metadata(source)?;
    ensure!(
        before.len() == expected
            && before.is_file()
            && before.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    );
    // FILE_WRITE_ATTRIBUTES permits the documented per-handle no-atime
    // sentinel. No content-write permission, deletion or replacement is requested.
    let mut file = File::options()
        .access_mode(FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ)
        .open(source)?;
    let disable = FILETIME {
        dwLowDateTime: u32::MAX,
        dwHighDateTime: u32::MAX,
    };
    // SAFETY: valid owned handle and constant access sentinel. No timestamps
    // are supplied for creation or modification. Refuse to read on failure.
    ensure!(
        unsafe {
            SetFileTime(
                file.as_raw_handle(),
                std::ptr::null(),
                &disable,
                std::ptr::null(),
            )
        } != 0,
        "Не удалось защитить время доступа"
    );
    ensure!(file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0);
    // Verify before copying. User-modified bytes must not enter the test tree.
    let digest = copy_checked(
        &mut file,
        std::io::sink(),
        expected,
        &AtomicBool::new(false),
    )?;
    assert_eq!(times(&before), times(&fs::symlink_metadata(source)?));
    if !eq(&digest, hash) {
        return Ok(false);
    }
    file.rewind()?;
    fs::create_dir_all(dest.parent().unwrap())?;
    let actual = copy_checked(
        file,
        File::create_new(dest)?,
        expected,
        &AtomicBool::new(false),
    )?;
    assert_eq!(times(&before), times(&fs::symlink_metadata(source)?));
    ensure!(eq(&actual, hash) && eq(&hash_file(dest)?, hash));
    Ok(true)
}

#[cfg(matrix_qa)]
pub(crate) fn copy_models(plan: &Plan, source: &Path, mc: &Path) -> Result<u64> {
    let sum: u64 = plan.files.iter().map(|item| item.size).sum();
    ensure!(sum == 2_960_751_580);
    for item in &plan.files {
        let src = safe_join(source, item.path.strip_prefix(mc)?)?;
        ensure!(verified_copy(&src, &item.path, item.size, &item.sha)?);
    }
    ensure!(plan.pending()? == 0);
    Ok(sum)
}

#[cfg(ai_cache_qa)]
#[tokio::test]
async fn isolated_install_does_not_fetch_or_execute_models() -> Result<()> {
    use std::time::Instant;
    let copy_input = |source: &Path, dest: &Path, expected: u64, hash: &str| -> Result<()> {
        ensure!(verified_copy(source, dest, expected, hash)?);
        Ok(())
    };
    ensure!(
        !cfg!(debug_assertions),
        "Use the release profile for this multi-GiB test."
    );
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let dir = under(project, "artifacts/agent-runs/rust-migration/packs")?;
    ensure!(dir.parent().unwrap().join("RUN.json").is_file());
    ensure!(dir == std::path::absolute(std::env::var_os("LM_PACK_QA_ROOT").context("QA root")?)?);
    let source = under(project, "Minecraft")?;
    ensure!(
        source
            == std::path::absolute(std::env::var_os("LM_PACK_AI_SOURCE").context("AI fixture")?)?
    );
    free_space(&dir, 7 << 30)?;
    let local = Stage::new(&dir)?;
    let _cleanup = local.0.clone();
    let library = Library::new(&local.0)?;
    let path = "All the Mods 9 Modified";
    let root = library.pack(path)?;
    let instance = library.instance(path)?;
    let source_pack = under(&source, &format!("Packs/{path}"))?;
    let raw = read(&under(&dir, "2.json")?, LIMIT)?;
    assert_eq!(
        sha(&raw),
        "eaf055d2e0c88bf0acf96ca681eedc54524921365cef2b23f5e70e74305bba0b"
    );
    let manifest = Manifest::decode(&raw)?;
    let asset = manifest
        .assets
        .iter()
        .find(|a| contains(&a.covers, LOCAL))
        .context("Local metadata")?;
    let zip = under(&dir, "ai-metadata.zip")?;
    assert_eq!(asset.sha256, hash_file(&zip)?);
    let entries: HashMap<_, _> = manifest
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    let cancel = AtomicBool::new(false);
    sync::unpack(&zip, &root, asset, &entries, &cancel)?;
    let mut plan = Plan::read(&library, &manifest.files, &root, None)?.context("AI settings")?;
    assert_eq!(plan.pending()?, 2960751580);
    assert_eq!(plan.files.len(), 6);
    let total = Instant::now();
    let mut originals = Vec::new();
    for item in &mut plan.files {
        let file = safe_join(&source, item.path.strip_prefix(&library.minecraft)?)?;
        originals.push((file.clone(), times(&fs::symlink_metadata(&file)?)));
        copy_input(&file, &item.path, item.size, &item.sha)?;
        item.url.clear(); // Test must fail before any outbound request on a miss.
    }
    let model = safe_join(&source, plan.manifest.strip_prefix(&library.minecraft)?)?;
    originals.push((model.clone(), times(&fs::symlink_metadata(&model)?)));
    copy_input(
        &model,
        &plan.manifest,
        plan.bytes.len() as u64,
        &sha(&plan.bytes),
    )?;
    for rel in [&plan.requirements.mod_path[..], DESCRIPTOR] {
        let file = under(&source_pack, rel)?;
        originals.push((file.clone(), times(&fs::symlink_metadata(&file)?)));
        let spec = entries[rel];
        copy_input(&file, &under(&root, rel)?, spec.size_bytes, &spec.sha256)?;
    }
    let rel = &plan.requirements.mod_path;
    let jar = under(&instance, rel)?;
    fs::create_dir_all(jar.parent().unwrap())?;
    fs::copy(under(&root, rel)?, &jar)?;
    assert_eq!(hash_file(&jar)?, plan.requirements.mod_sha256);
    let descriptor = Descriptor::from_dir(&root)?;
    println!(
        "AI verified input bytes={} copy+SHA={:.2}s",
        originals.iter().map(|(_, t)| t.3).sum::<u64>(),
        total.elapsed().as_secs_f64()
    );
    let http = Http::new()?;
    let no_network = |_: u64| panic!("Unexpected AI download");
    let unchanged = plan
        .files
        .iter()
        .map(|f| Ok((f.path.clone(), times(&f.path.metadata()?).1)))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(plan.pending()?, 0);
    plan.ensure(&http, &cancel, &no_network).await?;
    let home = library.dir("Personal/Home")?;
    let executable = under(&home, &format!("{}/current/ollama.exe", plan.install))?;
    let receipt = plan.manifest.clone();
    let receipt_time = receipt.metadata()?.modified()?;
    let pack = PreparedPack {
        pack_dir: root,
        instance_dir: instance.clone(),
        descriptor,
        revision: Some(manifest.revision),
        source: None,
        warning: None,
        ai: Some(plan),
        hash: String::new(),
        _lease: Arc::new(library.lease(path)?),
    };
    assert_eq!(pack.reserve_memory_mb(), 3072);
    let mut stamp = None;
    for n in 1..=2 {
        let t = Instant::now();
        let env = pack.prepare_ai(&home)?;
        assert_eq!(env.len(), 5);
        assert_eq!(env["OLLAMA_NO_CLOUD"], "true");
        assert_eq!(env["OLLAMA_NUM_PARALLEL"], "1");
        assert_eq!(env["OLLAMA_MAX_LOADED_MODELS"], "1");
        assert_eq!(
            Path::new(&env["OLLAMA_MODELS"]),
            library.dir("Launcher/LocalAI/models")?
        );
        let host = env["OLLAMA_HOST"].parse::<std::net::SocketAddr>()?;
        assert!(host.ip().is_loopback() && host.port() > 0);
        let context: Value = load(
            &under(&instance, "launcher-runtime/launch-context.json")?,
            65536,
        )?;
        assert_eq!(
            context,
            json!({"schemaVersion":1,"values":{"localAi.endpoint":format!("http://{host}")}})
        );
        let this = executable.metadata()?.modified()?;
        if let Some(before) = stamp {
            assert_eq!(before, this);
        }
        stamp = Some(this);
        assert_eq!(receipt.metadata()?.modified()?, receipt_time);
        for (file, t) in &unchanged {
            assert_eq!(times(&file.metadata()?).1, *t);
        }
        println!(
            "AI pass={n} no network, context+environment ok, elapsed={:.2}s",
            t.elapsed().as_secs_f64()
        );
    }
    let current = executable.parent().unwrap();
    let paths = walk(current, |_| true)?;
    let bytes = paths
        .iter()
        .map(|f| Ok(under(current, f)?.metadata()?.len()))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .sum::<u64>();
    assert_eq!(bytes, 2248771599);
    let plan = pack.ai.as_ref().unwrap();
    let small = plan.files.iter().min_by_key(|f| f.size).unwrap();
    fs::write(&small.path, vec![0; small.size as usize])?;
    assert!(!small.valid()?);
    assert_eq!(plan.pending()?, small.size);
    for (file, old) in &originals {
        assert_eq!(times(&fs::symlink_metadata(file)?), *old);
    }
    println!(
        "AI copied originals={}, verified deployed files={}, deployed bytes={bytes}, damaged blob={} rejected, total={:.2}s",
        originals.len(),
        paths.len(),
        small.size,
        total.elapsed().as_secs_f64()
    );
    drop(pack);
    drop(local);
    assert!(!_cleanup.exists());
    Ok(())
}
