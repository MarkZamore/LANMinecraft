//! A clean install keeps verified startup data in memory until the player
//! asks for an operation which needs storage. Nothing here authorizes Play.
use super::*;
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};

// A remote catalog must not be able to grow the optional preview cache
// indefinitely. Cards are still displayed when the cache budget is exhausted.
const MAX_CACHE: usize = 32 << 20;

// The legacy Launch and card JSON records contain the same manifest. Keep
// one compressed copy per source and the original ZIP with no base64 overhead.
struct Preview {
    source: Source,
    compressed: Arc<[u8]>,
    card: Option<(CatalogEntry, Vec<u8>)>,
}

#[derive(Default)]
struct Pending {
    bytes: usize,
    previews: HashMap<String, Preview>,
    history: Option<Vec<u8>>,
    catalog: Option<Catalog>,
}

#[derive(Clone, Default)]
pub(crate) struct Cache(Arc<Mutex<Option<Pending>>>);

fn decode(bytes: &[u8]) -> Result<String> {
    let mut raw = String::new();
    DeflateDecoder::new(bytes)
        .take(LIMIT + 1)
        .read_to_string(&mut raw)?;
    ensure!(raw.len() as u64 <= LIMIT);
    Ok(raw)
}

impl Cache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Pending>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn active(&self) -> bool {
        self.lock().is_some()
    }

    pub(super) fn read(&self, source: &Source) -> Result<Option<String>> {
        let compressed = self
            .lock()
            .as_ref()
            .and_then(|p| p.previews.get(&source.key().to_ascii_lowercase()))
            .map(|p| p.compressed.clone());
        compressed.as_deref().map(decode).transpose()
    }

    pub(super) fn remember(&self, source: &Source, raw: &str) -> Result<bool> {
        if !self.active() {
            return Ok(false);
        }
        source.validate()?;
        ensure!(raw.len() as u64 <= LIMIT);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(raw.as_bytes())?;
        let compressed = encoder.finish()?;
        let mut guard = self.lock();
        let Some(pending) = guard.as_mut() else {
            return Ok(false);
        };
        let key = source.key().to_ascii_lowercase();
        if let Some(old) = pending.previews.remove(&key) {
            pending.bytes -= old.compressed.len() + old.card.map_or(0, |(_, zip)| zip.len());
        }
        if pending.bytes + compressed.len() <= MAX_CACHE {
            pending.bytes += compressed.len();
            pending.previews.insert(
                key,
                Preview {
                    source: source.clone(),
                    compressed: compressed.into(),
                    card: None,
                },
            );
        }
        Ok(true)
    }
}

impl Library {
    pub fn defer_cache(mut self, get: EmbeddedSeed) -> Self {
        self.assets = None;
        self.embedded = Some(get);
        self.deferred = Cache(Arc::new(Mutex::new(Some(Pending::default()))));
        self
    }

    pub fn cache_history(&self, bytes: &[u8]) -> Result<()> {
        ensure!(bytes.len() <= 2 << 20);
        if let Some(pending) = self.deferred.lock().as_mut() {
            pending.history = Some(bytes.to_vec());
            return Ok(());
        }
        write_atomic(&self.dir("Launcher/Changelog.md")?, bytes)
    }

    pub(super) fn save_catalog(&self, catalog: &Catalog) -> Result<()> {
        if let Some(pending) = self.deferred.lock().as_mut() {
            pending.catalog = Some(catalog.clone());
            return Ok(());
        }
        save(&self.library("catalog.json")?, catalog)
    }

    pub(super) fn save_bundle(
        &self,
        entry: &CatalogEntry,
        raw: String,
        bytes: Vec<u8>,
    ) -> Result<()> {
        if let Some(pending) = self.deferred.lock().as_mut() {
            if let Some(preview) = pending
                .previews
                .get_mut(&entry.source.key().to_ascii_lowercase())
                && preview.card.is_none()
                && pending.bytes + bytes.len() <= MAX_CACHE
            {
                pending.bytes += bytes.len();
                preview.card = Some((entry.clone(), bytes));
            }
            return Ok(());
        }
        save(
            &self.cache(&entry.source)?,
            &super::Cache {
                entry: entry.clone(),
                manifest: raw,
                bundle: STANDARD.encode(bytes),
            },
        )
    }

    /// Switch all clones, including in-flight network requests. Serialize the
    /// handoff so an earlier preview can never replace a later disk write.
    pub fn persist_cache(&self) -> Result<()> {
        let mut state = self.deferred.lock();
        let Some(pending) = state.take() else {
            return Ok(());
        };
        let mut disk = self.clone();
        disk.deferred = Cache::default();
        let mut result = Ok(());
        if let Some(catalog) = pending.catalog {
            result = disk.save_catalog(&catalog);
        }
        if let Some(history) = pending.history {
            result = result.and(disk.cache_history(&history));
        }
        for preview in pending.previews.into_values() {
            let save_one = || {
                let raw = decode(&preview.compressed)?;
                disk.persist_launch(&preview.source, &raw)?;
                if let Some((entry, bytes)) = preview.card {
                    disk.save_bundle(&entry, raw, bytes)?;
                }
                Ok(())
            };
            result = result.and(save_one());
        }
        result
    }
}

#[test]
fn deferred_library_and_history_survive_promotion_without_early_writes() -> Result<()> {
    let stage = Stage::new(std::env::current_exe()?.parent().unwrap())?;
    let library = Library::new(&stage.0)?.defer_cache(|path| {
        ensure!(path.starts_with("LibrarySeed/") && path.ends_with(".zip"));
        Ok(b"invalid zip")
    });
    let worker = library.clone();
    let mut catalog = library.cached_catalog()?;
    catalog.packs.reverse();
    let first = &catalog.packs[0];
    assert!(library.startup_card(first).is_err());
    library.save_catalog(&catalog)?;
    worker.cache_history(b"history")?;
    let mut member = Membership::default();
    assert!(member.add(&first.relative_path));
    let builds = worker.builds(&catalog, &member)?;
    assert_eq!(builds.len(), 1);
    assert!(!builds[0].installed);
    assert!(!library.minecraft.exists());
    library.persist_cache()?;
    assert_eq!(worker.cached_catalog()?.packs, catalog.packs);
    let history = library.dir("Launcher/Changelog.md")?;
    assert_eq!(fs::read(&history)?, b"history");
    worker.cache_history(b"later")?;
    library.persist_cache()?;
    assert_eq!(fs::read(&history)?, b"later");
    Ok(())
}
