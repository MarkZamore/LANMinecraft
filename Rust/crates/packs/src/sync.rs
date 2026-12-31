use super::*;
use futures_util::{StreamExt, stream};
use std::{collections::BTreeSet, time::Duration};

pub(super) async fn fetch(source: &Source, http: &Http, cancel: &AtomicBool) -> Result<Manifest> {
    let mut last = None;
    for _ in 0..3 {
        check(cancel)?;
        let url = fresh(&source.url("pack-manifest.json")?);
        #[cfg(all(test, reference_qa))]
        if let Some(raw) = replay::response(&url).await? {
            return Manifest::decode(&raw);
        }
        match tokio::time::timeout(Duration::from_secs(30), http.get(&url, LIMIT, cancel)).await {
            Ok(Ok(raw)) => return Manifest::decode(&raw),
            Ok(Err(err)) => last = Some(err),
            Err(timeout) => last = Some(timeout.into()),
        }
    }
    Err(last.context("Манифест недоступен")?)
}

// The lease and staging directory outlive every writer. Cancellation is
// mirrored into running blocking jobs, which are awaited to completion.
pub(super) async fn work<T: Send + 'static>(
    http: &Http,
    cancel: &AtomicBool,
    body: impl FnOnce(&AtomicBool) -> Result<T> + Send + 'static,
) -> Result<T> {
    check(cancel)?;
    let disk = http.limits().disk().await;
    let cpu = http.limits().cpu().await;
    check(cancel)?;
    let stopped = Arc::new(AtomicBool::new(false));
    let worker = stopped.clone();
    let mut handle = tokio::task::spawn_blocking(move || {
        let _permits = (disk, cpu);
        body(&worker)
    });
    loop {
        tokio::select! {
            result=&mut handle=>return result?,
            _=tokio::time::sleep(Duration::from_millis(100))=>{
                if cancel.load(Ordering::Acquire){
                    stopped.store(true,Ordering::Release);
                    return handle.await?;
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Diff {
    changed: BTreeSet<String>,
    extras: BTreeSet<String>,
    retired: Vec<PackFile>,
}
impl Diff {
    async fn compare(
        root: &Path,
        manifest: &Manifest,
        old: &Receipt,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let mut changed = BTreeSet::new();
        let mut extras = BTreeSet::new();
        let mut current = HashSet::new();
        let mut retired = BTreeMap::new();
        current.extend(manifest.files.iter().map(|file| file.path.to_uppercase()));
        let batches = if manifest.files.len() > 256 { 16 } else { 1 };
        let results = stream::iter(manifest.files.chunks(batches))
            .map(|items| {
                let root = root.to_owned();
                let batch = items.to_vec();
                work(http, cancel, move |cancel| {
                    let mut diff = Vec::new();
                    for file in batch {
                        check(cancel)?;
                        if !file.matches(&root)? {
                            diff.push(file.path);
                        }
                    }
                    Ok(diff)
                })
            })
            .buffer_unordered(12)
            .collect::<Vec<_>>()
            .await;
        for result in results {
            changed.extend(result?);
        }
        let previous = old.files.iter().map(|(name, file)| (file.file(name), true));
        for (file, owned) in previous.chain(
            old.retired_files
                .iter()
                .chain(&manifest.legacy_files)
                .cloned()
                .map(|file| (file, false)),
        ) {
            check(cancel)?;
            let key = file.path.to_uppercase();
            if current.contains(&key) || instance::private(&file.path) {
                continue;
            }
            if (owned && under(root, &file.path)?.is_file()) || (!owned && file.matches(root)?) {
                extras.insert(file.path.clone());
            }
            retired.insert((key, file.sha256.clone()), file);
        }
        Ok(Self {
            changed,
            extras,
            retired: retired.into_values().collect(),
        })
    }
    fn assets<'a>(&self, manifest: &'a Manifest) -> Vec<&'a Asset> {
        manifest
            .assets
            .iter()
            .filter(|a| a.covers.iter().any(|name| self.changed.contains(name)))
            .collect()
    }
}

pub(super) fn removed(old: &Receipt, manifest: &Manifest) -> Option<String> {
    fn stem(path: &str) -> Option<String> {
        let path = path.to_lowercase();
        let name = path
            .strip_prefix("mods/")?
            .strip_suffix(".jar")?
            .rsplit('/')
            .next()?;
        let mut pieces = name.split('-');
        let mut head = pieces.next()?.to_owned();
        for part in pieces.take_while(|p| !p.starts_with(|c: char| c.is_ascii_digit())) {
            head.push('-');
            head.push_str(part)
        }
        Some(head)
    }
    let stems: HashSet<_> = manifest
        .files
        .iter()
        .filter_map(|f| stem(&f.path))
        .collect();
    let paths: HashSet<_> = manifest
        .files
        .iter()
        .map(|f| f.path.to_lowercase())
        .collect();
    let mut gone: Vec<_> = old
        .files
        .keys()
        .filter(|name| {
            stem(name).is_some_and(|s| !stems.contains(&s))
                || name.to_lowercase().starts_with("kubejs/startup_scripts/")
                    && !paths.contains(&name.to_lowercase())
        })
        .collect();
    if gone.is_empty() {
        return None;
    }
    gone.sort_by_cached_key(|s| s.to_uppercase());
    let count = gone.len();
    let kind = match gone.iter().filter(|n| stem(n).is_some()).count() {
        0 => "скрипты, добавлявшие блоки и предметы",
        n if n == count => "моды",
        _ => "моды и скрипты",
    };
    let names = gone
        .iter()
        .take(3)
        .filter_map(|s| Path::new(s).file_stem()?.to_str())
        .collect::<Vec<_>>()
        .join(", ");
    let rest = if count > 3 {
        format!(" и ещё {}", count - 3)
    } else {
        String::new()
    };
    Some(format!(
        "Обновление убрало из сборки {kind} ({count}): {names}{rest}. Всё, что они поставили в ваших мирах, пропадёт при следующем открытии."
    ))
}

pub(super) fn include(path: &str, managed: bool) -> bool {
    let p = path.to_lowercase();
    match top(&p) {
        "mods" | "config" | "kubejs" | "scripts" | "defaultconfigs" | "resourcepacks" | "data"
        | "patchouli_books" => (),
        "portable-pack.json" | "options.txt" => return !p.contains('/'),
        _ => return false,
    }
    !p.ends_with(".lock")
        && ![
            "/logs/",
            "/saves/",
            "/screenshots/",
            "/crash-reports/",
            "/local/",
            "/xaero/",
            "/search_index/",
        ]
        .iter()
        .any(|s| p.contains(s))
        && (managed || !transfer::private(&p))
}

pub(super) fn unpack(
    archive: &Path,
    target: &Path,
    asset: &Asset,
    files: &HashMap<&str, &PackFile>,
    cancel: &AtomicBool,
) -> Result<()> {
    if asset.kind == "jar" {
        let dst = under(target, &asset.covers[0])?;
        fs::create_dir_all(dst.parent().unwrap())?;
        fs::rename(archive, dst)?;
        return Ok(());
    }
    unpack_zip(
        File::open(archive)?,
        asset,
        files,
        cancel,
        |name, entry, size| {
            let dst = under(target, name)?;
            fs::create_dir_all(dst.parent().unwrap())?;
            copy_checked(entry, File::create_new(&dst)?, size, cancel)
        },
    )
}

pub(super) fn unpack_zip(
    archive: impl Read + std::io::Seek,
    asset: &Asset,
    files: &HashMap<&str, &PackFile>,
    cancel: &AtomicBool,
    mut extract: impl FnMut(&str, &mut dyn Read, u64) -> Result<String>,
) -> Result<()> {
    let mut required: HashSet<_> = asset.covers.iter().map(String::as_str).collect();
    let mut zip = zip::ZipArchive::new(archive)?;
    ensure!(zip.len() <= 100_000, "Избыточное число записей ZIP");
    for i in 0..zip.len() {
        check(cancel)?;
        let mut entry = zip.by_index(i)?;
        let name = entry.name()?.trim_end_matches('/').to_owned();
        payload(&name)?;
        ensure!(!entry.is_symlink());
        if entry.is_dir() {
            continue;
        }
        ensure!(
            required.remove(name.as_str()),
            "Неожиданный файл в ZIP: {name}"
        );
        let spec = files.get(name.as_str()).context("Нет хеша для файла")?;
        ensure!(
            spec.size_bytes == entry.size(),
            "Размер файла {name} не совпадает"
        );
        let digest = extract(&name, &mut entry, spec.size_bytes)?;
        ensure!(
            digest.eq_ignore_ascii_case(&spec.sha256),
            "Повреждён файл {name}"
        );
    }
    ensure!(required.is_empty(), "Архив неполный");
    Ok(())
}

const REPAIRING: &str = "Восстановление сборки";

/// The HTTP callback gives deltas for a single response body. A failed
/// download or extraction must withdraw only that file's contribution.
struct Batch {
    retained: Vec<u64>,
    bytes: u64,
}
impl Batch {
    fn new(count: usize) -> Self {
        Self {
            retained: vec![0; count],
            bytes: 0,
        }
    }
    fn update(&mut self, index: usize, size: u64, delta: Option<u64>) -> u64 {
        let previous = self.retained[index];
        let current = delta.map_or(0, |n| previous.saturating_add(n).min(size));
        self.retained[index] = current;
        self.bytes = self.bytes.saturating_sub(previous).saturating_add(current);
        self.bytes
    }
}

fn report_download(out: Reporter<'_>, total: u64, retained: u64, verified: bool) {
    if total == 0 {
        return;
    }
    // Even the final byte still needs a digest check. For totals above 2^53
    // the unverified fraction could otherwise round up to exactly 1.0.
    let downloaded = if verified {
        total
    } else {
        retained.min(total - 1)
    };
    let fraction = if verified {
        1.0
    } else {
        (downloaded as f64 / total as f64).min(1.0_f64.next_down())
    };
    out(Progress {
        message: "Загрузка сборки".into(),
        fraction: Some(fraction),
        downloaded,
        total,
    });
}

fn report_repair(out: Reporter<'_>, step: usize, steps: usize) {
    if step.is_multiple_of(64) || step >= steps - 1 {
        out(Progress {
            message: REPAIRING.into(),
            fraction: Some(step as f64 / steps as f64),
            ..Default::default()
        });
    }
}

pub(super) struct Job<'a> {
    pub source: &'a Source,
    pub http: &'a Http,
    pub cancel: &'a AtomicBool,
    pub progress: Reporter<'a>,
}
#[derive(Debug)]
struct PublicationChanged;
impl std::error::Error for PublicationChanged {}
impl std::fmt::Display for PublicationChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Состав сборки изменился после проверки. Нажмите «Играть» ещё раз.")
    }
}
impl Job<'_> {
    async fn fetch_asset(
        &self,
        url: &str,
        jar: &Path,
        asset: &Asset,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        #[cfg(all(test, reference_qa))]
        if let Some(bytes) = replay::response(url).await? {
            ensure!(asset.size_bytes == bytes.len() as u64 && eq(&sha(&bytes), &asset.sha256));
            write_atomic(jar, &bytes)?;
            progress(bytes.len() as u64);
            return Ok(());
        }
        self.http
            .download(
                url,
                jar,
                Some(asset.size_bytes),
                Some(&asset.sha256),
                self.cancel,
                progress,
            )
            .await
    }
    pub async fn download(
        &self,
        stage: &Path,
        manifest: &Manifest,
        assets: &[&Asset],
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        let files: HashMap<_, _> = manifest
            .files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        let dest = under(stage, "payload")?;
        fs::create_dir_all(&dest)?;
        let width = self.http.limits().width().clamp(1, 8);
        let failed = AtomicBool::new(false);
        let batch = Mutex::new(Batch::new(assets.len()));
        let mut jobs = stream::iter(assets.iter().copied().enumerate())
            .take_while(|_| futures_util::future::ready(!failed.load(Ordering::Acquire)))
            .map(|(index, asset)| {
                let files = &files;
                let dest = &dest;
                let batch = &batch;
                async move {
                    check(self.cancel)?;
                    let jar = under(stage, &format!("{}.download", sha(asset.name.as_bytes())))?;
                    let url = self.source.url(&asset.name)?;
                    let report = |delta| {
                        // Serialize publication with accounting so concurrent
                        // producers cannot deliver an older snapshot last.
                        let mut batch = batch.lock().unwrap_or_else(|e| e.into_inner());
                        progress(batch.update(index, asset.size_bytes, delta));
                    };
                    self.fetch_asset(&url, &jar, asset, &|n| report(Some(n)))
                        .await
                        .inspect_err(|_| report(None))
                        .map_err(|err| {
                            let reason = err.to_string();
                            if reason.contains("404")
                                || reason.contains("410")
                                || reason.contains("Файл не найден на GitHub")
                            {
                                err.context(PublicationChanged)
                            } else {
                                err
                            }
                        })?;
                    let dest = dest.to_owned();
                    let asset = asset.clone();
                    let covered: Vec<_> = asset
                        .covers
                        .iter()
                        .map(|s| files[s.as_str()].clone())
                        .collect();
                    work(self.http, self.cancel, move |cancel| {
                        let index = covered
                            .iter()
                            .map(|file| (file.path.as_str(), file))
                            .collect();
                        unpack(&jar, &dest, &asset, &index, cancel)?;
                        if jar.try_exists()? {
                            fs::remove_file(jar)?;
                        }
                        Ok(())
                    })
                    .await
                    .inspect_err(|_| report(None))
                }
            })
            .buffer_unordered(width);
        let mut failure = None;
        while let Some(result) = jobs.next().await {
            if let Err(err) = result {
                if failure.is_none() {
                    failure = Some(err);
                }
                // Do not issue new requests after an error. Drain dispatched jobs.
                failed.store(true, Ordering::Release);
            }
        }
        if let Some(err) = failure {
            return Err(err);
        }
        Ok(())
    }
    pub(super) async fn install(
        &self,
        library: &Library,
        root: &Path,
        old: &Receipt,
    ) -> Result<(Receipt, Option<String>, Option<ai::Plan>)> {
        let repairing = under(root, PENDING)?.try_exists()?;
        (self.progress)(Progress {
            message: if repairing {
                REPAIRING
            } else {
                "Проверка сборки"
            }
            .into(),
            ..Default::default()
        });
        let manifest = fetch(self.source, self.http, self.cancel).await?;
        let diff = Diff::compare(root, &manifest, old, self.http, self.cancel).await?;
        // ComputeDiff just read every listed file, including same-size files
        // with unchanged mtimes. A verified, unchanged inventory has no write
        // plan to recheck, no payload to stage and no receipt to replace.
        if diff.changed.is_empty()
            && diff.extras.is_empty()
            && old.has_complete_launcher_paths
            && old.revision == manifest.revision
            && old.required_launcher_features == manifest.required_launcher_features
            && old.retired_files == diff.retired
            && old.files.len() == manifest.files.len()
            && old.files.contains_key(DESCRIPTOR)
            && manifest.files.iter().all(|f| {
                old.files
                    .get(&f.path)
                    .is_some_and(|s| s.size_bytes == f.size_bytes && eq(&f.sha256, &s.sha256))
            })
            && !under(root, PENDING)?.try_exists()?
            && load::<Source>(&under(root, MARKER)?, 65536).is_ok_and(|s| s == *self.source)
            && ai::Plan::read(library, &manifest.files, root, None)?.is_none()
        {
            check(self.cancel)?;
            instance::ensure_structure(root)?;
            (self.progress)(Progress {
                message: "Сборка актуальна".into(),
                fraction: Some(1.),
                ..Default::default()
            });
            return Ok((old.clone(), None, None));
        }
        let mut total = 0u64;
        let (small, big): (Vec<_>, Vec<_>) = diff.assets(&manifest).into_iter().partition(|a| {
            a.size_bytes <= LIMIT && a.covers.iter().any(|p| p.starts_with("launcher/"))
        });
        for a in small.iter().chain(&big) {
            total = total
                .checked_add(a.size_bytes)
                .context("Слишком большая загрузка")?;
        }
        let space = manifest
            .files
            .iter()
            .filter(|f| diff.changed.contains(&f.path))
            .fold(total, |n, f| n.saturating_add(f.size_bytes));
        free_space(root, space)?;
        let download_stage = maintenance::DownloadStage::new(library)?;
        let stage = &download_stage.stage;
        let payload_root = under(&stage.0, "payload")?;
        let pack_total = total;
        let prefetched: u64 = small.iter().map(|asset| asset.size_bytes).sum();
        self.download(&stage.0, &manifest, &small, &|_| {}).await?;
        let plan = ai::Plan::read(library, &manifest.files, root, Some(&payload_root))?;
        if let Some(ai) = &plan {
            total = total
                .checked_add(ai.pending()?)
                .context("Слишком большая загрузка")?;
        }
        let tick = |position| report_download(self.progress, total, position, false);
        tick(prefetched);
        self.download(&stage.0, &manifest, &big, &|position| {
            tick(prefetched.saturating_add(position))
        })
        .await?;
        if let Some(ai) = &plan {
            ai.ensure(self.http, self.cancel, &|position| {
                tick(pack_total.saturating_add(position))
            })
            .await?;
        }
        check(self.cancel)?;
        (self.progress)(Progress {
            message: "Проверка файлов сборки".into(),
            ..Default::default()
        });
        if Diff::compare(root, &manifest, old, self.http, self.cancel).await? != diff {
            return Err(PublicationChanged.into());
        }
        let _disk = self.http.limits().disk().await;
        let _cpu = self.http.limits().cpu().await;
        fs::create_dir_all(root)?;
        let pending = under(root, PENDING)?;
        let steps = diff.changed.len() + diff.extras.len() + 1;
        let repair = |step: usize| {
            if repairing {
                report_repair(self.progress, step, steps);
            }
        };
        repair(0);
        if !diff.changed.is_empty() || !diff.extras.is_empty() {
            save(
                &pending,
                &json!({"schemaVersion":1,"revision":manifest.revision}),
            )?;
        }
        for (i, path) in diff.changed.iter().enumerate() {
            check(self.cancel)?;
            instance::preserve_archive(root, path, old)?;
            replace_file(&under(&payload_root, path)?, &under(root, path)?, false)?;
            repair(i + 1);
        }
        for (i, path) in diff.extras.iter().enumerate() {
            check(self.cancel)?;
            instance::preserve_archive(root, path, old)?;
            let real = under(root, path)?;
            fs::remove_file(&real)?;
            for parent in real.ancestors().skip(1).take_while(|p| *p != root) {
                if fs::remove_dir(parent).is_err() {
                    break;
                }
            }
            repair(diff.changed.len() + i + 1);
        }
        let mut receipt = Receipt {
            schema_version: 1,
            revision: manifest.revision.clone(),
            has_complete_launcher_paths: true,
            retired_files: diff.retired,
            required_launcher_features: manifest.required_launcher_features.clone(),
            ..Default::default()
        };
        for file in &manifest.files {
            check(self.cancel)?;
            let stamp = Stamp::for_file(&under(root, &file.path)?)?;
            ensure!(
                stamp.size_bytes == file.size_bytes
                    && stamp.sha256.eq_ignore_ascii_case(&file.sha256),
                "Не совпадает хеш {}",
                file.path
            );
            receipt.files.insert(file.path.clone(), stamp);
        }
        ensure!(receipt.files.contains_key(DESCRIPTOR));
        Descriptor::from_dir(root)?;
        save(&under(root, RECEIPT)?, &receipt)?;
        let mut marker = serde_json::to_value(self.source)?;
        marker["schemaVersion"] = json!(1);
        save(&under(root, MARKER)?, &marker)?;
        instance::ensure_structure(root)?;
        if ordinary(&pending)? {
            fs::remove_file(pending)?;
        }
        repair(steps);
        report_download(self.progress, total, total, true);
        Ok((receipt, removed(old, &manifest), plan))
    }
}

impl Library {
    pub fn pack_hash(&self, path: &str, cancel: &AtomicBool) -> Result<String> {
        let root = self.pack(path)?;
        if !root.is_dir() {
            return Ok("missing".into());
        }
        let r = Receipt::read(&root)?;
        self.compatibility_hash(path, r.as_ref(), cancel)
    }
    pub async fn prepare(
        &self,
        catalog: &Catalog,
        path: &str,
        http: &Http,
        progress: Reporter<'_>,
        cancel: &AtomicBool,
    ) -> Result<PreparedPack> {
        check(cancel)?;
        let lease = Arc::new(self.play_lease(path, cancel).await?);
        self.stopped(path)?;
        let root = self.pack(path)?;
        let source = self.source(catalog, path)?;
        // A torn JSON write carries no ownership or offline authority. Rebuild
        // solely from a verified remote snapshot, never from partial rows.
        // Preserve hard failures for unsafe paths and unsupported features.
        let mut receipt = match Receipt::read(&root) {
            Err(e)
                if source.is_some()
                    && e.downcast_ref::<serde_json::Error>()
                        .is_some_and(|json| json.is_eof() || json.is_syntax()) =>
            {
                None
            }
            other => other?,
        };
        let mut warning = None;
        let mut ai = None;
        if let Some(src) = &source {
            let job = Job {
                source: src,
                http,
                cancel,
                progress,
            };
            match job
                .install(self, &root, receipt.as_ref().unwrap_or(&Receipt::default()))
                .await
            {
                Ok((r, w, p)) => {
                    receipt = Some(r);
                    warning = w;
                    ai = p;
                    self.previews
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(path);
                }
                Err(err) => {
                    check(cancel)?;
                    let reason = format!("{err:#}");
                    if err.is::<Incompatible>()
                        || receipt.is_none()
                        || err.is::<PublicationChanged>()
                    {
                        return Err(err);
                    }
                    receipt
                        .as_ref()
                        .unwrap()
                        .verify(&root, cancel)
                        .context(reason)?;
                    warning = Some(format!(
                        "Источник сборки недоступен. Запускается проверенная установленная версия. {err}"
                    ));
                }
            }
        } else {
            progress(Progress {
                message: "Проверка сборки".into(),
                ..Default::default()
            });
            ensure!(
                !under(&root, PENDING)?.try_exists()?,
                "Не завершено обновление сборки."
            );
            if let Some(r) = &receipt {
                r.verify(&root, cancel)?;
                if catalog.retired(path) {
                    warning = Some(
                        "Сборки больше нет в каталоге. Запускается установленная версия.".into(),
                    );
                }
            } else {
                ensure!(
                    !catalog.known(path) && !under(&root, MARKER)?.try_exists()?,
                    "Нет проверенной установленной версии."
                );
                self.auto_manifest(path, http, cancel).await?;
            }
        }
        if let Some(r) = receipt.as_ref()
            && ai.is_none()
        {
            let files: Vec<_> = r
                .files
                .iter()
                .map(|(name, stamp)| stamp.file(name))
                .collect();
            ai = ai::Plan::read(self, &files, &root, None)?;
            if let Some(plan) = &ai {
                plan.ensure(http, cancel, &|_| {}).await?;
            }
        }
        let _disk = http.limits().disk().await;
        let _cpu = http.limits().cpu().await;
        let descriptor = Descriptor::from_dir(&root)?;
        progress(Progress {
            message: "Подготовка экземпляра".into(),
            ..Default::default()
        });
        self.stopped(path)?;
        let game = self.prepare_instance(path, &descriptor, receipt.as_ref(), cancel)?;
        let hash = self.compatibility_hash(path, receipt.as_ref(), cancel)?;
        Ok(PreparedPack {
            pack_dir: root,
            instance_dir: game,
            descriptor,
            hash,
            revision: receipt.map(|r| r.revision),
            source,
            warning,
            ai,
            _lease: lease,
        })
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    #[test]
    fn rejected_asset_withdraws_only_its_own_credit() {
        let mut batch = Batch::new(3);
        assert_eq!(batch.update(0, 100, Some(60)), 60);
        assert_eq!(batch.update(1, 200, Some(100)), 160);
        assert_eq!(batch.update(1, 200, None), 60);
        assert_eq!(batch.update(1, 200, Some(20)), 80);
        assert_eq!(batch.update(2, 50, Some(u64::MAX)), 130);
        assert_eq!(batch.update(2, 50, Some(50)), 130);
        assert_eq!(batch.update(1, 200, None), 110);
    }

    #[test]
    fn retained_model_position_can_repeat_or_fall_before_verification() {
        let rows = Mutex::new(Vec::new());
        let publish = |p: Progress| rows.lock().unwrap().push(p);
        let pack = 100;
        for position in [100, 100, 20, 900] {
            report_download(&publish, 1000, pack + position, false);
        }
        report_download(&publish, 1000, 1000, true);
        let rows = rows.into_inner().unwrap();
        assert_eq!(rows.len(), 5);
        for (row, n) in rows.iter().zip([200, 200, 120, 999, 1000]) {
            assert_eq!((row.downloaded, row.total), (n, 1000));
            assert_eq!(row.fraction, Some(n as f64 / 1000.));
        }
    }

    #[test]
    fn empty_and_very_large_downloads_do_not_finish_early() {
        for verified in [false, true] {
            report_download(&|_| panic!("no transferred bytes"), 0, 0, verified);
        }
        report_download(
            &|row| {
                assert_eq!(row.downloaded, u64::MAX - 1);
                assert!(row.fraction.unwrap() < 1.0);
            },
            u64::MAX,
            u64::MAX,
            false,
        );
    }

    #[test]
    fn repair_reports_file_steps_and_reserves_the_final_receipt() {
        let steps = Mutex::new(Vec::new());
        for i in 0..=66 {
            report_repair(
                &|row| {
                    assert_eq!(row.message, "Восстановление сборки");
                    assert_eq!((row.downloaded, row.total), (0, 0));
                    steps.lock().unwrap().push(row.fraction.unwrap());
                },
                i,
                66,
            );
        }
        assert_eq!(steps.into_inner().unwrap(), [0., 64. / 66., 65. / 66., 1.]);
    }
}
