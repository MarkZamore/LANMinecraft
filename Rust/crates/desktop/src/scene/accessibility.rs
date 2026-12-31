//! Accessible names and navigation in the same order as the visible layout.
//! A scrolled-out card remains a member of its heading, unlike mouse hit tests.
use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accessible_invoke_rechecks_catalog_identity_after_refresh() {
        let mut ui = Ui::new(Model::default(), std::sync::mpsc::channel().0);
        let card = |id: &str| Card {
            id: id.into(),
            name: "Одинаковое название".into(),
            ..Default::default()
        };
        ui.catalog = true;
        ui.model.library = vec![card("first")].into();
        ui.catalog_item(0, rect(24., 126., 240., 225.), false);
        let before = ui.accessible_items().pop().unwrap();
        ui.model.library = vec![card("second")].into();
        ui.accessible_action(&before, true);
        assert_eq!(ui.card, None);
        let current = ui.accessible_items().pop().unwrap();
        ui.accessible_action(&current, true);
        assert_eq!(ui.card.as_deref(), Some("second"));
    }
}

pub(super) struct CatalogItem {
    index: usize,
    heading: bool,
    area: Rect,
    visible: Rect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Heading,
    Text,
    Button,
    Edit,
    Combo,
    Option,
    Link,
}

#[derive(Clone)]
pub(crate) struct Item {
    pub kind: Kind,
    pub name: String,
    pub hint: String,
    pub area: Rect,
    pub focused: bool,
    pub enabled: bool,
    key: Key,
    // An index may be reused for a different pack, peer, selection or dialog.
    target: String,
}

impl Item {
    pub fn same_control(&self, other: &Self) -> bool {
        self.kind == other.kind && self.key == other.key && self.target == other.target
    }

    pub fn focusable(&self) -> bool {
        !matches!(self.kind, Kind::Heading | Kind::Text)
    }

    pub fn invokes(&self) -> bool {
        self.focusable() && self.kind != Kind::Edit
    }
}

impl Ui {
    pub(super) fn catalog_item(&mut self, index: usize, area: Rect, heading: bool) {
        self.catalog_layout.push(CatalogItem {
            index,
            heading,
            area,
            visible: area.clipped(self.clip),
        });
    }

    pub(crate) fn accessible_items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        if self.network.visible() && self.popup.is_none() && self.notice.is_none() {
            let detail = if self.network.page == network::Page::Settings {
                self.network_status()
            } else {
                self.network.feedback
            };
            items.push(Item {
                name: format!(
                    "{}\n{}\n{}",
                    self.network_title(),
                    self.network_help(),
                    detail
                ),
                key: Key::None,
                target: String::new(),
                hint: String::new(),
                kind: Kind::Text,
                area: self.clip,
                focused: false,
                enabled: true,
            });
        }
        let message = self.notice.as_ref().or(self.toast.as_ref());
        if let Some(msg) = message {
            items.push(Item {
                name: format!("{}\n{}", msg.title, msg.detail),
                hint: String::new(),
                key: Key::None,
                target: msg.sequence.to_string(),
                kind: Kind::Text,
                enabled: true,
                focused: false,
                area: self.clip,
            });
        }
        if let Some(card) = self
            .model
            .library
            .iter()
            .find(|c| Some(&c.id) == self.card.as_ref())
        {
            items.push(Item {
                name: format!("{}\n{}\n{}", card.name, card.version, card.description),
                hint: card.playtime.clone(),
                key: Key::None,
                target: card.id.clone(),
                kind: Kind::Text,
                enabled: true,
                focused: false,
                area: self.scroll[3].clip,
            });
        }
        for hit in &self.hit {
            let key = &hit.id;
            let mut kind = Kind::Button;
            let mut target = String::new();
            let name = match key {
                Key::Play => {
                    target = self.selected[0].clone();
                    self.play_caption().into()
                }
                Key::Library if self.catalog => "Вернуться в лаунчер".into(),
                Key::Library => "Библиотека".into(),
                Key::Back => "Назад".into(),
                Key::Save if self.editing => "Сохранить никнейм".into(),
                Key::Save => "Поменять никнейм".into(),
                Key::Name | Key::Memory | Key::Draft => {
                    kind = Kind::Edit;
                    match key {
                        Key::Name => format!("Имя {}", self.name),
                        Key::Memory => format!("Память {} ГБ", self.memory),
                        _ => format!("Описание {}", self.draft),
                    }
                }
                Key::Suggest => self
                    .model
                    .recommended_gb
                    .map(|v| format!("Рекомендуется от {v} ГБ"))
                    .unwrap_or_else(|| "Рекомендуемая память".into()),
                Key::Skin => "Выбрать скин".into(),
                Key::Preset => "Пресет управления".into(),
                Key::Network(control) => {
                    if *control == NetworkKey::ToggleSteam {
                        target = self.model.network.selected.clone();
                    }
                    self.network_caption(*control)
                }
                Key::Update => "Обновить".into(),
                Key::Combo(i) => {
                    kind = Kind::Combo;
                    format!(
                        "{} {}",
                        [
                            "Сборка",
                            "Мир",
                            "Игрок",
                            "Сборка",
                            "Игрок",
                            "Кому",
                            "Способ подключения"
                        ][*i],
                        hit.tip
                    )
                }
                Key::Choice(combo, id) => {
                    kind = Kind::Option;
                    if self.popup != Some(*combo) || !self.items(*combo).iter().any(|c| c.id == *id)
                    {
                        continue;
                    }
                    hit.tip.clone()
                }
                Key::Trash(i) => {
                    target = self.selected[[0, 1, 3][*i]].clone();
                    ["Удалить сборку", "Удалить мир", "Удалить личную сборку"][*i].into()
                }
                Key::Section(i) => {
                    ["Передача мира", "Передача сборки", "Передача логов"][*i].into()
                }
                Key::Send { section, .. } => {
                    ["Передать мир", "Передать сборку", "Отправить логи"][*section].into()
                }
                Key::Membership => {
                    let Some(id) = &self.card else { continue };
                    target = id.clone();
                    if self.model.library.iter().any(|c| &c.id == id && c.added) {
                        "Убрать".into()
                    } else {
                        "Добавить".into()
                    }
                }
                Key::Link { name, url, .. } => {
                    kind = Kind::Link;
                    target = url.clone();
                    name.clone()
                }
                Key::ModText { name, .. } => {
                    kind = Kind::Text;
                    name.clone()
                }
                Key::Node(_) => "Дополнения".into(),
                Key::Libraries => "Библиотеки".into(),
                Key::Answer(i) => {
                    let Some(msg) = message else { continue };
                    let Some(button) = msg.buttons.get(*i) else {
                        continue;
                    };
                    target = msg.sequence.to_string();
                    button.clone()
                }
                Key::Steam => {
                    kind = Kind::Text;
                    self.model.steam_status()
                }
                Key::None | Key::Bar(_) | Key::Card(_) | Key::Dismiss => continue,
            };
            items.push(Item {
                kind,
                name,
                hint: hit.tip.clone(),
                area: hit.area,
                enabled: hit.enabled,
                focused: self.focus == *key,
                key: key.clone(),
                target,
            });
        }
        if self.catalog && self.card.is_none() {
            for row in &self.catalog_layout {
                let Some(card) = self.model.library.get(row.index) else {
                    continue;
                };
                let (kind, key, name, hint) = if row.heading {
                    (Kind::Heading, Key::None, card.group.clone(), String::new())
                } else {
                    (
                        Kind::Button,
                        Key::Card(row.index),
                        card.name.clone(),
                        render::library::colors(card.requirements).0.to_owned(),
                    )
                };
                items.push(Item {
                    kind,
                    name,
                    hint,
                    area: row.visible,
                    enabled: true,
                    focused: !row.heading && self.focus == key,
                    key,
                    target: card.id.clone(),
                });
            }
        }
        items
    }

    pub(crate) fn accessible_action(&mut self, item: &Item, invoke: bool) {
        if !item.focusable()
            || !self
                .accessible_items()
                .iter()
                .any(|current| current.enabled && current.same_control(item))
        {
            return;
        }
        if let Key::Card(index) = item.key
            && let Some(row) = self
                .catalog_layout
                .iter()
                .find(|r| !r.heading && r.index == index)
        {
            let scroll = &mut self.scroll[2];
            let adjustment = if row.area.y < scroll.clip.y || row.area.h >= scroll.clip.h {
                row.area.y - scroll.clip.y
            } else {
                (row.area.bottom() - scroll.clip.bottom()).max(0.)
            };
            scroll.offset = (scroll.offset + adjustment).clamp(0., scroll.max);
            scroll.cancel_motion();
        }
        self.set_focus(item.key.clone());
        if invoke && item.invokes() {
            self.activate(item.key.clone());
        }
    }
}
