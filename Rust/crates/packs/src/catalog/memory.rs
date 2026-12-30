//! Preview only. An estimate never grants permission to install or launch a pack.
use super::*;

#[derive(Debug, PartialEq, Eq)]
pub struct MemoryPreview {
    pub minecraft_version: String,
    pub mod_count: usize,
    pub mod_bytes: u64,
    pub asset_bytes: u64,
    pub ai_reserve_mb: u32,
}

fn published(
    files: &[PackFile],
    minecraft_version: Option<&str>,
    mod_count: Option<usize>,
) -> Result<Option<MemoryPreview>> {
    let (mut jars, mut mod_bytes, mut asset_bytes) = (0, 0u64, 0u64);
    for file in files {
        let path = file.path.replace('\\', "/").to_ascii_lowercase();
        let total = if path.starts_with("mods/") && path.ends_with(".jar") {
            jars += 1;
            &mut mod_bytes
        } else if path.starts_with("resourcepacks/") || path.starts_with("shaderpacks/") {
            &mut asset_bytes
        } else {
            continue;
        };
        *total = total
            .checked_add(file.size_bytes)
            .context("Превышен размер сборки")?;
    }
    // An empty manifest estimate and an installed vanilla pack mean different
    // things in 558. Only a local measurement can assert zero mods.
    Ok((jars > 0).then(|| MemoryPreview {
        minecraft_version: minecraft_version.unwrap_or_default().trim().to_owned(),
        mod_count: mod_count.unwrap_or_default().max(jars),
        mod_bytes,
        asset_bytes,
        ai_reserve_mb: 0,
    }))
}

fn metadata_assets<'a>(manifest: &'a Manifest, root: &Path) -> Result<Vec<&'a Asset>> {
    let mut missing = HashSet::new();
    let mut remaining = LIMIT;
    for file in &manifest.files {
        if file.path.starts_with("launcher/") {
            remaining = remaining
                .checked_sub(file.size_bytes)
                .context("Метаданные сборки слишком велики")?;
            if !file.matches(root)? {
                missing.insert(file.path.as_str());
            }
        }
    }
    let mut selected = vec![];
    remaining = LIMIT;
    for asset in &manifest.assets {
        if asset.covers.iter().any(|p| missing.contains(p.as_str())) {
            ensure!(
                asset.covers.iter().all(|p| p.starts_with("launcher/")),
                "Архив метаданных также содержит игровые файлы"
            );
            remaining = remaining
                .checked_sub(asset.size_bytes)
                .context("Архивы метаданных сборки слишком велики")?;
            selected.push(asset);
        }
    }
    Ok(selected)
}

impl Library {
    pub async fn preview_memory(
        &self,
        catalog: &Catalog,
        name: &str,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<Option<MemoryPreview>> {
        self.preview_memory_when_ready(catalog, name, http, cancel, || {})
            .await
    }
    pub async fn preview_memory_when_ready(
        &self,
        catalog: &Catalog,
        name: &str,
        http: &Http,
        cancel: &AtomicBool,
        ready: impl FnOnce(),
    ) -> Result<Option<MemoryPreview>> {
        check(cancel)?;
        let Some(source) = self.source(catalog, name)? else {
            ready();
            return Ok(None);
        };
        let manifest = self
            .preview_manifest(&source, catalog.find(name), http, cancel)
            .await?;
        // AI metadata may take longer. It is optional for enabling Play.
        ready();
        let job = sync::Job {
            source: &source,
            http,
            cancel,
            progress: &|_| {},
        };
        self.weigh(&manifest, &self.pack(name)?, &job).await
    }

    async fn weigh(
        &self,
        manifest: &Manifest,
        root: &Path,
        job: &sync::Job<'_>,
    ) -> Result<Option<MemoryPreview>> {
        check(job.cancel)?;
        let Some(mut preview) = published(
            &manifest.files,
            manifest.minecraft_version.as_deref(),
            manifest.mod_count,
        )?
        else {
            return Ok(None);
        };
        if manifest
            .files
            .iter()
            .any(|f| f.path == "launcher/local-ai.json")
        {
            let assets = metadata_assets(manifest, root)?;
            let stage = maintenance::DownloadStage::new(self)?;
            job.download(&stage.stage.0, manifest, &assets, &|_| {})
                .await?;
            check(job.cancel)?;
            let extracted = under(&stage.stage.0, "payload")?;
            // Verify the declared recipe, mod binding and digests via the
            // launch validator. Never run Plan::ensure for a preview.
            let plan = ai::Plan::read(self, &manifest.files, root, Some(&extracted))?
                .context("Не найдены параметры локального ИИ")?;
            preview.ai_reserve_mb = plan.reserve_memory_mb();
        }
        Ok(Some(preview))
    }
}

#[cfg(test)]
mod tests;
