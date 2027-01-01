use super::*;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

pub(super) const ROUTE: usize = 6;
pub(super) const FRIEND: usize = 7;
pub(super) const NETWORK_SCROLL: usize = 7;

const GUIDES: [&str; 6] = [
    "ZeroTier\nСоздайте частную сеть в ZeroTier Central. Друзья вводят её Network ID в Join New Network. Разрешите доступ их устройствам в Central.",
    "Tailscale\nПригласите друзей в свой tailnet по персональной ссылке. Войдите каждый под своим аккаунтом. Разрешите связь игровых компьютеров в правилах доступа.",
    "WireGuard\nЗапросите отдельный профиль для каждого компьютера. Импортируйте его и включите туннель. Адрес друга должен входить в AllowedIPs. Закрытый ключ никому не передавайте.",
    "OpenVPN\nИмпортируйте личный профиль .ovpn и подключитесь к серверу. Его администратор должен разрешить связь между игровыми компьютерами.",
    "SoftEther VPN\nВ VPN Client создайте виртуальный адаптер и подключение к серверу. Выберите один Virtual Hub с друзьями. Каждому нужен свой аккаунт.",
    "NetBird\nПригласите друзей в свою сеть. Добавьте игровые компьютеры в группу и разрешите им подключаться друг к другу в разделе Access Control.",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkKey {
    Open,
    Back,
    Refresh,
    Check,
    ToggleSteam,
    AutoFiles,
    Setup,
    Installer(Vpn),
    Confirm(Vpn),
    Generate,
    CopyName,
    CopyPassword,
    Diagnostics,
    Guides,
    Share,
    Review,
    Send,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Page {
    #[default]
    Closed,
    Settings,
    Setup,
    Confirm(Vpn),
    Diagnostics,
    Share,
    ReviewProbe,
    ReviewShare,
    Guides,
    Invite(u64),
}
impl Page {
    fn watching(self) -> bool {
        matches!(self, Self::Diagnostics | Self::ReviewProbe)
    }
}

#[derive(Default)]
pub(super) struct NetworkPanel {
    pub page: Page,
    pub routes: Vec<Choice>,
    pub name: String,
    password: String,
    copy: Option<NetworkKey>,
    pub feedback: &'static str,
    revision: u64,
    pub reveal_page: bool,
    pub extent: f32,
}

impl NetworkPanel {
    pub fn visible(&self) -> bool {
        self.page != Page::Closed
    }
    pub fn watching(&self) -> bool {
        self.page.watching()
    }

    pub fn scrollable(&self) -> bool {
        matches!(self.page, Page::Diagnostics | Page::Guides)
    }

    fn generate(&mut self) {
        // 32 symbols, 100 bits in the password. Never put the password into the
        // diagnostics, accessibility tree or text cache.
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
        self.revision = self.revision.wrapping_add(1);
        self.feedback = "Сохраните пароль до сворачивания раздела.";
    }
}

impl Ui {
    pub(super) fn network_title(&self) -> &'static str {
        match self.network.page {
            Page::Closed | Page::Settings => "Сетевая игра",
            Page::Setup => "Настройка локальной сети",
            Page::Confirm(Vpn::Radmin) => "Установить Radmin VPN?",
            Page::Confirm(Vpn::Hamachi) => "Установить Hamachi?",
            Page::Diagnostics => "Диагностика сети",
            Page::Share => "Передача данных VPN",
            Page::ReviewProbe => "Проверить связь с другом?",
            Page::ReviewShare => "Передать имя сети и пароль?",
            Page::Guides => "Другие программы VPN",
            Page::Invite(_) => "Приглашение в сеть VPN",
        }
    }

    pub(super) fn network_help(&self) -> &'static str {
        match self.network.page {
            Page::Closed => "",
            Page::Settings => {
                "Для игры нужен Steam. При автовыборе вы с другом обмениваетесь адресами сетевых адаптеров через Steam только для передачи файла. Без автовыбора файлы идут через Steam."
            }
            Page::Setup => {
                "Дома используйте одну сеть Wi-Fi или Ethernet. Через интернет хозяин создаёт сеть в VPN, друзья нажимают «Присоединиться к сети» и вводят имя и пароль. В лаунчере обновите список и выберите сеть. В игре откройте мир для сети."
            }
            Page::Confirm(Vpn::Radmin) => {
                "Лаунчер скачает и проверит установщик Radmin VPN. Windows может запросить права администратора.\n\nПеред установкой проверьте издателя Famatech Corp."
            }
            Page::Confirm(Vpn::Hamachi) => {
                "Лаунчер скачает и проверит установщик Hamachi. Windows может запросить права администратора.\n\nПеред установкой проверьте издателя GoTo Technologies USA, LLC."
            }
            Page::Diagnostics => {
                "Игровые соединения обновляются, пока открыта диагностика. Для отдельной проверки связи выберите друга в Steam."
            }
            Page::Share => {
                "Выберите друга. После его согласия лаунчер отправит через Steam имя сети и пароль, созданные в этом разделе."
            }
            Page::ReviewProbe => {
                "Друг получит запрос через Steam. После согласия вы обменяетесь IP-адресами выбранной сети. Тест займёт до 20 секунд и передаст до 32 МиБ в каждую сторону. Возможны задержки в игре."
            }
            Page::ReviewShare => {
                "После согласия друг получит имя и пароль вашей сети. Это позволит ему подключиться к сети. Проверьте Steam ID получателя и отправляйте данные только тем, кому доверяете."
            }
            Page::Guides => {
                "После подключения обновите список в лаунчере и выберите адаптер программы. Для входа в игру каждому нужен Steam."
            }
            Page::Invite(_) => {
                "В программе VPN выберите «Присоединиться к сети» и вставьте имя и пароль. При сворачивании раздела лаунчер забудет их. Обновите список сетей и выберите подключение в лаунчере."
            }
        }
    }

    pub(super) fn network_rows(&self) -> Vec<&str> {
        match self.network.page {
            Page::Guides => GUIDES.to_vec(),
            Page::Diagnostics if self.model.network.diagnostics.is_empty() => {
                vec!["Пока нет данных об игровых соединениях."]
            }
            Page::Diagnostics => self
                .model
                .network
                .diagnostics
                .iter()
                .map(String::as_str)
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn network_detail(&self) -> String {
        let n = &self.model.network;
        match self.network.page {
            Page::Settings => self.network_status().into(),
            Page::Guides => self.network_rows().join("\n"),
            Page::Diagnostics => format!(
                "{}\n{}",
                self.network_rows().join("\n"),
                self.probe_message()
            ),
            Page::ReviewShare | Page::ReviewProbe => self
                .selected_friend()
                .map(|c| format!("{}\nSteam ID {}", c.label, c.id))
                .unwrap_or_default(),
            Page::Share => n.share_status.clone(),
            Page::Invite(_) => n
                .received
                .as_ref()
                .map(|i| format!("Отправитель {}\n{}", i.sender, self.network.feedback))
                .unwrap_or_default(),
            _ => self.network.feedback.into(),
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
            Open if self.network.visible() => format!("Свернуть раздел «{}»", self.network_title()),
            Open => format!("Сетевая игра, {}", self.route_name()),
            Back if self.network.page == Page::Settings => "Закрыть".into(),
            Back if matches!(self.network.page, Page::Invite(_)) => "Закрыть и забыть".into(),
            Back => "Назад".into(),
            Refresh => "Обновить".into(),
            Check => "Проверить".into(),
            AutoFiles => format!(
                "Автовыбор сети для файлов, {}",
                if self.model.network.auto_files {
                    "включён"
                } else {
                    "выключен"
                }
            ),
            ToggleSteam => format!(
                "Разрешить друзьям вход через Steam, {}",
                if self.model.network.allow_steam {
                    "включено"
                } else {
                    "выключено"
                }
            ),
            Setup => "Настроить VPN".into(),
            Installer(Vpn::Radmin) => "Установить Radmin VPN".into(),
            Installer(Vpn::Hamachi) => "Установить Hamachi".into(),
            Confirm(_) => "Скачать и запустить".into(),
            Generate if self.network.name.is_empty() => "Создать имя сети и пароль".into(),
            Generate => "Сгенерировать заново".into(),
            CopyName => "Копировать имя".into(),
            CopyPassword => "Копировать пароль".into(),
            Diagnostics => "Диагностика".into(),
            Guides => "Другие программы VPN".into(),
            Share => "Передать другу".into(),
            Review if self.network.page == Page::Diagnostics => "Проверить".into(),
            Review => "Проверить получателя".into(),
            Send => "Отправить запрос".into(),
        }
    }

    pub(super) fn network_target(&self, key: NetworkKey) -> String {
        match key {
            NetworkKey::ToggleSteam => self.model.network.selected.clone(),
            NetworkKey::Review
            | NetworkKey::Send
            | NetworkKey::CopyName
            | NetworkKey::CopyPassword => format!(
                "{:?}.{}.{}",
                self.network.page, self.selected[FRIEND], self.network.revision
            ),
            _ => String::new(),
        }
    }

    pub(super) fn selected_friend(&self) -> Option<&Choice> {
        let id = &self.selected[FRIEND];
        self.model
            .network
            .friends
            .iter()
            .find(|c| !id.is_empty() && c.id == *id)
    }

    pub(super) fn local_route_available(&self) -> bool {
        !self.model.network.selected.is_empty() && self.selected_index(ROUTE).is_some()
    }

    pub(super) fn probe_message(&self) -> &str {
        if self.local_route_available() {
            &self.model.network.probe_status
        } else {
            "Для проверки связи с другом выберите доступную локальную сеть до запуска игры. Статистика игры доступна и через Steam."
        }
    }

    pub(super) fn can_request(&self) -> bool {
        let n = &self.model.network;
        !n.probe_busy
            && !n.share_busy
            && self.selected_friend().is_some()
            && match self.network.page {
                Page::Diagnostics | Page::ReviewProbe => self.local_route_available() && !n.busy,
                Page::Share | Page::ReviewShare => !self.network.password.is_empty(),
                _ => false,
            }
    }

    pub(super) fn sync_network_panel(&mut self, previous: Option<u64>) {
        let invite = self.model.network.received.as_ref().map(|v| v.sequence);
        if let Some(id) = invite
            && invite != previous
        {
            self.network.feedback = "";
            self.catalog = false;
            self.exit_card();
            self.network_page(Page::Invite(id));
        } else if matches!(self.network.page, Page::Invite(_)) && invite.is_none() {
            self.close_network();
        }
        if !self.selected[FRIEND].is_empty() && self.selected_friend().is_none() {
            self.selected[FRIEND].clear();
            self.press = Key::None;
            match self.network.page {
                Page::ReviewShare => self.network_page(Page::Share),
                Page::ReviewProbe => self.network_page(Page::Diagnostics),
                _ => {}
            }
        }
    }

    pub(super) fn close_network(&mut self) {
        if self.network.visible() {
            if let Page::Invite(sequence) = self.network.page
                && self.model.network.received.is_some()
            {
                self.send(Action::DismissInvite(sequence));
            }
            self.network_page(Page::Closed);
            self.network = NetworkPanel {
                revision: self.network.revision,
                extent: self.network.extent,
                ..Default::default()
            };
            if !self.catalog {
                self.focus = Key::Network(NetworkKey::Open);
            }
        }
    }

    fn network_page(&mut self, page: Page) {
        if self.network.page.watching() != page.watching() {
            self.send(Action::WatchNetwork(page.watching()));
        }
        if !matches!(page, Page::ReviewShare | Page::ReviewProbe) {
            self.selected[FRIEND].clear();
        }
        self.scroll[NETWORK_SCROLL] = Scroll::default();
        self.network.reveal_page =
            page != Page::Closed && (page != Page::Settings || self.network.visible());
        self.network.page = page;
        self.network.revision = self.network.revision.wrapping_add(1);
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
            (Page::Settings, Back) => self.close_network(),
            (_, Open) => self.close_network(),
            (Page::Settings, Diagnostics) => self.network_page(Page::Diagnostics),
            (Page::Diagnostics, Back) => self.network_page(Page::Settings),
            (Page::Setup, Guides) => self.network_page(Page::Guides),
            (Page::Setup, Share) if !self.network.password.is_empty() => {
                self.network_page(Page::Share)
            }
            (Page::Share | Page::Guides, Back) => self.network_page(Page::Setup),
            (Page::Diagnostics, Review) if self.can_request() => {
                self.network_page(Page::ReviewProbe)
            }
            (Page::Share, Review) if self.can_request() => self.network_page(Page::ReviewShare),
            (Page::ReviewProbe, Back) => self.network_page(Page::Diagnostics),
            (Page::ReviewShare, Back) => self.network_page(Page::Share),
            (Page::ReviewProbe, Send) if self.can_request() => {
                self.send(Action::ProbeNetwork {
                    peer: self.selected[FRIEND].clone(),
                });
                self.network_page(Page::Diagnostics);
            }
            (Page::ReviewShare, Send) if self.can_request() => {
                self.send(Action::ShareNetwork {
                    peer: self.selected[FRIEND].clone(),
                    credentials: NetworkCredentials {
                        name: self.network.name.clone(),
                        password: self.network.password.clone(),
                    },
                });
                self.network_page(Page::Share);
            }
            (Page::Invite(_), Back) => self.close_network(),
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
            (Page::Settings, Check) if !self.model.network.busy => {
                self.network.reveal_page = true;
                self.send(Action::CheckNetwork)
            }
            (Page::Settings, AutoFiles) => {
                self.send(Action::AutoFiles(!self.model.network.auto_files))
            }
            (Page::Settings, ToggleSteam)
                if self.route_enabled() && !self.model.network.selected.is_empty() =>
            {
                self.send(Action::SelectNetwork {
                    id: self.model.network.selected.clone(),
                    allow_steam: !self.model.network.allow_steam,
                });
            }
            (Page::Setup, Generate) if !self.model.network.share_busy => {
                self.network.generate();
                self.network.reveal_page = true;
            }
            (Page::Setup, CopyName | CopyPassword) if !self.network.name.is_empty() => {
                self.network.copy = Some(key)
            }
            (Page::Invite(_), CopyName | CopyPassword) => self.network.copy = Some(key),
            _ => {}
        }
    }

    pub(crate) fn copy_network_value(&mut self, write: impl FnOnce(&str) -> bool) {
        let Some(key) = self.network.copy.take() else {
            return;
        };
        let name = key == NetworkKey::CopyName;
        let (network, password) = match self.network.page {
            Page::Setup => (&self.network.name, &self.network.password),
            Page::Invite(id) => {
                let Some(received) = self
                    .model
                    .network
                    .received
                    .as_ref()
                    .filter(|i| i.sequence == id)
                else {
                    return;
                };
                (&received.name, &received.password)
            }
            _ => return,
        };
        self.network.feedback = if !write(if name { network } else { password }) {
            "Буфер обмена занят. Повторите копирование."
        } else if name {
            "Имя сети скопировано."
        } else {
            "Пароль скопирован. Передайте его только друзьям."
        };
    }
}
