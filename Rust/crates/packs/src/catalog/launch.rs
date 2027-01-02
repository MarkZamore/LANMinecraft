//! Startup metadata is independent of the image bundle. It can populate a
//! controls preview. Game installation always requests a fresh manifest.
use super::*;

type Gate = Arc<tokio::sync::Mutex<Option<String>>>;
#[derive(Debug)]
struct InvalidManifest;
impl std::fmt::Display for InvalidManifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Некорректный манифест сборки")
    }
}

#[test]
fn play_priority_only_definitive_manifest_errors_block_launch() {
    let offline = anyhow::anyhow!("timeout");
    let bad = anyhow::anyhow!("повреждение").context(InvalidManifest);
    for installed in [true, false] {
        assert!(Library::launch_preview_error(&offline, installed).is_none());
        assert!(Library::launch_preview_error(&Incompatible.into(), installed).is_some());
    }
    assert!(Library::launch_preview_error(&bad, true).is_none());
    assert_eq!(
        Library::launch_preview_error(&bad, false).unwrap(),
        "Не удалось проверить сборку. Версию выбранной сборки не удалось проверить. Перезапустите лаунчер с доступом к интернету."
    );
}
pub(crate) type Requests = Arc<Mutex<HashMap<String, Gate>>>;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    source: Source,
    manifest: String,
}

#[test]
fn deferred_manifest_reuses_verified_source_across_workers_and_play() -> Result<()> {
    let stage = Stage::new(std::env::current_exe()?.parent().unwrap())?;
    let library = Library::new(&stage.0)?.defer_cache(|_| bail!("unexpected seed"));
    let entry = Catalog::seed()?.packs.remove(0);
    let source = entry.source.clone();
    let raw = r#"{"schemaVersion":1,"files":[],"assets":[]}"#;
    library.remember_launch(&source, raw)?;
    let worker = library.clone();
    assert_eq!(worker.read_launch(&source)?, raw);
    worker.save_bundle(&entry, raw.into(), vec![1, 2, 3])?;
    assert!(!library.minecraft.exists());
    worker.persist_cache()?;
    assert_eq!(Library::new(&stage.0)?.read_launch(&source)?, raw);
    let card: Cache = load(&library.cache(&source)?, LIMIT)?;
    assert_eq!(card.entry, entry);
    assert_eq!(card.manifest, raw);
    assert_eq!(STANDARD.decode(card.bundle)?, [1, 2, 3]);
    Ok(())
}

#[cfg(all(test, reference_qa))]
#[test]
fn launch_cache_preserves_case_sensitive_558_aliases_and_rejects_cross_source_metadata()
-> Result<()> {
    let dir = fs::canonicalize(std::env::var("LM_PACK_QA_ROOT")?)?;
    ensure!(dir.ends_with("artifacts/agent-runs/rust-migration/packs"));
    let local = Stage::new(&dir)?;
    let library = Library::new(&local.0)?;
    let catalog = Catalog::parse(&read(&dir.join("catalog.json"), LIMIT)?)?;
    for (n, entry) in catalog.packs.iter().enumerate() {
        let raw = String::from_utf8(read(&dir.join(format!("{n}.json")), LIMIT)?)?;
        let expected = Manifest::decode(raw.as_bytes())?;
        library.remember_launch(&entry.source, &raw)?;
        assert_eq!(raw, library.read_launch(&entry.source)?);
        let fallback = library.fallback(&entry.source, Some(entry))?;
        assert_eq!(expected.revision, fallback.revision);
    }
    assert_eq!(fs::read_dir(library.library("Launch")?)?.count(), 27);
    let seed = Catalog::seed()?;
    for old in &seed.packs {
        let active = catalog
            .packs
            .iter()
            .find(|entry| entry.accepts_id(&old.id))
            .unwrap();
        assert_eq!(
            library.read_launch(&old.source)?,
            library.read_launch(&active.source)?
        );
    }
    let first = &catalog.packs[0];
    let another = &catalog.packs[1];
    fs::copy(
        library.launch_file(&another.source)?,
        library.launch_file(&first.source)?,
    )?;
    assert!(library.fallback(&first.source, Some(first)).is_err());
    let manifest = library.read_launch(&seed.packs[0].source)?;
    let legacy = library.cache(&first.source)?;
    save(
        &legacy,
        &json!({"entry":first,"manifest":manifest,"bundle":"not needed"}),
    )?;
    library.fallback(&first.source, Some(first))?;
    assert_eq!(library.read_launch(&first.source)?, manifest);
    Ok(())
}
#[derive(Deserialize)]
struct Legacy {
    entry: CatalogEntry,
    manifest: String,
}
impl Library {
    /// A failed download or optional preview must leave a fresh Play retry
    /// available. Only definitive rejection of a published manifest blocks it.
    pub fn launch_preview_error(error: &anyhow::Error, installed: bool) -> Option<String> {
        (error.is::<Incompatible>() || (!installed && error.is::<InvalidManifest>()))
            .then(|| "Не удалось проверить сборку. Версию выбранной сборки не удалось проверить. Перезапустите лаунчер с доступом к интернету.".into())
    }

    fn launch_file(&self, source: &Source) -> Result<PathBuf> {
        source.validate()?;
        self.library(&format!("Launch/{}.json", sha(source.key().as_bytes())))
    }
    fn read_launch(&self, source: &Source) -> Result<String> {
        if let Some(raw) = self.deferred.read(source)? {
            return Ok(raw);
        }
        let saved: Snapshot = load(&self.launch_file(source)?, 3 * LIMIT)?;
        ensure!(saved.source == *source, "Изменился источник сборки.");
        Ok(saved.manifest)
    }
    fn store_launch(&self, source: &Source, raw: &str) -> Result<()> {
        let path = self.launch_file(source)?;
        if self.read_launch(source).is_ok_and(|old| old == raw) {
            return Ok(());
        }
        let data = serde_json::to_vec(&json!({"source":source,"manifest":raw}))?;
        ensure!(data.len() <= 3 * LIMIT as usize);
        write_atomic(&path, &data)
    }
    fn remember_launch(&self, source: &Source, raw: &str) -> Result<()> {
        if self.deferred.remember(source, raw)? {
            return Ok(());
        }
        self.persist_launch(source, raw)
    }
    pub(super) fn persist_launch(&self, source: &Source, raw: &str) -> Result<()> {
        self.store_launch(source, raw)?;
        // GitHub aliases differing only by case share one request. 558 keyed
        // their on-disk files by the original spelling in the seed and index.
        for entry in Catalog::seed()?.packs {
            if source != &entry.source && eq(&source.key(), &entry.source.key()) {
                self.store_launch(&entry.source, raw)?;
            }
        }
        Ok(())
    }

    pub(super) async fn startup_manifest(
        &self,
        source: &Source,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<(String, Manifest)> {
        let gate = self
            .startup
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(source.key().to_ascii_lowercase())
            .or_default()
            .clone();
        let mut digest = gate.lock().await;
        check(cancel)?;
        if let Some(expected) = digest.as_ref()
            && let Ok(raw) = self.read_launch(source)
            && &sha(raw.as_bytes()) == expected
        {
            let manifest = Manifest::decode(raw.as_bytes())?;
            return Ok((raw, manifest));
        }
        let url = fresh(&source.url("pack-manifest.json")?);
        let request = http.get(&url, LIMIT, cancel);
        #[cfg(test)]
        let request = crate::replies::recorded_or(&url, request);
        let bytes = tokio::time::timeout(std::time::Duration::from_secs(15), request).await??;
        check(cancel)?;
        let manifest = Manifest::decode(&bytes).context(InvalidManifest)?;
        let raw = String::from_utf8(bytes)?;
        if self.remember_launch(source, &raw).is_ok() {
            *digest = Some(sha(raw.as_bytes()));
        }
        Ok((raw, manifest))
    }
    fn fallback(&self, source: &Source, entry: Option<&CatalogEntry>) -> Result<Manifest> {
        if let Ok(raw) = self.read_launch(source)
            && let Ok(manifest) = Manifest::decode(raw.as_bytes())
        {
            return Ok(manifest);
        }
        // Legacy card caches contain a base64 preview too. Serde skips it.
        let cache: Legacy = load(&self.cache(source)?, 3 * LIMIT)?;
        let mut prior = cache.entry;
        prior.normalize(&Catalog::seed()?.packs)?;
        ensure!(
            prior.source == *source
                && entry.is_none_or(|active| active.accepts_id(&prior.id)
                    && eq(&active.relative_path, &prior.relative_path))
        );
        let checked = Manifest::decode(cache.manifest.as_bytes())?;
        let _ = self.remember_launch(source, &cache.manifest);
        Ok(checked)
    }
    pub(crate) async fn preview_manifest(
        &self,
        source: &Source,
        entry: Option<&CatalogEntry>,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<Manifest> {
        match self.startup_manifest(source, http, cancel).await {
            Ok((_, manifest)) => Ok(manifest),
            Err(err) => {
                check(cancel)?;
                self.fallback(source, entry).map_err(|_| err)
            }
        }
    }
}
