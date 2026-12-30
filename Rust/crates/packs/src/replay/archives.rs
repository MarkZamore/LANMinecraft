//! Small independent rerun after changing the ZIP dependency. The cache is
//! read-only. All fetched archives are verified before reaching the parser.
use super::*;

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
