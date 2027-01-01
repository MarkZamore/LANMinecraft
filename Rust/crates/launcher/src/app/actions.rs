use super::*;
use lm_packs::RemovalPlan as Packs;
use lm_worlds::RemovalPlan as Worlds;

#[cfg(test)]
mod update_tests;

/// Measured on the update worker. A new check gets its own samples, even
/// when a retry delivers an EXE of exactly the same length.
#[derive(Default)]
struct UpdateAttempt {
    rate: lm_io::TransferRate,
    cached: Option<u32>,
    fetching: Option<u32>,
}

impl UpdateAttempt {
    fn report(&mut self, tx: &Queue, p: update::Progress, now: Instant) {
        use update::Stage;
        let line = match p.stage {
            // Checking and cached notifications are also cancellation
            // polls. Never replace an in-progress download on a poll.
            Stage::Checking => return,
            Stage::Cached(release) => {
                if self.fetching.is_none() && self.cached != Some(release) {
                    self.cached = Some(release);
                    tx.post(move |app| {
                        app.show_prepared_update(release);
                        Ok(())
                    });
                }
                return;
            }
            Stage::Starting(release) => {
                self.fetching = Some(release);
                self.rate.reset();
                self.rate.update(now, "update", 0);
                Progress {
                    caption: format!("Обновление {release}: скачивается"),
                    fraction: Some(0.),
                    dots: true,
                }
            }
            Stage::Downloading(release) => {
                if p.total == 0 {
                    return;
                }
                let speed = self.rate.update(now, "update", p.downloaded);
                let remaining = if speed > 0. && p.downloaded < p.total {
                    Duration::try_from_secs_f64((p.total - p.downloaded) as f64 / speed).ok()
                } else {
                    None
                };
                progress(
                    &lm_worlds::transfer::progress_text(
                        &format!("Обновление {release}"),
                        p.downloaded,
                        p.total,
                        speed,
                        remaining,
                    ),
                    Some(p.downloaded as f64 / p.total as f64),
                )
            }
        };
        tx.post(move |app| {
            app.model.update = line;
            Ok(())
        });
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Removal {
    Hide,
    Pack,
    PackWorlds,
    All,
    AllWorlds,
}

impl Controller {
    pub(super) fn action(&mut self, action: Action) -> Result<()> {
        if self.closing {
            return Ok(());
        }
        self.refresh_permissions();
        match action {
            Action::Ready => {
                self.trace.mark("кадр");
                log(&self.mc, &self.trace.describe());
                update::confirm(&self.root)?;
                self.check_updates();
                if !self.model.network.selected.is_empty() {
                    self.refresh_routes(false);
                }
            }
            Action::MaintenancePresented => {
                if self.model.maintenance == "100%" && self.hide_maintenance.is_none() {
                    self.hide_maintenance = Some(Instant::now() + Duration::from_millis(900));
                }
            }
            Action::CardDetails(id) => self.load_card_details(id),
            Action::WatchNetwork(open) => self.watch_network(open),
            Action::ProbeNetwork { peer } => self.network_send(&peer, None)?,
            Action::ShareNetwork { peer, credentials } => {
                self.network_send(&peer, Some(credentials))?
            }
            Action::DismissInvite(sequence) => {
                if self
                    .model
                    .network
                    .received
                    .as_ref()
                    .is_some_and(|i| i.sequence == sequence)
                {
                    self.model.network.received = None;
                }
            }
            Action::RefreshNetwork => self.refresh_routes(false),
            Action::CheckNetwork => self.refresh_routes(true),
            Action::AutoFiles(enabled) => {
                let before = self.settings.data.clone();
                self.settings.data["autoFileRoute"] = enabled.into();
                if let Err(error) = self.settings.save() {
                    self.settings.data = before;
                    return Err(error);
                }
                self.model.network.auto_files = enabled;
            }
            Action::SelectNetwork { id, allow_steam } => self.choose_route(id, allow_steam)?,
            Action::InstallVpn(vpn) => {
                if self.model.steam_deferred
                    && !self.model.network.busy
                    && !self.model.preparing
                    && !self.model.running
                    && !self.model.busy
                {
                    self.connect_first_session(None)?;
                }
                self.install_vpn(vpn)
            }
            Action::Close => self.close(),
            Action::Answer { sequence, button } => {
                if self
                    .prompts
                    .front()
                    .is_some_and(|p| p.message.sequence == sequence)
                    && let Some(mut p) = self.prompts.pop_front()
                    && let Some(answer) = p.answer.take()
                {
                    answer(self, button.filter(|i| *i < p.message.buttons.len()))?;
                }
            }
            Action::Play { editing_name } if self.model.can_play => {
                if self.model.steam_deferred {
                    if !steam_preview::running() {
                        self.preview_steam(None);
                        return Ok(());
                    }
                    self.connect_first_session(Some(editing_name))?;
                } else {
                    self.play(editing_name)?;
                }
            }
            Action::Update if self.install => {
                self.restart = true;
                if !self.model.running && !self.model.preparing {
                    self.close()
                } else {
                    self.show_prepared_update(self.target_version);
                }
            }
            Action::SelectPack(id)
                if self.model.can_change_library && self.model.packs.iter().any(|p| p.id == id) =>
            {
                self.member.client_relative_path = id;
                self.store_membership()?;
            }
            Action::SelectWorld(id) if self.model.worlds.iter().any(|w| w.id == id) => {
                self.settings.data["selectedWorldRelativePath"] = id.clone().into();
                self.settings.save()?;
                self.model.selected_world = id;
            }
            Action::SaveName(name) if !self.model.running => self.rename(name.trim())?,
            Action::SetMemory(gb) if !self.model.running => {
                self.model.memory_gb = gb.clamp(1, self.model.max_memory_gb);
                self.settings.data["maxMemoryGb"] = self.model.memory_gb.into();
                self.settings.save()?;
                self.model.memory_hint = self.memory_profile.describe(self.model.memory_gb).1;
            }
            Action::SelectSkin(path) if !self.model.running => {
                ensure!(path.is_absolute(), "Не выбран файл скина");
                if let Some(s) = &self.service {
                    s.skin(Some(&path))?;
                } else {
                    lm_steam::inspect_skin(&path)?;
                }
                self.settings.set_skin_source(&self.mc, &path)?;
                self.model.skin_hint = skin_hint(&self.game_version).into();
            }
            Action::ApplyPreset if self.model.can_preset && !self.model.preparing => {
                let pack = self.model.selected_pack.clone();
                let current = self.library.preset_status(&pack)?;
                if !current.has_preset || current.is_applied {
                    self.preset_status();
                    return Ok(());
                }
                let request = self.library.preset_request(&pack)?;
                self.ask(
                    "Заменить настройки управления пресетом сборки?",
                    "",
                    &["Заменить", "Оставить как есть"],
                    Some(1),
                    move |app, button| {
                        if button == Some(0)
                            && app.model.can_preset
                            && !app.model.running
                            && !app.model.preparing
                            && app.model.selected_pack == pack
                        {
                            if let Err(err) = app.library.apply_preset(request) {
                                log(&app.mc, &format!("Пресет управления: {err:#}"));
                                app.notice("Пресет управления не применился", &err.to_string());
                            }
                            app.preset_status();
                        }
                        Ok(())
                    },
                );
            }
            Action::ToggleMembership(id)
                if self.model.can_change_library && self.catalog.find(&id).is_some() =>
            {
                if self.member.contains(&id) {
                    let key = id.to_lowercase();
                    let installed = self
                        .library
                        .builds(&self.catalog, &self.member)?
                        .iter()
                        .any(|b| b.installed && b.relative_path.to_lowercase() == key);
                    if installed {
                        self.remove_options(id, true, false)?;
                    } else {
                        self.forget(&id);
                        self.store_membership()?;
                    }
                } else {
                    self.member.add(&id);
                    self.store_membership()?;
                }
            }
            Action::RemovePack(id)
                if self.model.can_remove_pack && id == self.model.selected_pack =>
            {
                self.remove_options(id, false, false)?
            }
            Action::RemovePersonal(id)
                if self.model.can_change_library
                    && self.model.personal.iter().any(|b| b.id == id) =>
            {
                self.remove_options(id, false, true)?
            }
            Action::RemoveWorld(id) if self.model.can_change_library && self.catalog_ready => {
                self.remove_world(id)?
            }
            Action::SendWorld { id, peer } if self.model.can_send_world => {
                self.send_world(id, peer)?
            }
            Action::SendPack { id, peer } if self.model.can_send_pack => {
                self.send_pack(id, peer)?
            }
            Action::SendReport { peer, text } if self.model.can_send_report => {
                self.send_report(peer, text)?
            }
            Action::OpenLink(url) => native::open_link(&url)?,
            _ => (),
        }
        Ok(())
    }
    fn rename(&mut self, name: &str) -> Result<()> {
        let reason = match name.encode_utf16().count() {
            // Clearing a custom name restores the Steam fallback on Play (558).
            0 => return self.commit_name(""),
            1 | 2 => Some("Ник короче 3 символов Minecraft не принимает."),
            17.. => Some("Ник не может быть длиннее 16 символов UTF-16."),
            _ if !lm_steam::valid_saved_nickname(name) => {
                Some("Ник содержит управляющий символ или перенос строки.")
            }
            _ if !lm_steam::valid_nickname(name) => Some(
                "В нике только латиница, цифры и подчёркивание: команды игры - телепорт, сообщения, команды модов - читают имя латиницей и на первой же русской букве останавливаются.",
            ),
            _ => None,
        };
        if let Some(text) = reason {
            self.notice("Имя не сохранилось", text);
            return Ok(());
        }
        self.commit_name(name)
    }
    pub(super) fn commit_name(&mut self, name: &str) -> Result<()> {
        if self.settings.commit_name(name)? {
            self.model.name = name.to_owned();
            self.publish();
        }
        Ok(())
    }
    pub(crate) fn store_membership(&mut self) -> Result<()> {
        self.settings.set_membership(&self.member)?;
        self.reload()?;
        self.select_current();
        Ok(())
    }
    fn forget(&mut self, id: &str) {
        self.member.remove(id);
        let key = id.to_lowercase();
        if let Some(map) = self.settings.data["memoryByPack"].as_object_mut() {
            map.retain(|name, _| name.to_lowercase() != key);
        }
        if self.member.client_relative_path.to_lowercase() == key {
            self.member.client_relative_path.clear();
            self.settings.data["selectedWorldRelativePath"] = "".into();
            self.model.selected_world.clear();
        }
    }
    fn remove_options(&mut self, id: String, library: bool, personal: bool) -> Result<()> {
        let mut options = vec![];
        if !personal {
            options.push(("Убрать из списка", Removal::Hide))
        }
        options.push(("Удалить сборку", Removal::Pack));
        options.push(("Удалить сборку с мирами", Removal::PackWorlds));
        if !library {
            if !personal {
                options.push(("Удалить все сборки", Removal::All))
            }
            options.push(("Удалить все сборки с мирами", Removal::AllWorlds));
        }
        let buttons: Vec<_> = options.iter().map(|v| v.0).collect();
        self.ask(
            &format!("Что сделать со сборкой {id}?"),
            "",
            &buttons,
            None,
            move |app, button| {
                let Some(kind) = button.and_then(|i| options.get(i)).map(|item| item.1) else {
                    return Ok(());
                };
                if !app.model.can_change_library {
                    return Ok(());
                }
                if kind == Removal::Hide {
                    app.member.remove(&id);
                    return app.store_membership();
                }
                let all = matches!(kind, Removal::All | Removal::AllWorlds);
                let worlds = matches!(kind, Removal::PackWorlds | Removal::AllWorlds);
                let names = if all {
                    app.removal_names(personal)?
                } else {
                    vec![id.clone()]
                };
                ensure!(!names.is_empty(), "Установленных сборок нет");
                let plan = Packs::new(&app.library, &names, worlds)?;
                let count = plan.worlds();
                let builds = names.len();
                let remove = move |app: &mut Self| -> Result<()> {
                    ensure!(
                        app.model.can_change_library,
                        "Дождитесь завершения операции"
                    );
                    if all {
                        ensure!(
                            app.removal_names(personal)? == names,
                            "Список сборок изменился"
                        );
                    }
                    ensure!(
                        Packs::new(&app.library, &names, worlds)?.worlds() == count,
                        "Список миров изменился"
                    );
                    let left = plan.remove(&app.library)?;
                    for name in &names {
                        let path = safe_join(&app.mc, &Path::new("Packs").join(name))?;
                        if left.is_empty()
                            || (!path.join("portable-pack.json").try_exists()?
                                && !path.join("mods").try_exists()?)
                        {
                            app.forget(name);
                        }
                    }
                    app.store_membership()?;
                    if !left.is_empty() {
                        bail!(
                            "Сборка удалена не полностью - осталось: {}",
                            left.iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
                    Ok(())
                };
                if all {
                    let detail = if worlds {
                        format!("Удалить сборки ({builds}) и их миры ({count})?")
                    } else {
                        format!("Удалить сборки ({builds})? Миры останутся.")
                    };
                    app.ask(
                        &detail,
                        "",
                        &["Удалить", "Отмена"],
                        Some(1),
                        move |a, b| if b == Some(0) { remove(a) } else { Ok(()) },
                    );
                    Ok(())
                } else {
                    remove(app)
                }
            },
        );
        Ok(())
    }
    fn removal_names(&self, personal: bool) -> Result<Vec<String>> {
        let mut names = self
            .library
            .builds(&self.catalog, &Membership::default())?
            .into_iter()
            .filter(|b| b.installed && (!personal || b.personal))
            .map(|b| b.relative_path)
            .collect::<Vec<_>>();
        names.sort();
        Ok(names)
    }
    fn remove_world(&mut self, id: String) -> Result<()> {
        let w = self
            .worlds
            .iter()
            .find(|w| w.relative_path.to_string_lossy() == id)
            .context("Мир не найден")?;
        let (name, path) = (w.display_name(), w.path.clone());
        self.ask(
            &format!("Вы точно хотите удалить мир «{name}»?"),
            "",
            &["Удалить мир", "Удалить все миры"],
            None,
            move |app, button| {
                let Some(index) = button else { return Ok(()) };
                let plan = Worlds::new(&app.mc, (index == 0).then_some(path.as_path()))?;
                let count = plan.targets().len();
                let remove = move |a: &mut Self| -> Result<()> {
                    ensure!(
                        !a.sending && !a.model.running && !a.model.preparing,
                        "Дождитесь завершения операции"
                    );
                    if index == 1 {
                        ensure!(
                            Worlds::new(&a.mc, None)?.targets() == plan.targets(),
                            "Список миров изменился"
                        );
                    }
                    let kept = plan.remove()?;
                    if !kept.is_empty() {
                        a.notice(
                            "Некоторые миры не удалены",
                            &kept
                                .iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                    }
                    // A temporarily missing world retains its preference during
                    // a rescan. Only an explicit deletion can clear that choice.
                    let saved = a.settings.get("selectedWorldRelativePath");
                    if !saved.is_empty()
                        && let Some(selected) = plan.targets().iter().find(|p| {
                            p.strip_prefix(a.mc.join("Worlds")).is_ok_and(|rel| {
                                rel.to_string_lossy().to_lowercase() == saved.to_lowercase()
                            })
                        })
                        && !selected.try_exists()?
                    {
                        a.settings.data["selectedWorldRelativePath"] = "".into();
                        a.settings.save()?;
                    }
                    a.reload()
                };
                if index == 0 {
                    return remove(app);
                }
                app.ask(
                    &format!("Удалить все миры ({count})?"),
                    "",
                    &["Удалить", "Отмена"],
                    Some(1),
                    move |a, b| if b == Some(0) { remove(a) } else { Ok(()) },
                );
                Ok(())
            },
        );
        Ok(())
    }
    fn show_checking_update(&mut self) {
        self.model.update = Progress {
            caption: "Проверка обновлений".into(),
            dots: true,
            ..Default::default()
        };
    }

    pub(super) fn check_updates(&mut self) {
        if !cfg!(feature = "self-update") || self.closing {
            return;
        }
        let (tx, root, stop) = (self.tx.clone(), self.root.clone(), self.stop.clone());
        if !self.install {
            self.show_checking_update();
        }
        self.tasks += 1;
        self.workers.spawn_blocking(move || {
            let mut attempt = UpdateAttempt::default();
            let result = update::check(&root, COMMIT, |p| {
                attempt.report(&tx, p, Instant::now());
                !stop.load(Ordering::Acquire)
            });
            tx.post(move |a| {
                a.tasks -= 1;
                a.update_result(result, attempt.fetching);
                Ok(())
            })
        });
    }

    fn show_prepared_update(&mut self, release: u32) {
        self.target_version = release;
        let waiting = self.restart && (self.model.running || self.model.preparing);
        let caption = if waiting {
            format!("Обновление {release} после выхода из игры")
        } else {
            format!("Обновление {release} готово к установке")
        };
        self.model.update = progress(&caption, Some(1.));
    }

    fn update_result(&mut self, result: Result<Option<update::Manifest>>, fetching: Option<u32>) {
        let caption = match result {
            Ok(Some(m)) => {
                self.install = true;
                self.show_prepared_update(m.release_number);
                return;
            }
            Ok(None) => "Вы на последней версии".into(),
            Err(e) => {
                log(&self.mc, &format!("{e:#}"));
                let queue = self.tx.clone();
                let delay = Duration::from_secs(self.retry_seconds);
                self.retry_seconds = (self.retry_seconds * 2).min(30);
                self.workers.spawn(async move {
                    tokio::time::sleep(delay).await;
                    queue.post(|app| {
                        app.check_updates();
                        Ok(())
                    });
                });
                // As in 558, a failed check is still pending while a retry
                // is scheduled. Only a failed download has a release to name.
                let Some(release) = fetching else {
                    self.show_checking_update();
                    return;
                };
                format!("Не удалось скачать обновление {release}")
            }
        };
        self.model.update = Progress {
            caption,
            ..Default::default()
        };
    }
}
