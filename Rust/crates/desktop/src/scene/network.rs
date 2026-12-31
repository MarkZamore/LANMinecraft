use super::*;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

pub(super) const ROUTE: usize = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkKey {
    Open,
    Back,
    Refresh,
    Check,
    ToggleSteam,
    Setup,
    Installer(Vpn),
    Confirm(Vpn),
    Generate,
    CopyName,
    CopyPassword,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Page {
    #[default]
    Closed,
    Settings,
    Setup,
    Confirm(Vpn),
}

#[derive(Default)]
pub(super) struct NetworkPanel {
    pub page: Page,
    pub routes: Vec<Choice>,
    pub name: String,
    password: String,
    copy: Option<NetworkKey>,
    pub feedback: &'static str,
}

impl NetworkPanel {
    pub fn visible(&self) -> bool {
        self.page != Page::Closed
    }

    fn generate(&mut self) {
        // 32 symbols, 100 bits in the password. Never put the password into the
        // application's model, diagnostics, accessibility tree or text cache.
        const SYMBOLS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut bytes = [0u8; 30];
        if unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_err() {
            self.feedback = "Не удалось создать данные сети. Попробуйте снова.";
            return;
        }
        let encode = |part: &[u8]| -> String {
            part.iter()
                .map(|b| SYMBOLS[(b & 31) as usize] as char)
                .collect()
        };
        self.name = format!("MC-{}", encode(&bytes[..10]));
        self.password = encode(&bytes[10..]);
        self.feedback = "Сохраните пароль до закрытия окна. Лаунчер его не запоминает.";
    }
}

impl Ui {
    pub(super) fn network_title(&self) -> &'static str {
        match self.network.page {
            Page::Closed => "",
            Page::Settings => "Сетевая игра",
            Page::Setup => "Настройка локальной сети",
            Page::Confirm(Vpn::Radmin) => "Установить Radmin VPN?",
            Page::Confirm(Vpn::Hamachi) => "Установить Hamachi?",
        }
    }

    pub(super) fn network_help(&self) -> &'static str {
        match self.network.page {
            Page::Closed => "",
            Page::Settings => {
                "Для входа в игру всегда нужен Steam. Выберите, как передавать игровые данные при следующем запуске Minecraft."
            }
            Page::Setup => {
                "Дома подключитесь к одной сети Wi-Fi или Ethernet. Через интернет используйте с друзьями одну программу VPN.\nВ VPN хозяин создаёт сеть и сообщает друзьям имя и пароль. Друзья выбирают «Присоединиться к сети» и вводят эти данные.\nВ лаунчере обновите список и выберите свою сеть. В игре откройте мир для сети. Друзья увидят его в разделе «Сетевая игра»."
            }
            Page::Confirm(Vpn::Radmin) => {
                "Лаунчер скачает и проверит установщик Radmin VPN. Windows может запросить права администратора.\n\nПеред установкой проверьте издателя Famatech Corp."
            }
            Page::Confirm(Vpn::Hamachi) => {
                "Лаунчер скачает и проверит установщик Hamachi. Windows может запросить права администратора.\n\nПеред установкой проверьте издателя GoTo Technologies USA, LLC."
            }
        }
    }

    pub(super) fn network_status(&self) -> &str {
        if !self.model.network.status.is_empty() {
            &self.model.network.status
        } else if self.model.network.busy {
            "Проверяем подключение…"
        } else if self.model.running || self.model.preparing {
            "Чтобы изменить подключение, закройте игру."
        } else {
            self.route_name()
        }
    }

    pub(super) fn route_name(&self) -> &str {
        let network = &self.model.network;
        if network.selected.is_empty() {
            return "Steam";
        }
        network
            .routes
            .iter()
            .find(|r| r.id == network.selected)
            .map_or("Сеть недоступна", |r| r.label.as_str())
    }

    pub(super) fn refresh_routes(&mut self) {
        let network = &self.model.network;
        self.selected[ROUTE].clone_from(&network.selected);
        let routes = &mut self.network.routes;
        routes.clear();
        routes.push(Choice {
            id: String::new(),
            label: "Steam".into(),
        });
        routes.extend(network.routes.iter().filter(|r| !r.id.is_empty()).cloned());
    }

    pub(super) fn route_enabled(&self) -> bool {
        !self.model.network.busy && !self.model.preparing && !self.model.running && !self.model.busy
    }

    pub(super) fn select_route(&self, id: String) {
        if self.network.page == Page::Settings && self.route_enabled() {
            self.send(Action::SelectNetwork {
                id,
                allow_steam: self.model.network.allow_steam,
            });
        }
    }

    pub(super) fn network_caption(&self, key: NetworkKey) -> String {
        use NetworkKey::*;
        match key {
            Open => format!("Сетевая игра, {}", self.route_name()),
            Back if self.network.page == Page::Settings => "Закрыть".into(),
            Back => "Назад".into(),
            Refresh => "Обновить список".into(),
            Check => "Проверить подключение".into(),
            ToggleSteam => format!(
                "Разрешить друзьям вход через Steam, {}",
                if self.model.network.allow_steam {
                    "включено"
                } else {
                    "выключено"
                }
            ),
            Setup => "Как настроить локальную сеть".into(),
            Installer(Vpn::Radmin) => "Установить Radmin VPN".into(),
            Installer(Vpn::Hamachi) => "Установить Hamachi".into(),
            Confirm(_) => "Скачать и запустить".into(),
            Generate if self.network.name.is_empty() => "Создать имя сети и пароль".into(),
            Generate => "Сгенерировать заново".into(),
            CopyName => "Копировать имя".into(),
            CopyPassword => "Копировать пароль".into(),
        }
    }

    fn network_page(&mut self, page: Page) {
        self.network.page = page;
        self.focus = Key::None;
        self.press = Key::None;
        self.hit.clear();
        self.popup = None;
    }

    pub(super) fn network_action(&mut self, key: NetworkKey) {
        use NetworkKey::*;
        match (self.network.page, key) {
            (Page::Closed, Open) => {
                self.network_page(Page::Settings);
                self.refresh_routes();
                if !self.model.network.busy {
                    self.send(Action::RefreshNetwork);
                }
            }
            (Page::Settings, Back) => {
                self.network_page(Page::Closed);
                self.network = NetworkPanel::default();
                self.focus = Key::Network(Open);
            }
            (Page::Settings, Setup) => self.network_page(Page::Setup),
            (Page::Setup, Back) => self.network_page(Page::Settings),
            (Page::Setup, Installer(vpn)) if self.route_enabled() => {
                self.network_page(Page::Confirm(vpn))
            }
            (Page::Confirm(_), Back) => self.network_page(Page::Setup),
            (Page::Confirm(vpn), Confirm(request)) if vpn == request && self.route_enabled() => {
                self.network_page(Page::Settings);
                self.send(Action::InstallVpn(vpn));
            }
            (Page::Settings, Refresh) if !self.model.network.busy => {
                self.send(Action::RefreshNetwork)
            }
            (Page::Settings, Check) if !self.model.network.busy => self.send(Action::CheckNetwork),
            (Page::Settings, ToggleSteam)
                if self.route_enabled() && !self.model.network.selected.is_empty() =>
            {
                self.send(Action::SelectNetwork {
                    id: self.model.network.selected.clone(),
                    allow_steam: !self.model.network.allow_steam,
                });
            }
            (Page::Setup, Generate) => self.network.generate(),
            (Page::Setup, CopyName | CopyPassword) if !self.network.name.is_empty() => {
                self.network.copy = Some(key)
            }
            _ => {}
        }
    }

    pub(crate) fn copy_network_value(&mut self, write: impl FnOnce(&str) -> bool) {
        let Some(key) = self.network.copy.take() else {
            return;
        };
        let name = key == NetworkKey::CopyName;
        self.network.feedback = if !write(if name {
            &self.network.name
        } else {
            &self.network.password
        }) {
            "Буфер обмена занят. Повторите копирование."
        } else if name {
            "Имя сети скопировано."
        } else {
            "Пароль скопирован. Передайте его только друзьям."
        };
    }
}
