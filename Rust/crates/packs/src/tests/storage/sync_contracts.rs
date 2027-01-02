//! Exercise the real installer in a task-local repository. No HTTP requests.
use super::*;
use crate::{replies::with_responses, sync::Job};
use std::io::Cursor;

type Responses = HashMap<String, Arc<Vec<u8>>>;
const ITEM: &str = "config/a.txt";
const MOD: &str = "mods/sample.jar";

fn source() -> Source {
    Source {
        owner: "test".into(),
        repo: "test-pack".into(),
        tag: "pack-latest".into(),
    }
}
fn archive(paths: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(path, bytes) in paths {
        zip.start_file(path, zip::write::SimpleFileOptions::default())?;
        zip.write_all(bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}
fn fixture(rev: u8, data: Vec<u8>) -> Result<Responses> {
    let mut responses = Responses::new();
    let mut files = vec![];
    let mut assets = vec![];
    for (path, bytes) in [(DESCRIPTOR, VANILLA), (ITEM, &[rev][..]), (MOD, &[rev][..])] {
        files.push(json!({"path":path,"sha256":sha(bytes),"sizeBytes":bytes.len()}));
    }
    for (name, kind, covers, bytes) in [
        ("metadata.zip", "zipRoot", vec![DESCRIPTOR, ITEM], data),
        ("mod.jar", "jar", vec![MOD], vec![rev]),
    ] {
        assets.push(json!({"name":name,"kind":kind,"covers":covers,"sizeBytes":bytes.len(),"sha256":sha(&bytes)}));
        responses.insert(source().url(name)?, Arc::new(bytes));
    }
    let manifest =
        json!({"schemaVersion":1,"revision":rev.to_string(),"files":files,"assets":assets});
    responses.insert(
        source().url("pack-manifest.json")?,
        Arc::new(serde_json::to_vec(&manifest)?),
    );
    Ok(responses)
}
fn valid(rev: u8) -> Result<Responses> {
    fixture(rev, archive(&[(DESCRIPTOR, VANILLA), (ITEM, &[rev])])?)
}
async fn install(
    lib: &Library,
    old: &Receipt,
    data: Responses,
    progress: Reporter<'_>,
) -> Result<(Receipt, u64)> {
    let root = lib.pack(PERSONAL)?;
    let job = Job {
        source: &source(),
        http: &Http::new()?,
        cancel: &AtomicBool::new(false),
        progress,
    };
    let (result, count) = with_responses(data, job.install(lib, &root, old)).await;
    Ok((result?.0, count))
}
#[tokio::test]
async fn install_verify_change_repair_and_recover() -> Result<()> {
    let lib = Sandbox::new()?;
    let root = lib.pack(PERSONAL)?;
    put(&root, "notes.txt", b"player")?;
    let (first, n) = install(&lib, &Receipt::default(), valid(1)?, &|_| {}).await?;
    assert_eq!(n, 3);
    first.verify(&root, &AtomicBool::new(false))?;
    assert!(root.join(MARKER).is_file());
    assert_eq!(install(&lib, &first, valid(1)?, &|_| {}).await?.1, 1);
    let item = root.join(ITEM);
    let stamp = item.metadata()?.modified()?;
    fs::write(&item, [9])?;
    File::options()
        .write(true)
        .open(&item)?
        .set_modified(stamp)?;
    assert_eq!(install(&lib, &first, valid(1)?, &|_| {}).await?.1, 2);
    assert_eq!(fs::read(&item)?, [1]);
    // Abort the apply phase after one file was replaced. The original
    // receipt is still authoritative but cannot be used while pending.
    use std::os::windows::fs::OpenOptionsExt;
    let lock = File::options()
        .read(true)
        .share_mode(1)
        .open(root.join(MOD))?;
    let old = fs::read(root.join(RECEIPT))?;
    assert!(install(&lib, &first, valid(2)?, &|_| {}).await.is_err());
    assert_eq!(fs::read(&item)?, [2]);
    assert_eq!(fs::read(root.join(RECEIPT))?, old);
    assert!(root.join(PENDING).is_file());
    assert!(lib.pack_hash(PERSONAL, &AtomicBool::new(false)).is_err());
    drop(lock);
    let (second, n) = install(&lib, &first, valid(2)?, &|_| {}).await?;
    assert_eq!(n, 2);
    assert!(!root.join(PENDING).exists());
    assert_eq!(second.revision, "2");
    second.verify(&root, &AtomicBool::new(false))?;
    assert_eq!(install(&lib, &second, valid(2)?, &|_| {}).await?.1, 1);
    assert_eq!(fs::read(root.join("notes.txt"))?, b"player");
    Ok(())
}
#[tokio::test]
async fn invalid_download_or_zip_cannot_publish() -> Result<()> {
    let lib = Sandbox::new()?;
    let root = lib.pack(PERSONAL)?;
    let (first, _) = install(&lib, &Receipt::default(), valid(1)?, &|_| {}).await?;
    let saved = fs::read(root.join(RECEIPT))?;
    let mut broken = valid(2)?;
    broken.insert(source().url("mod.jar")?, Arc::new(vec![7]));
    let mut interrupted = valid(2)?;
    interrupted.remove(&source().url("mod.jar")?);
    for replies in [
        broken,
        interrupted,
        fixture(2, archive(&[(DESCRIPTOR, VANILLA)])?)?,
        fixture(2, archive(&[(DESCRIPTOR, VANILLA), (ITEM, &[3])])?)?,
        fixture(
            2,
            archive(&[(DESCRIPTOR, VANILLA), (ITEM, &[2]), ("../escaped", &[2])])?,
        )?,
        fixture(
            2,
            archive(&[(DESCRIPTOR, VANILLA), (ITEM, &[2]), ("unknown", &[2])])?,
        )?,
    ] {
        assert!(install(&lib, &first, replies, &|_| {}).await.is_err());
        assert_eq!(fs::read(root.join(RECEIPT))?, saved);
        assert!(!root.join(PENDING).exists());
        first.verify(&root, &AtomicBool::new(false))?;
    }
    assert_eq!(
        install(&lib, &first, valid(2)?, &|_| {}).await?.0.revision,
        "2"
    );
    Ok(())
}
#[tokio::test]
async fn changed_plan_keeps_old_receipt() -> Result<()> {
    let lib = Sandbox::new()?;
    let root = lib.pack(PERSONAL)?;
    let (first, _) = install(&lib, &Receipt::default(), valid(1)?, &|_| {}).await?;
    let saved = fs::read(root.join(RECEIPT))?;
    fs::remove_file(root.join(ITEM))?;
    let tamper = |p: Progress| {
        if p.message == "Проверка файлов сборки" {
            fs::write(root.join(MOD), [9]).unwrap()
        }
    };
    assert!(install(&lib, &first, valid(1)?, &tamper).await.is_err());
    assert_eq!(fs::read(root.join(RECEIPT))?, saved);
    assert!(!root.join(ITEM).exists());
    assert_eq!(fs::read(root.join(MOD))?, [9]);
    assert!(!root.join(PENDING).exists());
    Ok(())
}
#[test]
fn unsafe_manifest_entries_fail_closed() -> Result<()> {
    let data = valid(1)?;
    let raw = &data[&source().url("pack-manifest.json")?];
    Manifest::decode(raw)?;
    for name in [
        "../outside",
        "/root",
        "C:/x",
        r"config\x",
        RECEIPT,
        "config/nul.txt",
        "config/COM1",
        "config/x.",
        "config/x ",
        "config/a<b.txt",
        "config/a|b.txt",
        "CONFIG/A.TXT",
        "config",
    ] {
        let mut m: Value = serde_json::from_slice(raw)?;
        m["files"][2]["path"] = json!(name);
        m["assets"][1]["covers"][0] = json!(name);
        assert!(
            Manifest::decode(&serde_json::to_vec(&m)?).is_err(),
            "{name}"
        );
    }
    Ok(())
}
#[tokio::test]
async fn fresh_play_manifest_and_offline_receipts() -> Result<()> {
    let lib = Sandbox::new()?;
    let root = lib.pack(PERSONAL)?;
    let catalog = Catalog::parse(&serde_json::to_vec(&json!({"schemaVersion":1,"packs":[{
       "id":"test-pack","relativePath":PERSONAL,"source":source(),"libraryGroup":"Классика","requirementsLevel":"high"
    }]}))?)?;
    let http = Http::new()?;
    let stop = AtomicBool::new(false);
    let play = || lib.prepare(&catalog, PERSONAL, &http, &|_| {}, &stop);
    assert!(with_responses(Responses::new(), play()).await.0.is_err());
    for rev in [1, 2] {
        let (result, count) = with_responses(valid(rev)?, play()).await;
        let pack = result?;
        assert_eq!(pack.revision, Some(rev.to_string()));
        assert!(pack.warning.is_none());
        assert_eq!(count, 3);
        assert_eq!(fs::read(root.join(ITEM))?, [rev]);
    }
    {
        let pack = with_responses(Responses::new(), play()).await.0?;
        assert_eq!(pack.revision.as_deref(), Some("2"));
        assert!(pack.warning.is_some());
    }
    fs::write(root.join(MOD), [0])?;
    assert!(with_responses(Responses::new(), play()).await.0.is_err());
    Ok(())
}
