use super::*;
use crate::net_adapters::{self, Adapter};
use lm_desktop::{Network, Vpn};

const UNAVAILABLE: &str = "unavailable";

fn saved(settings: &Settings) -> Result<Option<Adapter>> {
    serde_json::from_value(settings.data["lanRoute"].clone())
        .context("Не удалось прочитать настройки сети. Выберите подключение заново.")
}

pub(super) fn initial(settings: &Settings) -> Network {
    let mut network = Network {
        auto_files: settings.data["autoFileRoute"].as_bool().unwrap_or(true),
        allow_steam: settings.data["lanAllowSteam"].as_bool().unwrap_or(true),
        ..Default::default()
    };
    match saved(settings) {
        Ok(Some(adapter)) => {
            network.selected = adapter.key();
            network
                .routes
                .push(choice(&network.selected, &adapter.name));
        }
        Ok(None) => {}
        Err(err) => {
            network.selected = UNAVAILABLE.into();
            network.status = err.to_string();
        }
    }
    network
}

fn choices(adapters: &[Adapter]) -> Vec<Choice> {
    let visible: Vec<_> = adapters
        .iter()
        .filter(|a| a.game_choice(adapters) == **a)
        .collect();
    visible
        .iter()
        .map(|adapter| {
            let mut label = adapter.name.clone();
            if visible
                .iter()
                .filter(|a| a.name == adapter.name)
                .nth(1)
                .is_some()
            {
                label.push_str(&format!(" · {}", adapter.ip));
            }
            Choice {
                id: adapter.key(),
                label,
            }
        })
        .collect()
}

/// A manual selection must still exist exactly as shown. A previously saved
/// adapter may have acquired a new address since the last session.
fn resolve(
    adapters: &[Adapter],
    previous: Result<Option<Adapter>>,
    requested: Option<&str>,
) -> Result<Option<Adapter>> {
    if let Some(key) = requested {
        let exact = adapters.iter().find(|a| a.key() == key);
        return Ok(Some(
            exact
                .context("Адрес сети изменился. Выберите его заново.")?
                .clone(),
        ));
    }
    previous?
        .map(|a| a.game_choice(adapters).resolve(adapters))
        .transpose()
}

impl Controller {
    fn route_editable(&self) -> bool {
        !self.model.preparing && !self.model.running && !self.model.busy && !self.closing
    }

    fn remember_route(&mut self, adapter: Option<&Adapter>, allow_steam: bool) -> Result<()> {
        let route = serde_json::to_value(adapter)?;
        let old = self.settings.data.clone();
        self.settings.data["lanRoute"] = route;
        self.settings.data["lanAllowSteam"] = allow_steam.into();
        if let Err(err) = self.settings.save() {
            self.settings.data = old;
            return Err(err);
        }
        self.model.network.selected = adapter.map(Adapter::key).unwrap_or_default();
        self.model.network.allow_steam = allow_steam;
        Ok(())
    }

    pub(super) fn choose_route(&mut self, id: String, allow_steam: bool) -> Result<()> {
        if self.model.network.busy || !self.route_editable() {
            return Ok(());
        }
        // Even if enumeration failed, the user can explicitly return to Steam.
        if id.is_empty() {
            self.remember_route(None, allow_steam)?;
            self.model.network.status = self.route_status(None, false);
        } else {
            self.inspect_routes(Some(id), allow_steam, true);
        }
        Ok(())
    }

    pub(super) fn refresh_routes(&mut self, check: bool) {
        self.inspect_routes(None, self.model.network.allow_steam, check);
    }

    fn route_status(&self, selected: Option<&Adapter>, checked: bool) -> String {
        let steam = if self.account.is_some() && self.network.is_some() {
            "Steam подключён."
        } else {
            "Для игры войдите в Steam."
        };
        match selected {
            Some(a) if checked => format!("Адрес {} доступен на этом ПК. {steam}", a.ip),
            Some(a) => format!("Адрес этого ПК в сети — {}. {steam}", a.ip),
            None => steam.into(),
        }
    }

    fn inspect_routes(&mut self, request: Option<String>, allow_steam: bool, check: bool) {
        if self.model.network.busy {
            return;
        }
        self.model.network.busy = true;
        self.model.network.status = "Проверяем сетевые подключения…".into();
        let previous = saved(&self.settings);
        let explicit = request.is_some();
        let tx = self.tx.clone();
        let job = self.workers.spawn_blocking(move || {
            let adapters = net_adapters::list()?;
            let selected = resolve(&adapters, previous, request.as_deref()).and_then(|route| {
                if check && let Some(adapter) = &route {
                    adapter.check()?;
                }
                Ok(route)
            });
            Ok((choices(&adapters), selected))
        });
        self.workers.spawn(async move {
            let result = job.await.map_err(anyhow::Error::from).and_then(|r| r);
            tx.post(move |app| {
                app.model.network.busy = false;
                if app.closing {
                    return Ok(());
                }
                app.model.network.routes.clear();
                let selected = result.and_then(|(options, selected)| {
                    app.model.network.routes = options;
                    selected
                });
                match selected {
                    Err(error) => app.model.network.status = error.to_string(),
                    Ok(route) => {
                        if app.route_editable() {
                            if explicit || saved(&app.settings)? != route {
                                app.model.network.status =
                                    "Не удалось сохранить настройки сети.".into();
                                app.remember_route(route.as_ref(), allow_steam)?;
                            }
                        } else if explicit {
                            app.model.network.status =
                                "Игра занята. Выберите сеть перед следующим запуском.".into();
                            return Ok(());
                        }
                        app.model.network.status = app.route_status(route.as_ref(), check);
                    }
                }
                Ok(())
            });
        });
    }

    pub(super) fn install_vpn(&mut self, vpn: Vpn) {
        if self.model.network.busy {
            return;
        }
        if !self.route_editable() {
            self.model.network.status = "Запустите установщик после выхода из игры.".into();
            return;
        }
        self.model.network.busy = true;
        self.model.network.status = "Загружаем и проверяем установщик…".into();
        let (http, mc, stop) = (self.http.clone(), self.mc.clone(), self.stop.clone());
        let tx = self.tx.clone();
        self.tasks += 1;
        let job = self
            .workers
            .spawn(async move { crate::net_setup::install(&http, &mc, vpn, &stop).await });
        self.workers.spawn(async move {
            let result = job.await.map_err(anyhow::Error::from).and_then(|r| r);
            tx.post(move |app| {
                app.tasks -= 1;
                app.model.network.busy = false;
                app.model.network.status = match result {
                    Ok(()) => {
                        "Установщик завершён. Войдите в сеть и обновите список подключений.".into()
                    }
                    Err(error) => format!("{error:#}"),
                };
                Ok(())
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::Profile;

    fn sample() -> Adapter {
        Adapter {
            id: "test-adapter".into(),
            name: "VPN".into(),
            ip: "26.1.2.3".parse().unwrap(),
            index: 42,
        }
    }

    fn controller(profile: &Profile) -> Result<(Controller, mpsc::Receiver<Task>)> {
        load_controller(
            &profile.0,
            &profile.0,
            &profile.0.join("background.png"),
            false,
            false,
            crate::startup::StartupTrace::begin(),
        )
    }

    #[test]
    fn radmin_uses_one_game_entry_but_keeps_both_addresses_for_files() -> Result<()> {
        let v4 = Adapter {
            name: "Radmin VPN".into(),
            ..sample()
        };
        let v6 = Adapter {
            ip: "fdfd::1".parse()?,
            ..v4.clone()
        };
        let both = [v6.clone(), v4.clone()];
        assert_eq!(choices(&both).len(), 1);
        assert_eq!(choices(&both)[0].id, v4.key());
        assert_eq!(
            resolve(&both, Ok(Some(v6.clone())), None)?,
            Some(v4.clone())
        );
        assert_eq!(
            resolve(std::slice::from_ref(&v6), Ok(Some(v4)), None)?,
            Some(v6)
        );
        Ok(())
    }
    #[tokio::test]
    async fn file_routing_is_independent_and_persisted() -> Result<()> {
        let profile = Profile::create("file-route")?;
        let (mut app, _) = controller(&profile)?;
        assert!(app.model.network.auto_files);
        app.action(Action::AutoFiles(false))?;
        drop(app);
        let (app, _) = controller(&profile)?;
        assert!(!app.model.network.auto_files);
        assert!(app.model.network.selected.is_empty() && app.model.network.allow_steam);
        Ok(())
    }
    #[test]
    fn stale_menu_click_does_not_select_a_new_lease() -> Result<()> {
        let old = sample();
        let new = Adapter {
            ip: "26.1.2.4".parse()?,
            ..old.clone()
        };
        let current = std::slice::from_ref(&new);
        assert!(resolve(current, Ok(None), Some(&old.key())).is_err());
        assert_eq!(
            resolve(current, Ok(Some(old.clone())), None)?,
            Some(new.clone())
        );
        let options = choices(&[old.clone(), new]);
        assert_eq!(options[0].id, old.key());
        assert_ne!(options[0].label, options[1].label);
        Ok(())
    }

    #[tokio::test]
    async fn explicit_steam_and_simultaneous_access_roundtrip_without_bypassing_login() -> Result<()>
    {
        let profile = Profile::create("два транспорта")?;
        let (mut app, _) = controller(&profile)?;
        assert!(app.model.network.selected.is_empty() && app.model.network.allow_steam);
        let adapter = sample();
        app.remember_route(Some(&adapter), true)?;
        drop(app);
        let (mut app, _) = controller(&profile)?;
        app.catalog_ready = true;
        app.refresh();
        assert_eq!(app.model.network.selected, adapter.key());
        assert_eq!(app.model.network.routes[0].label, adapter.name);
        assert!(app.model.network.allow_steam);
        assert!(!app.model.can_play);
        app.remember_route(Some(&adapter), false)?;
        app.model.preparing = true;
        let to_steam = || Action::SelectNetwork {
            id: String::new(),
            allow_steam: true,
        };
        app.action(to_steam())?;
        assert_eq!(saved(&app.settings)?, Some(adapter));
        assert!(!app.model.network.allow_steam);
        app.model.preparing = false;
        app.action(to_steam())?;
        assert!(app.model.network.selected.is_empty());
        assert_eq!(saved(&Settings::open(&app.mc)?)?, None);
        assert_eq!(app.settings.data["futureField"]["test"], true);
        Ok(())
    }

    #[tokio::test]
    async fn missing_adapter_survives_refresh_and_setting_conflict() -> Result<()> {
        let profile = Profile::create("сеть отключена")?;
        let (mut app, rx) = controller(&profile)?;
        let adapter = sample();
        app.remember_route(Some(&adapter), false)?;
        app.action(Action::CheckNetwork)?;
        assert!(app.model.network.busy);
        app.action(Action::SelectNetwork {
            id: String::new(),
            allow_steam: true,
        })?;
        let task =
            tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10))).await??;
        task(&mut app)?;
        assert!(!app.model.network.busy);
        assert_eq!(app.model.network.selected, adapter.key());
        assert!(!app.model.network.status.is_empty());
        let mut other = Settings::open(&app.mc)?;
        other.commit_name("Changed")?;
        assert!(app.choose_route(String::new(), true).is_err());
        assert_eq!(saved(&app.settings)?, Some(adapter));
        assert!(!app.model.network.allow_steam);
        app.settings.data["lanRoute"] = "damaged".into();
        assert_eq!(initial(&app.settings).selected, UNAVAILABLE);
        Ok(())
    }
}
