//! Explicit live QA only. The snapshot for repeated phases is pinned in
//! memory. Missing assets use the regular HTTPS transport and SHA checks.
use super::*;
use futures_util::{StreamExt, stream};

const NETWORK: u64 = 6_150_000_000; // excludes reserved metadata/transport overhead
const DISK: u64 = 6 << 30;
const CATALOG: &str =
    "https://raw.githubusercontent.com/MarkZamore/LANMinecraft/pack-catalog/catalog.json";

struct Gate {
    url: String,
    manifest: Arc<Vec<u8>>,
    assets: HashMap<String, u64>,
    spent: Arc<AtomicU64>,
    max: u64,
    requests: AtomicU64,
}
tokio::task_local! {static GATE:Gate;}
pub(crate) fn intercept(key: &str) -> Option<Result<Option<Arc<Vec<u8>>>>> {
    GATE.try_with(|g| {
        if key == g.url {
            return Ok(Some(g.manifest.clone()));
        }
        let bytes = *g.assets.get(key).context("Unplanned network request")?;
        g.spent
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|&v| v <= g.max)
            })
            .map_err(|_| anyhow::anyhow!("Network budget exhausted"))?;
        g.requests.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    })
    .ok()
}

struct Sample {
    entry: CatalogEntry,
    raw: Arc<Vec<u8>>,
    manifest: Manifest,
    size: u64,
    estimate: u64,
    roots: Vec<PathBuf>,
}

fn plain(file: &PackFile, input: &Path) -> Result<Option<PathBuf>> {
    ensure!(!file.path.split('/').any(|v| eq(v, ".git")));
    let path = under(input, &file.path)?;
    Ok(
        (ordinary(&path)? && path.is_file() && path.metadata()?.len() == file.size_bytes)
            .then_some(path),
    )
}

async fn sample(project: &Path, http: &Http, entry: CatalogEntry) -> Result<Sample> {
    let source = &entry.source;
    ensure!(source.owner == "MarkZamore" && source.tag == "pack-latest");
    let url = fresh(&source.url("pack-manifest.json")?);
    let raw = Arc::new(http.get(&url, LIMIT, &AtomicBool::new(false)).await?);
    let manifest = Manifest::decode(&raw)?;
    let mut roots = vec![];
    for parent in ["LocalSources", "Minecraft/Packs"] {
        let path = under(project, &format!("{parent}/{}", entry.relative_path))?;
        if path.is_dir() {
            roots.push(path);
        }
    }
    let mut missing = HashSet::new();
    let mut size = 0u64;
    for file in &manifest.files {
        size = size.checked_add(file.size_bytes).context("Size overflow")?;
        if !roots
            .iter()
            .any(|root| plain(file, root).is_ok_and(|p| p.is_some()))
        {
            missing.insert(file.path.as_str());
        }
    }
    let estimate = manifest
        .assets
        .iter()
        .filter(|a| a.covers.iter().any(|p| missing.contains(p.as_str())))
        .map(|a| a.size_bytes)
        .sum::<u64>();
    println!(
        "SNAP {} {} {} {} {} {} {} {}",
        entry.id,
        manifest.revision,
        sha(&raw),
        raw.len(),
        manifest.files.len(),
        manifest.assets.len(),
        size,
        estimate
    );
    Ok(Sample {
        entry,
        raw,
        manifest,
        size,
        estimate,
        roots,
    })
}

fn verify(lib: &Library, name: &str, manifest: &Manifest, cancel: &AtomicBool) -> Result<Receipt> {
    let root = lib.pack(name)?;
    ensure!(!under(&root, PENDING)?.exists());
    let receipt = Receipt::read(&root)?.context("Missing receipt")?;
    ensure!(receipt.revision == manifest.revision && receipt.files.len() == manifest.files.len());
    receipt.verify(&root, cancel)?;
    for f in &manifest.files {
        let actual = &receipt.files[&f.path];
        ensure!(actual.size_bytes == f.size_bytes && eq(&actual.sha256, &f.sha256));
    }
    Ok(receipt)
}

fn damage(root: &Path, file: &PackFile) -> Result<()> {
    let damaged = under(root, &file.path)?;
    let mut content = read(&damaged, LIMIT)?;
    let stamp = damaged.metadata()?.modified()?;
    content[0] ^= 1;
    write_atomic(&damaged, &content)?;
    File::options()
        .write(true)
        .open(&damaged)?
        .set_modified(stamp)?;
    ensure!(!file.matches(root)?);
    write_atomic(&under(root, PENDING)?, b"{}")?;
    Ok(())
}

async fn install(
    lib: &Library,
    catalog: &Catalog,
    http: &Http,
    s: &Sample,
    project: &Path,
) -> Result<()> {
    let name = &s.entry.relative_path;
    let manifest = &s.manifest;
    let root = lib.pack(name)?;
    let _saves = Saves(lib.instance(name)?.join("saves"));
    let cancel = AtomicBool::new(false);
    let ai = manifest
        .files
        .iter()
        .any(|f| f.path == "launcher/local-ai.json");
    ensure!(s.size <= 2_450_000_000);
    let total: u64 = manifest.assets.iter().map(|a| a.size_bytes).sum();
    let clean = s.estimate > total * 95 / 100;
    let mut seeded = [0usize; 2];
    let mut missing = HashSet::new();
    let repair = manifest
        .assets
        .iter()
        .filter_map(|a| {
            a.covers
                .iter()
                .filter_map(|path| manifest.files.iter().find(|f| f.path == *path))
                .find(|f| {
                    f.size_bytes > 0 && f.size_bytes <= LIMIT && !f.path.starts_with("launcher/")
                })
                .map(|f| (a, f))
        })
        .min_by_key(|(a, _)| a.size_bytes)
        .context("No repair asset")?;
    for f in &manifest.files {
        let mut copied = false;
        if !clean && f.path != repair.1.path {
            for (idx, dir) in s.roots.iter().enumerate() {
                if let Some(src) = plain(f, dir)?
                    && ai::cache_qa::verified_copy(
                        &src,
                        &under(&root, &f.path)?,
                        f.size_bytes,
                        &f.sha256,
                    )?
                {
                    seeded[idx] += 1;
                    copied = true;
                    break;
                }
            }
        }
        if !copied {
            missing.insert(f.path.as_str());
        }
    }
    let required: Vec<_> = manifest
        .assets
        .iter()
        .filter(|a| a.covers.iter().any(|p| missing.contains(p.as_str())))
        .collect();
    let initial = required.iter().map(|a| a.size_bytes).sum::<u64>();
    let plan = initial + repair.0.size_bytes;
    let before = GATE.with(|g| g.spent.load(Ordering::Acquire));
    ensure!(
        GATE.with(|g| before + plan <= g.max),
        "Budget: need {plan} more bytes"
    );
    let extra = if ai { 2_960_751_580 } else { 0 };
    ensure!(s.size * 2 + initial + 64 * 1024 * 1024 < DISK);
    ensure!(s.size + extra + 2 * initial + 64 * 1024 * 1024 < DISK);
    println!(
        "START {} {:?} net={plan} objects={} before={before} damaged={}",
        s.entry.id,
        seeded,
        required.len(),
        repair.1.path
    );
    let mut hash = String::new();
    if ai {
        let p = ai::Plan::read(lib, &manifest.files, &root, None)?.context("Expected AI")?;
        let mc = under(project, "Minecraft")?;
        ai::cache_qa::copy_models(&p, &mc, &lib.minecraft)?;
    }
    let job = sync::Job {
        source: &s.entry.source,
        http,
        cancel: &cancel,
        progress: &|_| {},
    };
    let mut receipt = Receipt::default();
    for phase in ["install", "repeat", "repair"] {
        if phase == "repair" {
            damage(&root, repair.1)?;
            ensure!(lib.pack_hash(name, &cancel).is_err());
        }
        let start = Instant::now();
        let current = if ai {
            let _lease = lib.lease(name)?;
            let (_, warning, plan) = job.install(lib, &root, &receipt).await?;
            ensure!(warning.is_none() && plan.context("AI plan")?.pending()? == 0);
            lib.pack_hash(name, &cancel)?
        } else {
            let pack = lib.prepare(catalog, name, http, &|_| {}, &cancel).await?;
            ensure!(pack.warning.is_none() && pack.revision.as_ref() == Some(&manifest.revision));
            pack.hash.clone()
        };
        receipt = verify(lib, name, manifest, &cancel)?;
        if hash.is_empty() {
            hash = current;
        } else {
            ensure!(current == hash);
        }
        let network = GATE.with(|g| g.spent.load(Ordering::Acquire)) - before;
        ensure!(network == if phase == "repair" { plan } else { initial });
        println!(
            "PHASE {} {phase} {:.2}s net={network}",
            s.entry.id,
            start.elapsed().as_secs_f64()
        );
    }
    let descriptor = Descriptor::from_dir(&root)?;
    if ai {
        // Keep below six GiB even if the test volume does not support hardlinks.
        remove_plain_tree(&lib.minecraft, &lib.dir("Launcher/LocalAI")?)?;
        lib.prepare_instance(name, &descriptor, Some(&receipt), &cancel)?;
    }
    let instance = lib.instance(name)?;
    ensure!(instance.join(INSTANCE).is_file() && instance.join("saves").is_dir());
    ensure!(lib.pack_hash(name, &cancel)? == hash);
    let requests = GATE.with(|g| g.requests.load(Ordering::Acquire));
    ensure!(requests == required.len() as u64 + 1);
    println!(
        "PASS {} {} {} {} {} {} {} {}",
        s.entry.id,
        manifest.files.len(),
        seeded.iter().sum::<usize>(),
        requests,
        plan,
        descriptor.loader.kind,
        hash,
        descriptor.hash()
    );
    Ok(())
}

#[tokio::test]
async fn live() -> Result<()> {
    ensure!(!cfg!(debug_assertions));
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let dir = under(project, "artifacts/agent-runs/rust-migration/packs")?;
    ensure!(dir.parent().unwrap().join("RUN.json").is_file());
    ensure!(std::path::absolute(std::env::var_os("LM_PACK_QA_ROOT").unwrap())? == dir);
    let max = std::env::var("LM_MATRIX_REMAINING")?
        .parse::<u64>()?
        .min(NETWORK);
    let ids = std::env::var("LM_PACK_MATRIX")?;
    let http = Http::with_limits(Limits::for_path(&dir))?;
    let bytes = http
        .get(&fresh(CATALOG), 2 << 20, &AtomicBool::new(false))
        .await?;
    ensure!(
        sha(&bytes) == "934723d902f865c41ed2d84178c62b85a1b6e828d444050550154333abc51424",
        "Review changed catalog"
    );
    let catalog = Catalog::parse(&bytes)?;
    ensure!(catalog.packs.len() == 25);
    let mut jobs = stream::iter(catalog.packs.clone())
        .map(|entry| sample(project, &http, entry))
        .buffer_unordered(3);
    let mut samples = vec![];
    while let Some(s) = jobs.next().await {
        samples.push(s?);
    }
    samples.sort_by_key(|s| (s.estimate > 0, s.size > 1_000_000_000, s.estimate, s.size));
    let spent = Arc::new(AtomicU64::new(
        bytes.len() as u64 + samples.iter().map(|s| s.raw.len() as u64).sum::<u64>(),
    ));
    let mut failures = vec![];
    for s in samples {
        let id = &s.entry.id;
        if ids != "all" && !ids.split(',').any(|selector| selector == id) {
            continue;
        }
        free_space(&dir, DISK)?;
        let gate = Gate {
            url: s.entry.source.url("pack-manifest.json")?,
            manifest: s.raw.clone(),
            assets: s
                .manifest
                .assets
                .iter()
                .map(|a| Ok((s.entry.source.url(&a.name)?, a.size_bytes)))
                .collect::<Result<_>>()?,
            spent: spent.clone(),
            max,
            requests: 0.into(),
        };
        let stage = Stage::new(&dir)?;
        let lib = Library::new(stage.0.join("Сборка с пробелами"))?;
        let result = GATE
            .scope(gate, install(&lib, &catalog, &http, &s, project))
            .await;
        let path = stage.0.clone();
        drop(stage);
        ensure!(!path.exists(), "Staging cleanup failed");
        println!("TOTAL {} bytes={}", id, spent.load(Ordering::Acquire));
        if let Err(e) = result {
            println!("FAIL {id} {e:#}");
            ensure!(!format!("{e:#}").contains("429"), "GitHub throttled");
            failures.push(id.clone());
        }
    }
    ensure!(failures.is_empty(), "failed {failures:?}");
    Ok(())
}
