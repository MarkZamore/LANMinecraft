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

fn merge_cards(order: &[String], existing: &mut Arc<[Card]>, batch: Vec<Card>) {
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
impl Controller {
    pub(super) fn load_history(&mut self) {
        let (http, stop, tx, mc) = (
            self.http.clone(),
            self.stop.clone(),
            self.tx.clone(),
            self.mc.clone(),
        );
        self.workers.spawn(async move{
            let Ok(path)=safe_join(&mc,Path::new("Launcher/Changelog.md"))else{return};
            let cached=if path.metadata().is_ok_and(|m|m.len()<=2<<20){fs::read(&path).unwrap_or_default()}else{vec![]};
            if let Ok(history)=parse_history(&cached){tx.post(move|app|{app.model.changelog=history;Ok(())})}
            let url=format!("https://raw.githubusercontent.com/MarkZamore/LANMinecraft/main/Program/Changelog.md?fresh={}",chrono::Utc::now().timestamp_micros());
            if let Ok(Ok(bytes))=tokio::time::timeout(Duration::from_secs(15),http.get(&url,2<<20,&stop)).await
                && cached!=bytes && let Ok(history)=parse_history(&bytes){
                let _=write_atomic(&path,&bytes);
                tx.post(move|app|{app.model.changelog=history;Ok(())})
            }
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
            let cached: Vec<_> = old
                .packs
                .iter()
                .filter_map(|entry| lib.cached_card(entry).ok().map(|c| convert(entry, c)))
                .collect();
            tx.post(move |app| {
                app.model.library = cached.into();
                app.refresh_times();
                Ok(())
            });
            let catalog = lib
                .refresh_catalog_with_cancel(&http, &stop)
                .await
                .unwrap_or(old);
            let current = catalog.clone();
            let order: Arc<[String]> = catalog
                .packs
                .iter()
                .map(|e| e.relative_path.clone())
                .collect();
            let ids = order.clone();
            tx.post(move |app| {
                merge_cards(&ids, &mut app.model.library, vec![]);
                let result = app.catalog_loaded(current);
                if result.is_err() {
                    app.startup = false;
                    app.catalog_ready = false;
                }
                result
            });
            let mut stream = stream::iter(catalog.packs)
                .map(|e| {
                    let (lib, http, stop) = (lib.clone(), http.clone(), stop.clone());
                    async move {
                        let c = lib
                            .card_with_cancel(&e, &http, &stop)
                            .await
                            .or_else(|_| lib.cached_card(&e))?;
                        Ok::<_, anyhow::Error>(convert(&e, c))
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
                    Ok(c) => {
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
                app.refresh_times();
                Ok(())
            });
        });
        self.reload()
    }
    fn catalog_loaded(&mut self, catalog: Catalog) -> Result<()> {
        self.catalog = catalog;
        if !self.model.running {
            self.library.rename_packs(&self.catalog)?;
            self.settings = Settings::open(&self.mc)?;
            self.member = self.settings.membership()?;
            self.model.selected_world = self.settings.get("selectedWorldRelativePath").into();
        }
        self.catalog_ready = true;
        self.reload()?;
        self.startup = false;
        self.select_current();
        if !self.model.running {
            let (stop, lib, catalog, mc, tx) = (
                self.stop.clone(),
                self.library.clone(),
                self.catalog.clone(),
                self.mc.clone(),
                self.tx.clone(),
            );
            self.model.maintenance = "0%".into();
            self.tasks += 1;
            self.workers.spawn_blocking(move || {
                match lib.maintain(&catalog, &stop) {
                    Ok(warnings) => {
                        for line in warnings {
                            log(&mc, &line)
                        }
                    }
                    Err(e) => log(&mc, &format!("Обслуживание: {e:#}")),
                }
                let status = tx.clone();
                match crate::maintenance::maintain_with_progress(&mc, &stop, move |percent| {
                    status.post(move |app| {
                        app.model.maintenance = format!("{percent}%");
                        Ok(())
                    });
                }) {
                    Ok(warnings) => {
                        for warning in warnings {
                            log(&mc, &warning)
                        }
                    }
                    Err(e) => log(&mc, &format!("Обслуживание: {e:#}")),
                }
                tx.post(|app| {
                    app.tasks -= 1;
                    app.model.maintenance.clear();
                    Ok(())
                });
            });
        }
        if self.catalog.online && !self.model.running {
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
    pub(crate) fn reload(&mut self) -> Result<()> {
        let rows = self.library.builds(&self.catalog, &self.member)?;
        let choice_for = |b: &lm_packs::Build| choice(&b.relative_path, &b.name);
        self.model.packs = rows.iter().map(choice_for).collect();
        self.model.personal = rows
            .iter()
            .filter(|b| b.personal && b.installed)
            .map(choice_for)
            .collect();
        let selected = rows
            .iter()
            .find(|b| {
                b.relative_path.to_lowercase() == self.member.client_relative_path.to_lowercase()
            })
            .or_else(|| rows.first());
        self.model.selected_pack = selected
            .map(|b| b.relative_path.clone())
            .unwrap_or_default();
        self.installed = selected.is_some_and(|b| b.installed);
        if self.catalog_ready && self.member.client_relative_path != self.model.selected_pack {
            self.member
                .client_relative_path
                .clone_from(&self.model.selected_pack);
            self.settings.set_membership(&self.member)?;
        }
        self.worlds = lm_worlds::list_worlds(&self.mc, self.context().as_ref())?;
        self.model.worlds = world_labels(&self.worlds, &self.model.library);
        if !self
            .model
            .worlds
            .iter()
            .any(|w| w.id == self.model.selected_world)
        {
            self.model.selected_world = self
                .model
                .worlds
                .first()
                .map(|w| w.id.clone())
                .unwrap_or_default();
        }
        self.preset_status();
        self.refresh_times();
        Ok(())
    }
    pub(crate) fn refresh_times(&mut self) {
        let times = playtime::read(&self.root).unwrap_or_default();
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
    pub(crate) fn select_current(&mut self) {
        self.generation += 1;
        self.hash.clear();
        self.game_version.clear();
        self.model.skin_hint = skin_hint("").into();
        let m = &mut self.model;
        if m.selected_pack.is_empty() {
            m.recommended_gb = Some(memory::default_heap());
            self.publish();
            return;
        }
        let (name, generation, tx, stop) = (
            m.selected_pack.clone(),
            self.generation,
            self.tx.clone(),
            self.stop.clone(),
        );
        let (library, catalog, mc, http) = (
            self.library.clone(),
            self.catalog.clone(),
            self.mc.clone(),
            self.http.clone(),
        );
        let runtime = self.workers.clone();
        self.workers.spawn_blocking(move || {
            let local = library.clone();
            let (copy, s) = (name.clone(), stop.clone());
            let (profile, hash, game) = {
                let profile = memory::Profile::read(&mc, &copy);
                let hash = local.pack_hash(&copy, &s).unwrap_or_default();
                let game = safe_join(&mc, Path::new(&format!("Packs/{copy}")))
                    .ok()
                    .and_then(|root| lm_packs::Descriptor::from_dir(&root).ok())
                    .map(|d| d.minecraft_version)
                    .unwrap_or_default();
                (profile, hash, game)
            };
            tx.post(move |app| {
                if app.generation == generation {
                    let (recommended, hint) = profile.describe(app.model.memory_gb);
                    app.model.recommended_gb = Some(recommended);
                    app.model.memory_hint = hint;
                    if !app.model.preparing && !app.model.running {
                        app.hash = hash;
                        app.game_version = game;
                        app.model.skin_hint = skin_hint(&app.game_version).into();
                    }
                    app.publish();
                }
                Ok(())
            });
            if runtime
                .block_on(library.refresh_preset(&catalog, &name, &http, &stop))
                .is_ok()
            {
                tx.post(move |app| {
                    if app.generation == generation {
                        app.preset_status()
                    }
                    Ok(())
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
