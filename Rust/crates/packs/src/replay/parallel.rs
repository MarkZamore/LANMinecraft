//! Isolate CPU and disk budgets on the same immutable 558 fixtures.
use super::*;
use futures_util::{StreamExt, stream};
use std::sync::atomic::AtomicUsize;

struct Input {
    source: PathBuf,
    asset: Asset,
    files: Vec<PackFile>,
}

fn inputs() -> Result<(PathBuf, Vec<Arc<Input>>)> {
    let (dir, catalog, rows, _) = fixture()?;
    let mut inputs = Vec::new();
    for row in rows {
        let path = row["name"].as_str().context("Нет имени")?;
        let source = &catalog.find(path).unwrap().source;
        let folder = under(&dir, &format!("replay/{}", source.repo))?;
        let manifest = Manifest::decode(&read(&under(&folder, "pack-manifest.json")?, LIMIT)?)?;
        for asset in manifest.assets {
            let files = manifest
                .files
                .iter()
                .filter(|f| asset.covers.contains(&f.path))
                .cloned()
                .collect();
            inputs.push(Arc::new(Input {
                source: under(&folder, &asset.name)?,
                asset,
                files,
            }));
        }
    }
    Ok((dir, inputs))
}

async fn sample(
    dir: &Path,
    inputs: &[Arc<Input>],
    mode: usize,
    zip: bool,
    copies: usize,
) -> Result<()> {
    let stage = Stage::new(dir)?;
    let limits = match (mode, zip) {
        (0, _) => Limits::for_path(dir),
        (_, true) => Limits::fixed(1, 4, mode),
        (_, false) => Limits::fixed(1, mode, 16),
    };
    let http = Http::with_limits(limits)?;
    let cancelled = AtomicBool::new(false);
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let data: Vec<_> = (0..copies)
        .flat_map(|_| inputs)
        .filter(|x| !zip || x.asset.kind == "zipRoot")
        .enumerate()
        .map(|(i, item)| (item.clone(), stage.0.join(i.to_string())))
        .collect();
    ensure!(!data.is_empty());
    let size: u64 = data
        .iter()
        .map(|(x, _)| {
            if zip {
                x.files.iter().map(|f| f.size_bytes).sum()
            } else {
                x.asset.size_bytes
            }
        })
        .sum();
    let cpu = measure()?.0;
    let start = Instant::now();
    let results = stream::iter(&data)
        .map(|(item, dest)| {
            let (item, dest, busy, peak) =
                (item.clone(), dest.clone(), active.clone(), peak.clone());
            sync::work(&http, &cancelled, move |cancel| {
                peak.fetch_max(1 + busy.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
                if zip {
                    let index = item.files.iter().map(|f| (f.path.as_str(), f)).collect();
                    sync::unpack(&item.source, &dest, &item.asset, &index, cancel)?;
                } else {
                    ensure!(eq(&hash_file(&item.source)?, &item.asset.sha256));
                }
                busy.fetch_sub(1, Ordering::Relaxed);
                Ok(())
            })
        })
        .buffer_unordered(if zip { 8 } else { 16 })
        .collect::<Vec<_>>()
        .await;
    let elapsed = start.elapsed().as_secs_f64() * 1000.;
    let work = (measure()?.0 - cpu) as f64 / 10000.;
    for result in results {
        result?;
    }
    let high = peak.load(Ordering::Relaxed);
    ensure!(high > 0 && (mode == 0 || high <= mode));
    if zip {
        for (item, dest) in &data {
            for f in &item.files {
                ensure!(f.matches(dest)?);
            }
        }
    }
    println!(
        "{} mode={mode} jobs={} bytes={size} peak={high} ms={elapsed:.1} cpu={work:.1}",
        if zip { "ZIP" } else { "SHA" },
        data.len()
    );
    let path = stage.0.clone();
    drop(stage);
    ensure!(!path.exists());
    Ok(())
}

#[tokio::test]
async fn file_budgets() -> Result<()> {
    let (dir, inputs) = inputs()?;
    let full = std::env::var("LM_PARALLEL_QA").as_deref() == Ok("768");
    let cores = lm_io::Capacity::current().cores.min(16);
    let modes: &[&[usize]] = if full {
        &[
            &[1, 2, 4, cores, 0],
            &[0, cores, 4, 2, 1],
            &[4, 1, 0, 2, cores],
        ]
    } else {
        &[&[1, 0]]
    };
    for round in modes {
        for &mode in *round {
            sample(&dir, &inputs, mode, false, if full { 16 } else { 1 }).await?;
            if mode <= 4 {
                sample(&dir, &inputs, mode, true, if full { 4 } else { 1 }).await?;
            }
        }
    }
    Ok(())
}
