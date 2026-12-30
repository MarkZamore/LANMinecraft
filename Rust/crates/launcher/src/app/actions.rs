use super::*;
use lm_packs::RemovalPlan as Packs;
use lm_worlds::RemovalPlan as Worlds;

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
            Action::Play { editing_name } if self.model.can_play => self.play(editing_name)?,
            Action::Update if self.install => {
                self.restart = true;
                if !self.model.running && !self.model.preparing {
                    self.close()
                } else {
                    self.model.update.caption =
                        format!("Обновление {} после выхода из игры", self.target_version);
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
                    if self
                        .model
                        .packs
                        .iter()
                        .any(|b| b.id == id && !b.label.ends_with('*'))
                    {
                        self.remove_options(id, true, false)?;
                    } else {
                        self.forget(&id);
                        self.store_membership()?;
                    }
                } else {
                    self.member.add(&id);
                    self.member.client_relative_path = id;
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
            0 => Some("Ник не может быть пустым."),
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
                    plan.remove()?;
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
    pub(super) fn check_updates(&mut self) {
        if !cfg!(feature = "self-update") || self.closing {
            return;
        }
        let (tx, root, stop) = (self.tx.clone(), self.root.clone(), self.stop.clone());
        self.tasks += 1;
        self.workers.spawn_blocking(move || {
            let mut last = Instant::now() - Duration::from_secs(1);
            let result = update::check(&root, COMMIT, |p| {
                if p.total > 0 && last.elapsed() >= Duration::from_millis(100) {
                    last = Instant::now();
                    tx.post(move |a| {
                        a.model.update = progress(
                            p.stage,
                            (p.total > 0).then(|| p.downloaded as f64 / p.total as f64),
                        );
                        Ok(())
                    });
                }
                !stop.load(Ordering::Acquire)
            });
            tx.post(move |a| {
                a.tasks -= 1;
                let label = match result {
                    Ok(Some(m)) => {
                        a.install = true;
                        a.target_version = m.release_number;
                        format!("Обновление {} готово к установке", m.release_number)
                    }
                    Ok(None) => "Вы на последней версии".into(),
                    Err(e) => {
                        log(&a.mc, &format!("{e:#}"));
                        let queue = a.tx.clone();
                        let delay = Duration::from_secs(a.retry_seconds);
                        a.retry_seconds = (a.retry_seconds * 2).min(30);
                        a.workers.spawn(async move {
                            tokio::time::sleep(delay).await;
                            queue.post(|app| {
                                app.check_updates();
                                Ok(())
                            });
                        });
                        "Не удалось проверить обновления".into()
                    }
                };
                a.model.update = Progress {
                    caption: label,
                    ..Default::default()
                };
                Ok(())
            })
        });
    }
}
