//! Disposable presentation cache. Full metadata, links and game files never
//! come from these records. A miss falls back to the original verified bundle.
use super::*;
use std::os::windows::fs::MetadataExt;

#[derive(Serialize)]
struct Tile<'a> {
    stamp: &'a PreviewStamp,
    original: (u64, u64),
    card: &'a Card,
}

#[derive(Deserialize)]
struct SavedTile {
    stamp: PreviewStamp,
    original: (u64, u64),
    card: Card,
}

fn identity(file: &Path) -> Result<(u64, u64)> {
    let meta = file.metadata()?;
    Ok((meta.len(), meta.last_write_time()))
}

fn encode(card: &Card, stamp: &PreviewStamp, original: (u64, u64)) -> Result<Vec<u8>> {
    let header = serde_json::to_vec(&Tile {
        stamp,
        original,
        card,
    })?;
    let mut bytes = u32::try_from(header.len())?.to_le_bytes().to_vec();
    bytes.extend(header);
    bytes.extend(&card.preview);
    bytes.extend(Sha256::digest(&bytes));
    Ok(bytes)
}

fn decode(
    mut bytes: Vec<u8>,
    entry: &CatalogEntry,
    original: (u64, u64),
) -> Result<(Card, PreviewStamp)> {
    ensure!(bytes.len() >= 36);
    let len = bytes.len() - 32;
    ensure!(Sha256::digest(&bytes[..len])[..] == bytes[len..]);
    bytes.truncate(len);
    let end = 4 + u32::from_le_bytes(bytes[..4].try_into()?) as usize;
    ensure!(end <= len);
    let mut tile: SavedTile = serde_json::from_slice(&bytes[4..end])?;
    ensure!(tile.original == original && tile.stamp.entry.same_card(entry));
    ensure!(valid_hex(&tile.stamp.manifest_digest));
    tile.card.preview = bytes.split_off(end);
    Ok((tile.card, tile.stamp))
}

impl Library {
    fn tile_path(&self, entry: &CatalogEntry) -> Result<PathBuf> {
        self.library(&format!("Tiles/{}.v1", sha(entry.source.key().as_bytes())))
    }

    pub fn startup_card(&self, entry: &CatalogEntry) -> Result<(Card, Option<PreviewStamp>, bool)> {
        if self.deferred.active() {
            return self.seed_card(entry).map(|card| (card, None, false));
        }
        let path = self.tile_path(entry);
        let original = self.cache(&entry.source).and_then(|p| identity(&p)).ok();
        if let (Ok(path), Some(key)) = (&path, original)
            && let Ok(bytes) = read(path, LIMIT)
            && let Ok((card, stamp)) = decode(bytes, entry, key)
        {
            return Ok((card, Some(stamp), true));
        }
        let (card, stamp) = self.cached_preview(entry)?;
        if let (Ok(path), Some(stamp), Some(key)) = (path, stamp.as_ref(), original)
            && let Ok(bytes) = encode(&card, stamp, key)
            && bytes.len() <= LIMIT as usize
            && let Some(parent) = path.parent()
            && fs::create_dir_all(parent).is_ok()
        {
            let _ = write_atomic(&path, &bytes);
        }
        Ok((card, stamp, false))
    }
}

impl Catalog {
    pub fn needs_preview_request(
        &self,
        entry: &CatalogEntry,
        stamp: Option<&PreviewStamp>,
    ) -> bool {
        // When neither host connects, keep already verified cards offline.
        // Missing cards and malformed or old online indices still use releases.
        if self.transport_offline && stamp.is_some_and(|s| s.entry.same_card(entry)) {
            return false;
        }
        !self.preview_current(entry, stamp)
    }
    fn preview_current(&self, entry: &CatalogEntry, stamp: Option<&PreviewStamp>) -> bool {
        self.online
            && stamp.is_some_and(|s| {
                s.entry.same_card(entry)
                    && self
                        .preview_hashes
                        .get(entry.source.key())
                        .and_then(Value::as_str)
                        == Some(&s.manifest_digest)
            })
    }
}

#[test]
fn shortcut_requires_online_manifest_hash_and_exact_entry() -> Result<()> {
    let mut catalog = Catalog::seed()?;
    let entry = catalog.packs[0].clone();
    let stamp = PreviewStamp {
        entry: entry.clone(),
        manifest_digest: sha(b"manifest"),
    };
    let key = entry.source.key();
    catalog.preview_hashes = json!({(key.clone()): stamp.manifest_digest});
    assert!(!catalog.preview_current(&entry, Some(&stamp)));
    catalog.transport_offline = true;
    assert!(!catalog.needs_preview_request(&entry, Some(&stamp)));
    assert!(catalog.needs_preview_request(&entry, None));
    catalog.transport_offline = false;
    catalog.online = true;
    assert!(catalog.needs_preview_request(&entry, None));
    assert!(catalog.preview_current(&entry, Some(&stamp)));
    assert!(!catalog.preview_current(&entry, None));
    let mut changed = entry.clone();
    changed.library_group = Some("Moved".into());
    assert!(catalog.preview_current(&changed, Some(&stamp)));
    changed.source.repo.push('x');
    assert!(!catalog.preview_current(&changed, Some(&stamp)));
    for bad in [
        Value::Null,
        json!("broken"),
        json!([stamp.manifest_digest]),
        json!(sha(b"changed")),
    ] {
        catalog.preview_hashes[&key] = bad;
        assert!(!catalog.preview_current(&entry, Some(&stamp)));
    }
    Ok(())
}

#[cfg(test)]
fn cache_fixture(lib: &Library, entry: &CatalogEntry, id: &str) -> Result<String> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("library.json", zip::write::SimpleFileOptions::default())?;
    serde_json::to_writer(
        &mut zip,
        &json!({
            "schemaVersion":1,"id":entry.id,"relativePath":entry.relative_path,
            "name":"Fixture","description":"Test","minecraftVersion":"1.21.1","revision":id,
            "mods":[{"id":id,"name":id,"websiteAvailable":false}]
        }),
    )?;
    zip.start_file("preview.jpg", zip::write::SimpleFileOptions::default())?;
    zip.write_all(&[0xff, 0xd8])?;
    let bytes = zip.finish()?.into_inner();
    let digest = sha(&bytes);
    let raw = json!({"revision":id,"library":{
        "revision":id,"sha256":digest,"sizeBytes":bytes.len(),"name":format!("library-{digest}.zip")
    }})
    .to_string();
    lib.save_bundle(entry, raw.clone(), bytes)?;
    Ok(sha(raw.as_bytes()))
}

#[test]
fn startup_replaces_stale_mod_tree_for_unchanged_source() -> Result<()> {
    let local = Stage::new(std::env::current_exe()?.parent().unwrap())?;
    let library = Library::new(&local.0)?;
    let mut catalog = Catalog::seed()?;
    let entry = &catalog.packs[0];
    let old = cache_fixture(&library, entry, "obsolete")?;
    assert_eq!(library.startup_card(entry)?.0.mods[0].id, "obsolete");
    let (_, stamp, hit) = library.startup_card(entry)?;
    assert!(hit);
    catalog.online = true;
    catalog.preview_hashes = json!({(entry.source.key()):old});
    assert!(!catalog.needs_preview_request(entry, stamp.as_ref()));
    let new = cache_fixture(&library, entry, "replacement")?;
    catalog.preview_hashes[entry.source.key()] = json!(new);
    assert!(catalog.needs_preview_request(entry, stamp.as_ref()));
    let reopened = Library::new(&local.0)?;
    let (card, current, hit) = reopened.startup_card(entry)?;
    assert!(!hit);
    assert_eq!(card.mods[0].id, "replacement");
    assert!(!catalog.needs_preview_request(entry, current.as_ref()));
    Ok(())
}

#[cfg(all(test, reference_qa))]
#[tokio::test]
async fn online_startup_replaces_stale_mod_tree_before_play() -> Result<()> {
    let local = Stage::new(std::env::current_exe()?.parent().unwrap())?;
    let library = Library::new(&local.0)?;
    let http = Http::new()?;
    let cancel = AtomicBool::new(false);
    let catalog = library.refresh_catalog(&http).await?;
    ensure!(catalog.online && !catalog.packs.is_empty());
    let mut stale = Vec::new();
    for entry in &catalog.packs {
        cache_fixture(&library, entry, "obsolete")?;
        library.startup_card(entry)?;
        let (_, stamp, hit) = library.startup_card(entry)?;
        ensure!(hit && catalog.needs_preview_request(entry, stamp.as_ref()));
        let card = library
            .refresh_card(entry, &http, &cancel, stamp.as_ref())
            .await?
            .context("missing refresh")?;
        let (_, current, _) = library.startup_card(entry)?;
        if catalog.needs_preview_request(entry, current.as_ref()) {
            stale.push(entry.relative_path.clone());
            continue;
        }
        let full = library.cached_card(entry)?;
        ensure!(full.mod_count == card.mod_count && !full.mods.iter().any(|m| m.id == "obsolete"));
        ensure!(full.display_mod_count == card.display_mod_count);
        println!(
            "{}: {} mods, {} library groups",
            entry.relative_path,
            full.display_mod_count,
            full.libraries.len()
        );
    }
    ensure!(stale.is_empty(), "Stale previews: {stale:?}");
    Ok(())
}

#[test]
fn tile_omits_mod_tree_and_rejects_damage_or_changed_source() -> Result<()> {
    let mut entry = Catalog::seed()?.packs.remove(0);
    let stamp = PreviewStamp {
        entry: entry.clone(),
        manifest_digest: sha(b"m"),
    };
    let card = Card {
        name: "Пример".into(),
        version_label: "1.21".into(),
        description: "Описание".into(),
        summary: "Текст".into(),
        mods_title: "Моды".into(),
        requirements: "high".into(),
        display_mod_count: 1,
        mod_count: 1,
        preview: vec![42; 128],
        groups: vec![],
        libraries: vec![],
        mods: vec![ModNode {
            id: "abc".into(),
            name: "Example".into(),
            version: "1".into(),
            website_url: None,
            children: vec![],
        }],
    };
    let mut bytes = encode(&card, &stamp, (19, 22))?;
    let (saved, _) = decode(bytes.clone(), &entry, (19, 22))?;
    assert_eq!(saved.name, card.name);
    assert_eq!(saved.preview, card.preview);
    assert!(saved.mods.is_empty());
    assert!(decode(bytes.clone(), &entry, (19, 23)).is_err());
    entry.source.repo.push('x');
    assert!(decode(bytes.clone(), &entry, (19, 22)).is_err());
    bytes[2] ^= 1;
    assert!(decode(bytes, &stamp.entry, (19, 22)).is_err());
    assert!(decode(vec![0; 32], &stamp.entry, (19, 22)).is_err());
    Ok(())
}
