use super::*;
use futures_util::{StreamExt, stream};
use lm_desktop::{Card, ModNode, Requirements};

fn nodes(list: Vec<lm_packs::ModNode>) -> Vec<ModNode> {
    list.into_iter()
        .map(|n| ModNode {
            name: n.name,
            version: n.version,
            url: n.website_url,
            children: nodes(n.children),
        })
        .collect()
}
fn convert(entry: &lm_packs::CatalogEntry, card: lm_packs::Card) -> Card {
    let groups = if card.groups.is_empty() {
        vec![(String::new(), nodes(card.mods))]
    } else {
        card.groups
            .into_iter()
            .map(|g| (g.title, nodes(g.mods)))
            .collect()
    };
    Card {
        id: entry.relative_path.clone(),
        group: entry.library_group.clone().unwrap_or_default(),
        name: card.name,
        version: card.version_label,
        summary: card.summary,
        description: card.description,
        preview: card.preview.into(),
        requirements: match entry
            .requirements_level
            .as_deref()
            .unwrap_or(&card.requirements)
        {
            "high" => Requirements::High,
            "low" => Requirements::Low,
            _ => Requirements::Medium,
        },
        mods_title: card.mods_title,
        groups,
        libraries: nodes(card.libraries),
        ..Default::default()
    }
}
type History = Arc<[(String, String)]>;

fn apply_index(catalog: &lm_packs::Catalog, order: &[String], existing: &mut Arc<[Card]>) {
    merge_cards(order, existing, vec![]);
    let group = |card: &Card| {
        catalog
            .find(&card.id)
            .and_then(|entry| entry.library_group.as_deref())
            .unwrap_or_default()
    };
    if existing.iter().any(|card| card.group != group(card)) {
        for card in Arc::make_mut(existing) {
            card.group = group(card).to_owned();
        }
    }
}

fn merge_cards(order: &[String], existing: &mut Arc<[Card]>, batch: Vec<Card>) {
    if batch.is_empty() && existing.iter().map(|c| &c.id).eq(order) {
        return;
    }
    // Use only the authoritative list, even when the new catalog is empty.
    // Remove retired entries immediately, without waiting for slow images.
    let mut pending = batch
        .into_iter()
        .map(|c| (c.id.clone(), c))
        .collect::<std::collections::HashMap<_, _>>();
    *existing = order
        .iter()
        .filter_map(|id| {
            pending
                .remove(id)
                .or_else(|| existing.iter().find(|c| &c.id == id).cloned())
        })
        .collect::<Vec<_>>()
        .into();
}

fn world_labels(worlds: &[WorldEntry], cards: &[Card]) -> Vec<Choice> {
    worlds
        .iter()
        .map(|w| {
            let display = cards
                .iter()
                .find(|c| {
                    c.id == w.build_relative_path
                        || c.id.to_lowercase() == w.build_relative_path.to_lowercase()
                })
                .map(|c| format!("{} ({})", w.name, c.name))
                .unwrap_or_else(|| w.display_name());
            choice(&w.relative_path.to_string_lossy(), &display)
        })
        .collect()
}
fn parse_history(bytes: &[u8]) -> Result<History> {
    ensure!(
        bytes.len() <= 2 << 20,
        "История изменений превышает допустимый размер"
    );
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    let mut rows = vec![];
    let mut previous = None;
    let mut pending = None;
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(v) = line.strip_prefix("## ") {
            let v = v.trim().parse::<u32>()?;
            ensure!(
                pending.is_none()
                    && v > 0
                    && previous.is_none_or(|last| v.checked_add(1) == Some(last)),
                "Неполная история изменений"
            );
            pending = Some(v);
        } else if let Some(p) = line.strip_prefix("- ") {
            let v = pending.take().context("Нет номера выпуска")?;
            ensure!(
                !p.trim().is_empty() && !p.contains('—'),
                "Неверное описание версии"
            );
            rows.push((format!("Версия {v}"), p.trim().into()));
            previous = Some(v);
        } else {
            ensure!(
                line.starts_with('#') && !line.starts_with("##"),
                "Неверный формат истории"
            )
        }
    }
    ensure!(
        previous == Some(1) && pending.is_none(),
        "История изменений оборвана"
    );
    Ok(rows.into())
}
async fn refresh_history<F>(
    mc: &Path,
    library: Library,
    stop: &AtomicBool,
    mut publish: impl FnMut(History),
    fetch: impl FnOnce() -> F,
) where
    F: Future<Output = Result<Vec<u8>>>,
{
    const MAX_HISTORY: u64 = 2 << 20;
    let Ok(path) = safe_join(mc, Path::new("Launcher/Changelog.md")) else {
        return;
    };
    let cached = if tokio::fs::metadata(&path)
        .await
        .is_ok_and(|m| m.len() <= MAX_HISTORY)
    {
        tokio::fs::read(&path).await.unwrap_or_default()
    } else {
        vec![]
    };
    if let Ok(history) = parse_history(&cached) {
        publish(history);
    }
    if let Ok(Ok(bytes)) = tokio::time::timeout(Duration::from_secs(15), fetch()).await
        && !stop.load(Ordering::Acquire)
        && cached != bytes
        && let Ok(history) = parse_history(&bytes)
    {
        publish(history);
        let _ = tokio::task::spawn_blocking(move || library.cache_history(&bytes)).await;
    }
}

impl Controller {
    pub(super) fn load_history(&mut self) {
        let library = self.library.clone();
        let (http, stop, tx, mc) = (
            self.http.clone(),
            self.stop.clone(),
            self.tx.clone(),
            self.mc.clone(),
        );
        self.workers.spawn(async move {
            let publish = |history| tx.post(move |app| {
                app.model.changelog = history;
                Ok(())
            });
            refresh_history(&mc, library, &stop, publish, || async {
                let stamp = chrono::Utc::now().timestamp_micros();
                let url = format!("https://raw.githubusercontent.com/MarkZamore/LANMinecraft/main/Program/Changelog.md?fresh={stamp}");
                http.get(&url, 2 << 20, &stop).await
            }).await;
        });
    }
    pub(super) fn load_card_details(&self, id: String) {
        let Some(entry) = self.catalog.find(&id).cloned() else {
            return;
        };
        let Some(tile) = self.model.library.iter().find(|c| c.id == id && c.deferred) else {
            return;
        };
        let preview = tile.preview.clone();
        let lib = self.library.clone();
        let tx = self.tx.clone();
        self.workers.spawn_blocking(move || {
            let loaded = lib.cached_card(&entry).map(|card| convert(&entry, card));
            tx.post(move |app| {
                let Some(pos) =
                    app.model.library.iter().position(|c| {
                        c.id == id && c.deferred && Arc::ptr_eq(&c.preview, &preview)
                    })
                else {
                    return Ok(());
                };
                let mut card = loaded?;
                let existing = &mut Arc::make_mut(&mut app.model.library)[pos];
                if card.preview == existing.preview {
                    card.preview = preview;
                }
                card.group.clone_from(&existing.group);
                card.added = existing.added;
                card.playtime.clone_from(&existing.playtime);
                *existing = card;
                Ok(())
            });
        });
    }
    pub(super) fn start_library(&mut self) -> Result<()> {
        let (http, stop, tx, lib) = (
            self.http.clone(),
            self.stop.clone(),
            self.tx.clone(),
            self.library.clone(),
        );
        let old = self.catalog.clone();
        self.workers.spawn(async move {
            // Start the same network request while decoding local previews.
            // Both are polled on this task. Publish cached cards before the
            // authoritative order so a removed card can never reappear.
            let (catalog, mut shown) = tokio::join!(
                biased;
                lib.refresh_snapshot(old.clone(), &http, &stop),
                async {
                    let mut cached = Vec::new();
                    let mut stamps = std::collections::HashMap::new();
                    for entry in &old.packs {
                        if stop.load(Ordering::Acquire) { break; }
                        if let Ok((card,stamp,deferred)) = lib.startup_card(entry) {
                            if let Some(stamp) = stamp {
                                stamps.insert(entry.relative_path.clone(),stamp);
                            }
                            cached.push(Card { deferred, ..convert(entry,card) });
                        }
                    }
                    tx.post(move |app| {
                        app.model.library = cached.into();
                        log(&app.mc, &format!("Карточки из кеша: {} мс от запуска процесса.", app.trace.elapsed()));
                        app.refresh_times();
                        Ok(())
                    });
                    stamps
                }
            );
            if stop.load(Ordering::Acquire) {
                return;
            }
            let catalog = match catalog {
                Ok(data)=>data,
                Err(err)=>{let mut data=old; data.refresh_status=format!("локальный каталог: {err:#}");data}
            };
            let current = catalog.clone();
            let order: Arc<[String]> = catalog
                .packs
                .iter()
                .map(|e| e.relative_path.clone())
                .collect();
            let ids = order.clone();
            tx.post(move |app| {
                apply_index(&current,&ids,&mut app.model.library);
                log(&app.mc,&format!("Библиотека: {}",current.refresh_status));
                let result = app.catalog_loaded(current);
                if result.is_err() {
                    app.startup = false;
                    app.catalog_ready = false;
                }
                result
            });
            let pending: Vec<_> = catalog.packs.iter()
                .filter(|e| catalog.needs_preview_request(e,shown.get(&e.relative_path)))
                .cloned().collect();
            let pending_count = pending.len();
            let mut stream = stream::iter(pending)
                .map(|e| {
                    let (lib, http, stop) = (lib.clone(), http.clone(), stop.clone());
                    let stamp = shown.remove(&e.relative_path);
                    async move {
                        lib.refresh_card(&e, &http, &stop, stamp.as_ref())
                            .await
                            .map(|card| card.map(|card| convert(&e, card)))
                    }
                })
                .buffer_unordered(4);
            let mut cards = vec![];
            let mut last = Instant::now() - Duration::from_secs(1);
            while let Some(result) = stream.next().await {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match result {
                    Ok(None) => continue,
                    Ok(Some(c)) => {
                        cards.push(c);
                        if last.elapsed() >= Duration::from_millis(120) {
                            let batch = std::mem::take(&mut cards);
                            let ids = order.clone();
                            tx.post(move |app| {
                                merge_cards(&ids, &mut app.model.library, batch);
                                app.model.worlds = world_labels(&app.worlds, &app.model.library);
                                app.refresh_times();
                                Ok(())
                            });
                            last = Instant::now();
                        }
                    }
                    Err(err) => tx.post(move |app| {
                        log(&app.mc, &format!("Карточка сборки: {err:#}"));
                        Ok(())
                    }),
                }
            }
            tx.post(move |app| {
                merge_cards(&order, &mut app.model.library, cards);
                app.model.worlds = world_labels(&app.worlds, &app.model.library);
                app.model.loading_library = false;
                log(
                    &app.mc,
                    &format!(
                        "Список сборок готов: {} мс от запуска процесса. Запрошено манифестов карточек: {pending_count}.",
                        app.trace.elapsed()
                    ),
                );
                app.refresh_times();
                Ok(())
            });
        });
        self.reload()
    }
    fn catalog_loaded(&mut self, catalog: Catalog) -> Result<()> {
        self.catalog = catalog;
        if !self.model.running && !self.pending_install {
            self.library.rename_packs(&self.catalog)?;
            self.settings = Settings::open(&self.mc)?;
            self.member = self.settings.membership()?;
            self.model.selected_world = self.settings.get("selectedWorldRelativePath").into();
        }
        self.catalog_ready = true;
        self.reload_builds()?;
        self.preset_status();
        self.refresh_times();
        if let Err(error) = self.reload_worlds() {
            self.worlds.clear();
            self.model.worlds.clear();
            self.model.selected_world.clear();
            self.scan_error = Some(format!("{error:#}"));
            log(
                &self.mc,
                &format!("Не удалось прочитать список миров: {error:#}"),
            );
        }
        self.startup = false;
        log(
            &self.mc,
            &format!(
                "Индекс проверен: {} мс от запуска процесса.",
                self.trace.elapsed()
            ),
        );
        if self.resumed.is_some() {
            // The active session already scheduled its own measurement.
            // Re-announce with any compatibility alias from the new index.
            self.publish();
        } else {
            self.select_current();
        }
        if !self.model.running && !self.pending_install {
            let (stop, lib, catalog, mc, tx) = (
                self.stop.clone(),
                self.library.clone(),
                self.catalog.clone(),
                self.mc.clone(),
                self.tx.clone(),
            );
            self.hide_maintenance = None;
            self.model.maintenance = "0%".into();
            self.tasks += 1;
            self.workers.spawn_blocking(move || {
                let result = crate::maintenance::cleanup(&mc, &lib, &catalog, &stop, |percent| {
                    tx.post(move |app| {
                        app.model.maintenance = format!("{percent}%");
                        Ok(())
                    });
                });
                let complete = match result {
                    Ok(warnings) if warnings.is_empty() => {
                        log(&mc, "Уборка завершена: 100%.");
                        true
                    }
                    Ok(warnings) => {
                        for line in warnings {
                            log(&mc, &format!("Уборка не завершена: {line}"));
                        }
                        false
                    }
                    Err(e) => {
                        log(&mc, &format!("Уборка не завершена: {e:#}"));
                        false
                    }
                };
                tx.post(move |app| {
                    app.tasks -= 1;
                    if !complete {
                        app.model.maintenance.clear();
                    }
                    Ok(())
                });
            });
        }
        if self.catalog.online && !self.model.running && !self.pending_install {
            let keys: Vec<_> = self
                .catalog
                .packs
                .iter()
                .map(|e| e.source.repo.clone())
                .collect();
            if let Err(e) = playtime::prune(&self.root, &keys) {
                log(&self.mc, &format!("Учёт времени: {e:#}"))
            }
        }
        Ok(())
    }
    // This runs on the controller thread, never on the HWND thread. Keep the
    // current model and open dropdowns intact if the scan finds no changes.
    pub(super) fn refresh_disk(&mut self) -> Result<()> {
        if !self.model.running {
            let previous = (self.model.selected_pack.clone(), self.installed);
            self.reload_builds()?;
            if previous.0 != self.model.selected_pack || previous.1 != self.installed {
                self.changed = true;
                self.select_current();
            }
            let hint = self.model.preset_hint.clone();
            self.preset_status();
            self.changed |= hint != self.model.preset_hint;
        }
        self.reload_worlds()
    }
    pub(crate) fn reload(&mut self) -> Result<()> {
        self.reload_builds()?;
        self.reload_worlds()?;
        self.preset_status();
        self.refresh_times();
        Ok(())
    }
    fn reload_builds(&mut self) -> Result<()> {
        let rows = self.library.builds(&self.catalog, &self.member)?;
        let choice_for = |b: &lm_packs::Build| choice(&b.relative_path, &b.name);
        let packs = rows.iter().map(choice_for).collect::<Vec<_>>();
        // Hiding removes the Play entry only. 558 still offers a hidden
        // personal installation for transfer and physical removal.
        let all;
        let installed = if self.member.hidden_pack_relative_paths.is_empty() {
            &rows
        } else {
            all = self.library.builds(&self.catalog, &Membership::default())?;
            &all
        };
        let personal = installed
            .iter()
            .filter(|b| b.personal && b.installed)
            .map(choice_for)
            .collect::<Vec<_>>();
        let same = |a: &[Choice], b: &[Choice]| {
            a.iter()
                .map(|v| (&v.id, &v.label))
                .eq(b.iter().map(|v| (&v.id, &v.label)))
        };
        if !same(&packs, &self.model.packs) || !same(&personal, &self.model.personal) {
            self.model.packs = packs;
            self.model.personal = personal;
            self.changed = true;
        }
        if self.show_resumed() {
            return Ok(());
        }
        let find = |id: &str| {
            let key = id.to_lowercase();
            rows.iter().find(|b| b.relative_path.to_lowercase() == key)
        };
        let selected = find(&self.member.client_relative_path)
            .or_else(|| find(&self.model.selected_pack))
            .or_else(|| rows.iter().find(|b| b.installed))
            .or_else(|| rows.first());
        if self.catalog_ready
            && let Some(b) = selected
            && self.member.client_relative_path.to_lowercase() != b.relative_path.to_lowercase()
        {
            let mut member = self.member.clone();
            member.client_relative_path.clone_from(&b.relative_path);
            self.settings.set_membership(&member)?;
            self.member = member;
        }
        self.model.selected_pack = selected
            .map(|b| b.relative_path.clone())
            .unwrap_or_default();
        self.installed = selected.is_some_and(|b| b.installed);
        Ok(())
    }
    fn reload_worlds(&mut self) -> Result<()> {
        // The JVM can be between creating level.dat and taking session.lock.
        // Keep discovery read-only until exited() reloads the final selection.
        let idle = !self.model.running && !self.model.preparing;
        let context = if idle { self.context() } else { None };
        let worlds = lm_worlds::list_worlds(&self.mc, context.as_ref())
            .context("Чтение списка миров из Worlds")?;
        if worlds != self.worlds {
            self.worlds = worlds;
            self.model.worlds = world_labels(&self.worlds, &self.model.library);
            self.changed = true;
        }
        let ids = &self.model.worlds;
        let find = |id: &str| {
            let key = id.to_lowercase();
            ids.iter().find(|w| w.id.to_lowercase() == key)
        };
        let saved = self.settings.get("selectedWorldRelativePath");
        let selected = find(saved)
            .or_else(|| find(&self.model.selected_world))
            .or_else(|| ids.first())
            .map(|w| w.id.clone())
            .unwrap_or_default();
        self.changed |= self.model.selected_world != selected;
        self.model.selected_world = selected;
        if idle
            && self.catalog_ready
            && !self.model.selected_world.is_empty()
            && self.model.selected_world.to_lowercase() != saved.to_lowercase()
        {
            let prior = std::mem::replace(
                &mut self.settings.data["selectedWorldRelativePath"],
                self.model.selected_world.clone().into(),
            );
            if let Err(error) = self.settings.save() {
                // A failed write is not a new preference. Retry from the
                // previous on-disk selection during the next refresh.
                self.settings.data["selectedWorldRelativePath"] = prior;
                return Err(error).context("Сохранение выбора мира в Personal/settings.json");
            }
        }
        Ok(())
    }
    pub(crate) fn refresh_times(&mut self) {
        // playtime::read opens (and may create) Minecraft/Personal.
        let times = if self.pending_install {
            Default::default()
        } else {
            playtime::read(&self.root).unwrap_or_default()
        };
        let total = if times.total == 0 {
            String::new()
        } else {
            playtime::format(times.total)
        };
        let view = |c: &Card| {
            let ms = self
                .catalog
                .find(&c.id)
                .map_or(0, |e| times.get(&e.source.repo));
            (
                self.member.contains(&c.id),
                if ms > 0 {
                    playtime::format(ms)
                } else {
                    String::new()
                },
            )
        };
        if self.model.library.iter().any(|c| {
            let (added, label) = view(c);
            added != c.added || label != c.playtime
        }) {
            for c in Arc::make_mut(&mut self.model.library) {
                (c.added, c.playtime) = view(c);
            }
            self.changed = true;
        }
        self.changed |= self.model.total_playtime != total;
        self.model.total_playtime = total;
    }
    pub(super) fn preset_status(&mut self) {
        let s = self
            .library
            .preset_status(&self.model.selected_pack)
            .unwrap_or_default();
        self.preset = s.has_preset && !s.is_applied;
        self.model.preset_hint = if !s.has_preset {
            "У сборки нет пресета управления.".into()
        } else if self.model.running {
            "Сначала закройте игру.".into()
        } else if s.is_applied {
            "Пресет управления уже применён.".into()
        } else {
            "Применить настройки управления сборки.".into()
        };
    }
    pub(super) fn publish_checked_hash(
        &mut self,
        generation: u64,
        name: &str,
        observed: Option<launch::Resumed>,
        hash: String,
    ) {
        if self.closing
            || self.generation != generation
            || self.model.preparing
            || self.model.running != observed.is_some()
            || self.resumed != observed
            || self.model.selected_pack != name
        {
            return;
        }
        if observed.is_some() && !matches!(observed, Some(launch::Resumed::One { .. })) {
            return;
        }
        self.hash = hash;
        self.publish();
    }
    pub(super) fn launch_checked(&mut self, generation: u64, problem: Option<String>) {
        if self.generation == generation && !self.closing {
            self.model.checking_pack = false;
            self.model.play_hint = problem.unwrap_or_default();
        }
    }
    pub(crate) fn select_current(&mut self) {
        self.generation += 1;
        self.selection_cancel.store(true, Ordering::Release);
        self.selection_cancel = Arc::new(AtomicBool::new(self.closing));
        if self.closing {
            return;
        }
        self.memory_profile = memory::Profile::default();
        self.model.memory_hint.clear();
        self.model.recommended_gb = None;
        self.hash.clear();
        self.game_version.clear();
        self.model.skin_hint = skin_hint("").into();
        let m = &mut self.model;
        m.play_hint.clear();
        m.checking_pack =
            !self.installed && !m.running && self.catalog.find(&m.selected_pack).is_some();
        if m.selected_pack.is_empty() {
            m.recommended_gb = Some(memory::default_heap());
            self.publish();
            return;
        }
        let (name, generation, tx, stop) = (
            m.selected_pack.clone(),
            self.generation,
            self.tx.clone(),
            self.selection_cancel.clone(),
        );
        let library = self.library.clone();
        let installed = self.installed;
        let resuming = self.resumed.is_some();
        if installed && !self.model.running {
            let (preview, entries, pack, cancel, progress, http, mc) = (
                library.clone(),
                self.catalog.clone(),
                name.clone(),
                stop.clone(),
                tx.clone(),
                self.http.clone(),
                self.mc.clone(),
            );
            let runtime = self.workers.clone();
            self.workers.spawn_blocking(move || {
                // A controls preview is only for an existing installation
                // with a descriptor. Selecting a starred card creates no pack.
                if safe_join(&mc, Path::new(&format!("Packs/{pack}/portable-pack.json")))
                    .is_ok_and(|file| file.is_file())
                {
                    let result =
                        runtime.block_on(preview.refresh_preset(&entries, &pack, &http, &cancel));
                    let problem = result
                        .as_ref()
                        .err()
                        .and_then(|e| Library::launch_preview_error(e, true));
                    progress.post(move |app| {
                        app.launch_checked(generation, problem);
                        if app.generation == generation && result.is_ok() {
                            app.preset_status()
                        }
                        Ok(())
                    });
                }
            });
        } else {
            // Never advertise a stale hash during a session or selection change.
            self.publish();
        }
        let runtime = self.workers.clone();
        let mc = self.mc.clone();
        let source = (!installed).then(|| (self.catalog.clone(), self.http.clone()));
        self.workers.spawn_blocking(move || {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let mut profile = memory::Profile::for_selection(&mc, &name, installed);
            let game = if let Some((catalog, http)) = source {
                let result = runtime.block_on(library.preview_memory_when_ready(
                    &catalog,
                    &name,
                    &http,
                    &stop,
                    || {
                        tx.post(move |app| {
                            app.launch_checked(generation, None);
                            Ok(())
                        })
                    },
                ));
                if let Err(error) = &result {
                    let problem = Library::launch_preview_error(error, false);
                    tx.post(move |app| {
                        if app.model.checking_pack {
                            app.launch_checked(generation, problem);
                        }
                        Ok(())
                    });
                }
                result
                    .ok()
                    .flatten()
                    .map(|preview| profile.apply_preview(preview))
                    .unwrap_or_default()
            } else {
                safe_join(&mc, Path::new(&format!("Packs/{name}")))
                    .ok()
                    .and_then(|root| lm_packs::Descriptor::from_dir(&root).ok())
                    .map(|d| d.minecraft_version)
                    .unwrap_or_default()
            };
            if stop.load(Ordering::Acquire) {
                return;
            }
            let measured_name = name.clone();
            tx.post(move |app| {
                if app.generation == generation {
                    let (recommended, hint) = profile.describe(app.model.memory_gb);
                    app.memory_profile = profile;
                    app.model.recommended_gb = Some(recommended);
                    app.model.memory_hint = hint;
                    if !app.model.preparing
                        && app.model.running == resuming
                        && app.model.selected_pack == measured_name
                    {
                        app.game_version = game;
                        app.model.skin_hint = skin_hint(&app.game_version).into();
                    }
                }
                Ok(())
            });
            let mut hash = library.pack_hash(&name, &stop).unwrap_or_default();
            if stop.load(Ordering::Acquire) {
                return;
            }
            // Hashing hundreds of mods can outlive the game. Recheck process
            // identity after the disk walk, including the start time on PID reuse.
            let observed = resuming.then(|| {
                if hash == "missing" {
                    hash.clear();
                }
                lm_runtime::live_sessions(&mc)
                    .map(|games| launch::Resumed::identify(&games))
                    .unwrap_or(launch::Resumed::Unknown)
            });
            tx.post(move |app| {
                app.publish_checked_hash(generation, &name, observed, hash);
                Ok(())
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Profile;
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[tokio::test]
    async fn deferred_library_offline_seed_has_full_cards_and_writes_nothing() -> Result<()> {
        let root = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("Чистая библиотека {}", std::process::id()));
        fs::create_dir(&root)?;
        let profile = Profile(root);
        let (mut app, _) = open_controller(
            &profile.0,
            None,
            false,
            false,
            crate::startup::StartupTrace::begin(),
        )?;
        let mut cards = vec![];
        for entry in &app.catalog.packs {
            if let Ok((card, stamp, deferred)) = app.library.startup_card(entry) {
                assert!(stamp.is_none() && !deferred);
                assert!(!card.preview.is_empty() && !card.description.is_empty());
                cards.push(convert(entry, card));
            }
        }
        assert!(!cards.is_empty());
        let id = cards[0].id.clone();
        app.model.library = cards.into();
        app.catalog_loaded(app.catalog.clone())?;
        assert!(app.catalog_ready && app.model.maintenance.is_empty());
        app.member.add(&id);
        app.settings.set_membership(&app.member)?;
        app.reload()?;
        assert!(app.model.library[0].added);
        assert_eq!(app.model.selected_pack, id);
        assert!(!app.mc.exists());
        Ok(())
    }

    fn open(profile: &Profile, running: bool) -> Result<Controller> {
        let (mut app, _) = load_controller(
            &profile.0,
            &profile.0,
            &profile.0.join("background.png"),
            running,
            false,
            crate::startup::StartupTrace::begin(),
        )?;
        app.account = Some(Account::new(
            lm_steam::SteamId::new(76_561_197_960_265_729).unwrap(),
            "ExamplePlayer".into(),
        ));
        app.catalog_ready = true;
        app.startup = false;
        Ok(app)
    }

    #[tokio::test]
    async fn running_scan_and_reopen_are_read_only_until_the_game_exits() -> Result<()> {
        let profile = Profile::create("список при игре")?;
        let mut app = open(&profile, true)?;
        let world = app.mc.join("Worlds/Мой клиент/QuickPlay-QA");
        let settings = app.mc.join("Personal/settings.json");
        let before = fs::read(&settings)?;
        write_atomic(&world.join("level.dat"), b"seed")?;
        write_atomic(&world.join("session.lock"), b"game")?;
        let game = fs::File::options()
            .read(true)
            .write(true)
            .share_mode(3)
            .open(world.join("session.lock"))?;
        game.try_lock()?;
        // A locked world alone stays visible without changing player metadata.
        assert_eq!(
            lm_worlds::list_worlds(&app.mc, app.context().as_ref())?.len(),
            1
        );
        assert!(!world.join(lm_worlds::METADATA).exists());
        let held = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&settings)?;
        app.tick();
        drop(held);
        assert!(app.scan_error.is_none(), "{:?}", app.scan_error);
        let id = r"Мой клиент\QuickPlay-QA";
        assert_eq!(app.model.selected_world, id);
        assert_eq!(app.settings.get("selectedWorldRelativePath"), "Старый мир");
        assert!(!world.join(lm_worlds::METADATA).exists());
        drop(app);
        let mut app = open(&profile, true)?;
        app.reload()?;
        assert_eq!(app.model.selected_world, id);
        assert_eq!(fs::read(&settings)?, before);
        drop(game);
        // The JVM can still be alive between worlds, without a busy lock.
        app.tick();
        assert_eq!(fs::read(&settings)?, before);
        assert!(!world.join(lm_worlds::METADATA).exists());
        app.model.running = false;
        app.reload()?;
        assert_eq!(
            Settings::open(&app.mc)?.get("selectedWorldRelativePath"),
            id
        );
        assert!(world.join(lm_worlds::METADATA).exists());
        assert_eq!(fs::read(world.join("level.dat"))?, b"seed");
        Ok(())
    }

    #[tokio::test]
    async fn locked_settings_report_failure_and_retry_automatic_world_selection() -> Result<()> {
        let profile = Profile::create("выбор при блокировке")?;
        let mut app = open(&profile, false)?;
        app.reload()?;
        let settings = app.mc.join("Personal/settings.json");
        write_atomic(&app.mc.join("Worlds/Мой клиент/Мир/level.dat"), b"seed")?;
        let held = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&settings)?;
        app.tick();
        let problem = app.scan_error.as_deref().unwrap();
        assert!(problem.contains("os error 32"), "{problem}");
        assert_eq!(app.settings.get("selectedWorldRelativePath"), "Старый мир");
        assert!(problem.contains("settings.json"), "{problem}");
        drop(held);
        app.tick();
        assert!(app.scan_error.is_none());
        assert_eq!(
            Settings::open(&app.mc)?.get("selectedWorldRelativePath"),
            r"Мой клиент\Мир"
        );
        Ok(())
    }

    #[test]
    fn catalog_conversion_preserves_author_identity_requirements_and_child_links() -> Result<()> {
        let mut entry = Catalog::seed()?.packs.remove(0);
        entry.library_group = Some("Категория".into());
        let child = lm_packs::ModNode {
            id: "addon".into(),
            name: "Дополнение".into(),
            version: "2".into(),
            website_url: Some("https://example.org/addon".into()),
            children: vec![],
        };
        let root = lm_packs::ModNode {
            id: "root".into(),
            name: "Мод".into(),
            version: "1".into(),
            website_url: Some("https://example.org/root".into()),
            children: vec![child],
        };
        let mut card = lm_packs::Card {
            name: "Имя автора".into(),
            version_label: "Minecraft 1.20.1 (2 мода)".into(),
            description: String::new(),
            summary: String::new(),
            mods_title: "Состав".into(),
            requirements: "low".into(),
            display_mod_count: 2,
            mod_count: 600,
            preview: vec![1, 2, 3],
            mods: vec![root.clone()],
            libraries: vec![],
            groups: vec![],
        };
        entry.requirements_level = None;
        let flat = convert(&entry, card.clone());
        assert_eq!(flat.groups[0].0, "");
        assert_eq!(flat.requirements, Requirements::Low);
        card.groups.push(lm_packs::Group {
            title: "Механизмы".into(),
            mods: vec![root],
        });
        for (key, expected) in [
            ("high", Requirements::High),
            ("medium", Requirements::Medium),
            ("low", Requirements::Low),
        ] {
            entry.requirements_level = Some(key.into());
            let view = convert(&entry, card.clone());
            assert_eq!(view.requirements, expected);
            assert_eq!(view.id, entry.relative_path);
            assert_eq!(view.name, "Имя автора");
            assert_eq!(view.group, "Категория");
            assert_eq!(view.groups.len(), 1);
            assert_eq!(view.groups[0].0, "Механизмы");
            let parent = &view.groups[0].1[0];
            assert_eq!(parent.url.as_deref(), Some("https://example.org/root"));
            assert_eq!(
                parent.children[0].url.as_deref(),
                Some("https://example.org/addon")
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn partial_card_updates_keep_membership_and_unrelated_previews_until_retirement()
    -> Result<()> {
        let profile = Profile::create("Карточки частями")?;
        let mut app = open(&profile, false)?;
        let ids = app
            .catalog
            .packs
            .iter()
            .take(2)
            .map(|p| p.relative_path.clone())
            .collect::<Vec<_>>();
        let tile = |i: usize, name: &str| Card {
            id: ids[i].clone(),
            name: name.into(),
            preview: Arc::from([i as u8]),
            ..Default::default()
        };
        app.model.library = Arc::from([]);
        app.member.add(&ids[1]);
        merge_cards(&ids, &mut app.model.library, vec![tile(1, "Ранняя")]);
        app.refresh_times();
        assert_eq!(app.model.library.len(), 1);
        assert!(app.model.library[0].added);
        let early = app.model.library[0].preview.clone();
        merge_cards(&ids, &mut app.model.library, vec![tile(0, "Поздняя")]);
        app.refresh_times();
        assert_eq!(app.model.library[0].id, ids[0]);
        assert!(!app.model.library[0].added);
        assert!(Arc::ptr_eq(&early, &app.model.library[1].preview));
        merge_cards(&ids, &mut app.model.library, vec![tile(1, "Новое имя")]);
        app.refresh_times();
        assert_eq!(app.model.library[1].name, "Новое имя");
        assert!(app.model.library[1].added);
        merge_cards(
            &ids[..1],
            &mut app.model.library,
            vec![tile(1, "Запоздавшая")],
        );
        assert_eq!(app.model.library.len(), 1);
        assert_eq!(app.model.library[0].id, ids[0]);
        assert!(app.member.contains(&ids[1]));
        Ok(())
    }

    #[test]
    fn catalog_group_changes_are_visible_without_reloading_manifests() -> Result<()> {
        let mut catalog = lm_packs::Catalog::seed()?;
        catalog.packs.truncate(2);
        let mut view: Arc<[Card]> = catalog
            .packs
            .iter()
            .map(|entry| Card {
                id: entry.relative_path.clone(),
                group: "old".into(),
                ..Default::default()
            })
            .collect::<Vec<_>>()
            .into();
        catalog.packs.reverse();
        catalog.packs[0].library_group = Some("New".into());
        let ids = catalog
            .packs
            .iter()
            .map(|e| e.relative_path.clone())
            .collect::<Vec<_>>();
        apply_index(&catalog, &ids, &mut view);
        assert_eq!(view[0].id, ids[0]);
        assert_eq!(view[0].group, "New");
        catalog.packs[0].library_group = Some("Again".into());
        apply_index(&catalog, &ids, &mut view);
        assert_eq!(view[0].group, "Again");
        catalog.packs.clear();
        apply_index(&catalog, &[], &mut view);
        assert!(view.is_empty());
        Ok(())
    }

    #[test]
    fn incremental_catalog_obeys_authoritative_order_and_retirements() {
        let card = |id: &str, name: &str| Card {
            id: id.to_string(),
            name: name.to_string(),
            ..Default::default()
        };
        let mut view: Arc<[Card]> = vec![card("a", "old"), card("retired", "old")].into();
        let ids = vec!["b".to_string(), "a".to_string()];
        merge_cards(&ids, &mut view, vec![]);
        assert_eq!(view.len(), 1);
        merge_cards(&ids, &mut view, vec![card("a", "new")]);
        merge_cards(&ids, &mut view, vec![card("b", "first")]);
        assert_eq!(
            view.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["first", "new"]
        );
        let world = WorldEntry {
            name: "Мир".into(),
            path: PathBuf::new(),
            relative_path: "Мир".into(),
            build_name: "old".into(),
            build_relative_path: "A".into(),
        };
        assert_eq!(
            world_labels(std::slice::from_ref(&world), &view)[0].label,
            "Мир (new)"
        );
        merge_cards(&[], &mut view, vec![card("a", "stale")]);
        assert!(view.is_empty());
        assert_eq!(world_labels(&[world], &view)[0].label, "Мир (old)");
    }
    #[tokio::test]
    async fn history_publishes_cache_first_and_keeps_it_on_invalid_or_offline_refresh() -> Result<()>
    {
        let profile = Profile::create("история обновлений")?;
        let mc = profile.0.join("Minecraft");
        let cache = mc.join("Launcher/Changelog.md");
        let old = b"## 1\n- First.";
        let fresh = b"## 2\n- Second.\n## 1\n- First.";
        let retry = async |reply: Result<Vec<u8>>, cancelled: bool| {
            let mut rows = vec![];
            refresh_history(
                &mc,
                Library::new(&profile.0)?,
                &AtomicBool::new(cancelled),
                |history| rows.push(history.len()),
                || std::future::ready(reply),
            )
            .await;
            Ok::<_, anyhow::Error>(rows)
        };
        assert!(
            retry(Err(anyhow::anyhow!("offline")), false)
                .await?
                .is_empty()
        );
        assert!(!cache.exists());
        assert_eq!(retry(Ok(old.to_vec()), false).await?, [1]);
        assert_eq!(fs::read(&cache)?, old);
        assert_eq!(retry(Ok(fresh.to_vec()), false).await?, [1, 2]);
        let modified = fs::metadata(&cache)?.modified()?;
        for (reply, cancelled) in [
            (Ok(fresh.to_vec()), false),
            (Ok(vec![]), false),
            (Ok(b"<html>error</html>".to_vec()), false),
            (Ok(b"## 3\n- Missing.".to_vec()), false),
            (Ok(vec![b'x'; (2 << 20) + 1]), false),
            (Ok(old.to_vec()), true),
            (Err(anyhow::anyhow!("offline")), false),
        ] {
            assert_eq!(retry(reply, cancelled).await?, [2]);
            assert_eq!(fs::read(&cache)?, fresh);
            assert_eq!(fs::metadata(&cache)?.modified()?, modified);
        }
        Ok(())
    }

    #[test]
    fn changelog() {
        let data = include_bytes!("../../../../../Program/Changelog.md");
        assert_eq!(
            parse_history(data).unwrap().len(),
            RELEASE.parse::<usize>().unwrap()
        );
        for text in [
            "",
            "## 2\n- text",
            "## 1\n- ok\n- duplicate",
            "## 3\n- ok\n## 1\n- gap",
            "## 1\n- em — dash",
        ] {
            assert!(parse_history(text.as_bytes()).is_err(), "{text}");
        }
    }
}
