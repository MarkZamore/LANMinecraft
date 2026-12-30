//! Local comparison with the published 558 DLL. This module and both
//! transport hooks are absent from all launcher builds.
use super::*;
#[cfg(matrix_qa)]
mod archives;
#[cfg(matrix_qa)]
mod matrix;
mod parallel;
use lm_io::Limits;
use std::{
    sync::atomic::AtomicU64,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{GetCurrentProcess, GetProcessTimes},
    },
};

struct Replies {
    bytes: HashMap<String, Arc<Vec<u8>>>,
    n: AtomicU64,
    total: AtomicU64,
    delay: Duration,
}
tokio::task_local! {static FIXTURE:Replies;}

pub(super) async fn with_responses<T>(
    bytes: HashMap<String, Arc<Vec<u8>>>,
    operation: impl Future<Output = T>,
) -> (T, u64) {
    let replies = Replies {
        bytes,
        n: 0.into(),
        total: 0.into(),
        delay: Duration::ZERO,
    };
    FIXTURE
        .scope(replies, async {
            let value = operation.await;
            (value, FIXTURE.with(|r| r.n.load(Ordering::Relaxed)))
        })
        .await
}

pub(super) async fn response(url: &str) -> Result<Option<Arc<Vec<u8>>>> {
    let key = url.split('?').next().unwrap_or(url);
    #[cfg(matrix_qa)]
    if let Some(result) = matrix::intercept(key) {
        return result;
    }
    let Ok((bytes, delay)) = FIXTURE.try_with(|r| (r.bytes.get(key).cloned(), r.delay)) else {
        return Ok(None);
    };
    let bytes = bytes.with_context(|| format!("Запрос вне записи {key}"))?;
    tokio::time::sleep(delay).await;
    FIXTURE.with(|r| {
        r.n.fetch_add(1, Ordering::Relaxed);
        r.total.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    });
    Ok(Some(bytes))
}
fn measure() -> Result<(u64, u64, u64)> {
    let mut times = [FILETIME::default(); 4];
    let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
    let len = std::mem::size_of_val(&mem) as u32;
    mem.cb = len;
    // SAFETY: the process pseudo-handle is only queried and both output
    // buffers have their documented lengths for the duration of each call.
    unsafe {
        let p = GetCurrentProcess();
        ensure!(
            GetProcessTimes(
                p,
                &mut times[0],
                &mut times[1],
                &mut times[2],
                &mut times[3]
            ) != 0
        );
        ensure!(
            GetProcessMemoryInfo(p, (&mut mem as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), len) != 0
        );
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) + t.dwLowDateTime as u64;
    Ok((
        ticks(times[2]) + ticks(times[3]),
        mem.PrivateUsage as u64,
        mem.WorkingSetSize as u64,
    ))
}
struct Saves(PathBuf);
impl Drop for Saves {
    fn drop(&mut self) {
        if junction::exists(&self.0).unwrap_or(false) {
            let _ = junction::delete(&self.0);
        }
    }
}

fn fixture() -> Result<(PathBuf, Catalog, Vec<Value>, Replies)> {
    let dir = fs::canonicalize(std::env::var("LM_PACK_QA_ROOT")?)?;
    ensure!(dir.ends_with("artifacts/agent-runs/rust-migration/packs"));
    let catalog = Catalog::parse(&read(&dir.join("catalog.json"), LIMIT)?)?;
    let rows: Vec<Value> = load(&dir.join("sync-baseline.json"), LIMIT)?;
    let mut fixture = Replies {
        bytes: HashMap::new(),
        n: 0.into(),
        total: 0.into(),
        delay: Duration::from_millis(10),
    };
    for row in &rows {
        let path = row["name"].as_str().unwrap();
        let source = &catalog.find(path).context("Нет источника")?.source;
        let folder = under(&dir, &format!("replay/{}", source.repo))?;
        let raw = read(&under(&folder, "pack-manifest.json")?, LIMIT)?;
        let manifest = Manifest::decode(&raw)?;
        ensure!(row["revision"] == manifest.revision);
        fixture
            .bytes
            .insert(source.url("pack-manifest.json")?, Arc::new(raw));
        for asset in manifest.assets {
            let b = read(&under(&folder, &asset.name)?, 32 << 20)?;
            ensure!(b.len() as u64 == asset.size_bytes && eq(&sha(&b), &asset.sha256));
            fixture.bytes.insert(source.url(&asset.name)?, Arc::new(b));
        }
    }
    Ok((dir, catalog, rows, fixture))
}

#[tokio::test]
async fn only_complete_receipts_can_launch_offline() -> Result<()> {
    let (dir, catalog, rows, mut online) = fixture()?;
    let local = Stage::new(&dir)?;
    let library = Library::new(&local.0)?;
    let path = rows[0]["name"].as_str().context("Нет имени")?;
    let _link = Saves(library.instance(path)?.join("saves"));
    let root = library.pack(path)?;
    let http = Http::new()?;
    let cancel = AtomicBool::new(false);
    let disabled = || Replies {
        bytes: HashMap::new(),
        n: 0.into(),
        total: 0.into(),
        delay: Duration::ZERO,
    };
    let launch = || library.prepare(&catalog, path, &http, &|_| {}, &cancel);
    assert!(FIXTURE.scope(disabled(), launch()).await.is_err());
    let mut broken = disabled();
    broken.bytes.clone_from(&online.bytes);
    for (url, data) in &mut broken.bytes {
        if !url.ends_with("pack-manifest.json") {
            Arc::make_mut(data)[0] ^= 1;
        }
    }
    assert!(FIXTURE.scope(broken, launch()).await.is_err());
    assert!(!root.join(RECEIPT).exists());
    assert!(!root.join(DESCRIPTOR).exists());
    let mut cancelled = disabled();
    cancelled.bytes.clone_from(&online.bytes);
    let stop = |progress: Progress| {
        if progress.downloaded > 0 {
            cancel.store(true, Ordering::Release);
        }
    };
    assert!(
        FIXTURE
            .scope(
                cancelled,
                library.prepare(&catalog, path, &http, &stop, &cancel)
            )
            .await
            .is_err()
    );
    assert!(cancel.swap(false, Ordering::AcqRel));
    assert!(!root.join(RECEIPT).exists());
    assert!(!root.join(PENDING).exists());
    let mut recovery = disabled();
    recovery.bytes.clone_from(&online.bytes);
    online.delay = Duration::ZERO;
    assert_eq!(FIXTURE.scope(online, launch()).await?.hash, rows[0]["hash"]);
    let valid = FIXTURE.scope(disabled(), launch()).await?;
    assert_eq!(valid.hash, rows[0]["hash"]);
    assert!(
        valid
            .warning
            .as_deref()
            .is_some_and(|s| s.contains("проверенная установленная версия"))
    );
    drop(valid);
    let source = &catalog.find(path).unwrap().source;
    let mut future = disabled();
    future.bytes.insert(
        source.url("pack-manifest.json")?,
        Arc::new(br#"{"schemaVersion":99}"#.to_vec()),
    );
    assert!(FIXTURE.scope(future, launch()).await.is_err());
    fs::write(root.join(PENDING), b"{}")?;
    assert!(FIXTURE.scope(disabled(), launch()).await.is_err());
    fs::remove_file(root.join(PENDING))?;
    fs::write(root.join("config/log4j2.xml"), b"changed")?;
    assert!(FIXTURE.scope(disabled(), launch()).await.is_err());
    fs::write(root.join(RECEIPT), br#"{"files":{"#)?;
    assert!(FIXTURE.scope(disabled(), launch()).await.is_err());
    assert_eq!(
        FIXTURE.scope(recovery, launch()).await?.hash,
        rows[0]["hash"]
    );
    assert_eq!(
        FIXTURE.scope(disabled(), launch()).await?.hash,
        rows[0]["hash"]
    );
    Ok(())
}

#[tokio::test]
async fn compare() -> Result<()> {
    let (dir, catalog, rows, fixture) = fixture()?;
    compare_in(dir, catalog, rows, fixture).await
}

async fn compare_in(
    dir: PathBuf,
    catalog: Catalog,
    rows: Vec<Value>,
    fixture: Replies,
) -> Result<()> {
    let mode = std::env::var("LM_PACK_BENCH").unwrap_or_else(|_| "D".into());
    let limits = match mode.as_str() {
        "B" => Limits::fixed(1, 1, 1),
        "C" => Limits::fixed(4, 1, 1),
        "D" => Limits::default(),
        _ => bail!("Неизвестный режим теста"),
    };
    let http = Http::with_limits(limits)?;
    let local = Stage::new(&dir)?;
    let library = Library::new(&local.0)?;
    let mut links = vec![];
    let cancel = AtomicBool::new(false);
    FIXTURE.scope(fixture,async{
        for row in &rows{
            let path=row["name"].as_str().unwrap();
            let source=&catalog.find(path).unwrap().source;
            let root=library.pack(path)?;
            fs::create_dir_all(&root)?;
            let mut marker=serde_json::to_value(source)?;
            marker["schemaVersion"]=json!(1);
            save(&under(&root,MARKER)?,&marker)?;
            links.push(Saves(library.instance(path)?.join("saves")));
            for phase in ["install","warm","repair"]{
                if phase=="repair"{
                    let damaged=under(&root,"config/log4j2.xml")?;
                    let data=damaged.metadata()?;
                    fs::write(&damaged,vec![0;data.len()as usize])?;
                    File::options().write(true).open(&damaged)?.set_modified(data.modified()?)?;
                    fs::write(under(&root,PENDING)?,b"{}")?;
                }
                let before=measure()?;
                let t=Instant::now();
                let pack=library.prepare(&catalog,path,&http,&|_|{},&cancel).await?;
                let elapsed=t.elapsed().as_secs_f64()*1000.;
                let after=measure()?;
                let (count,bytes)=FIXTURE.with(|f|(f.n.swap(0,Ordering::Relaxed),f.total.swap(0,Ordering::Relaxed)));
                ensure!(pack.warning.is_none()&&row["hash"]==pack.hash&&row["descriptor"]==pack.descriptor.hash());
                let r=Receipt::read(&root)?.unwrap();
                r.verify(&root,&cancel)?;
                ensure!(row["revision"]==r.revision);
                for (file,stamp) in &r.files{
                    if file!=DESCRIPTOR&&!file.starts_with("launcher/"){
                        ensure!(stamp.file(file).matches(&pack.instance_dir)?,"Экземпляр отличается: {file}");
                    }
                }
                println!("PACK-QA {}",json!({"mode":mode,"path":path,"phase":phase,"ms":elapsed,"cpuMs":(after.0-before.0)as f64/1e4,
                  "private":after.1,"rss":after.2,"requests":count,"bytes":bytes,"hash":pack.hash,"files":r.files.len()}));
            }
        }
        Ok::<_,anyhow::Error>(())
    }).await?;
    Ok(())
}

/// Local disk and CPU benchmark. Never contacts a publisher.
#[tokio::test]
#[ignore = "requires an isolated agent-runs directory"]
async fn install_update_verify_budget() -> Result<()> {
    let dir = fs::canonicalize(std::env::var("LM_BENCH_ROOT")?)?;
    ensure!(
        dir.parent()
            .is_some_and(|p| p.ends_with("artifacts/agent-runs"))
            && dir.join("RUN.json").is_file()
    );
    let source = Source {
        owner: "qa".into(),
        repo: "sample".into(),
        tag: "latest".into(),
    };
    let mut base = HashMap::new();
    let mut files = Vec::new();
    let mut assets = Vec::new();
    let blob = Arc::new(vec![7u8; 8 << 20]);
    let hash = sha(&blob);
    for i in 0..8 {
        let name = format!("fixture-{i}.jar");
        let path = format!("mods/{name}");
        base.insert(source.url(&name)?, blob.clone());
        files.push(json!({"path":path,"sizeBytes":blob.len(),"sha256":hash}));
        assets.push(
            json!({"name":name,"kind":"jar","covers":[path],"sizeBytes":blob.len(),"sha256":hash}),
        );
    }
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let mut paths = Vec::new();
    for i in 0..257 {
        let (path, bytes) = if i == 0 {
            (
                DESCRIPTOR.to_owned(),
                br#"{"schemaVersion":1,"minecraftVersion":"1.20.1","loader":{"type":"vanilla"}}"#
                    .to_vec(),
            )
        } else {
            (
                format!("config/group{}/file{i}.txt", i % 8),
                vec![b'A'; 2048],
            )
        };
        zip.start_file(&path, zip::write::SimpleFileOptions::default())?;
        zip.write_all(&bytes)?;
        files.push(json!({"path":path,"sizeBytes":bytes.len(),"sha256":sha(&bytes)}));
        paths.push(path);
    }
    let archive = zip.finish()?.into_inner();
    assets.push(json!({"name":"config.zip","kind":"zipRoot","covers":paths,"sizeBytes":archive.len(),"sha256":sha(&archive)}));
    base.insert(source.url("config.zip")?, Arc::new(archive));
    let fixture = |version: u8| -> Result<_> {
        let mut files = files.clone();
        let mut assets = assets.clone();
        let mut data = base.clone();
        let path = "config/version.txt";
        files.push(json!({"path":path,"sizeBytes":1,"sha256":sha(&[version])}));
        assets.push(json!({"name":"version.bin","kind":"jar","covers":[path],"sizeBytes":1,"sha256":sha(&[version])}));
        data.insert(source.url("version.bin")?, Arc::new(vec![version]));
        data.insert(source.url("pack-manifest.json")?,Arc::new(serde_json::to_vec(&json!({"schemaVersion":1,"revision":version.to_string(),"files":files,"assets":assets}))?));
        Ok(data)
    };
    let local = Stage::new(&dir)?;
    let library = Library::new(&local.0)?;
    let root = library.pack("Test")?;
    let http = Http::new()?;
    let cancel = AtomicBool::new(false);
    let job = sync::Job {
        source: &source,
        http: &http,
        cancel: &cancel,
        progress: &|_| {},
    };
    let mut receipt = Receipt::default();
    for (name, v, requests) in [
        ("install", 1, 11),
        ("check", 1, 1),
        ("update", 2, 2),
        ("repair", 2, 2),
    ] {
        if name == "repair" {
            fs::write(root.join("config/version.txt"), [0])?;
        }
        let data = fixture(v)?;
        let before = measure()?.0;
        let start = Instant::now();
        let (result, count) = with_responses(data, job.install(&library, &root, &receipt)).await;
        let ms = start.elapsed().as_secs_f64() * 1000.;
        let cpu = (measure()?.0 - before) as f64 / 10000.;
        receipt = result?.0;
        assert_eq!(count, requests);
        assert_eq!(fs::read(root.join("config/version.txt"))?, [v]);
        assert_eq!(receipt.files.len(), 266);
        println!("BUDGET {name} {ms:.2} {cpu:.2}");
    }
    receipt.verify(&root, &cancel)?;
    Ok(())
}
