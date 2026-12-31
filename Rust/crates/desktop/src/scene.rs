use crate::{model::*, paint::*};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
pub(crate) mod accessibility;
mod edit;
mod network;
mod render;
use edit::Editor;
use network::{FRIEND, NETWORK_SCROLL, NetworkKey, NetworkPanel, ROUTE};
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Key {
    #[default]
    None,
    Play,
    Library,
    Back,
    Save,
    Name,
    Memory,
    Suggest,
    Skin,
    Preset,
    Update,
    Network(NetworkKey),
    Combo(usize),
    Choice(usize, String),
    Trash(usize),
    Section(usize),
    // A press, keyboard focus or UIA invocation belongs to the displayed
    // recipient and content, never to whichever item later occupies that row.
    Send {
        section: usize,
        peer: String,
        payload: String,
    },
    Draft,
    Card(usize),
    Membership,
    Link {
        path: String,
        name: String,
        url: String,
    },
    ModText {
        path: String,
        name: String,
    },
    Node(String),
    Libraries,
    Answer(usize),
    Dismiss,
    Bar(usize),
    Steam,
}
#[derive(Clone, Debug)]
struct Hit {
    id: Key,
    area: Rect,
    enabled: bool,
    tip: String,
}
#[derive(Debug, Default)]
struct Scroll {
    clip: Rect,
    track: Rect,
    offset: f32,
    target: f32,
    max: f32,
    bounce: f32,
    speed: f32,
    pending: f32,
    thumb: Rect,
}
impl Scroll {
    fn wheel(&mut self, steps: f32, animated: bool) {
        if self.max <= 0. || steps == 0. {
            return;
        }
        let next = self.target - steps * 36.;
        self.target = next.clamp(0., self.max);
        if !animated {
            self.offset = self.target;
            self.cancel_motion();
            return;
        }
        if next != self.target {
            let impulse = 8. * (self.target - next);
            if (self.offset - self.target).abs() < 0.5 {
                self.bounce = (self.bounce + impulse.signum() * 1.5).clamp(-18., 18.);
                self.speed = (self.speed + impulse).clamp(-480., 480.);
            } else {
                self.pending = (self.pending + impulse).clamp(-480., 480.);
            }
        } else if self.target > 0. && self.target < self.max {
            self.pending = 0.;
        }
    }
    fn cancel_motion(&mut self) {
        self.target = self.offset;
        self.speed = 0.;
        self.bounce = 0.;
        self.pending = 0.;
    }
    fn advance(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0., 0.25);
        let moving = self.offset != self.target || self.speed != 0. || self.bounce != 0.;
        self.offset += (self.target - self.offset) * (1. - (-dt / 0.075).exp());
        if (self.offset - self.target).abs() < 0.25 {
            self.offset = self.target;
        }
        if (self.offset - self.target).abs() <= 4. {
            self.speed = (self.speed + self.pending).clamp(-480., 480.);
            self.pending = 0.;
        }
        let freq = 156f32.sqrt();
        let (s, c) = (dt * freq).sin_cos();
        let d = (-12. * dt).exp();
        let y = self.bounce;
        self.bounce = ((y * c + (self.speed + 12. * y) * s / freq) * d).clamp(-18., 18.);
        self.speed = (self.speed * c - (self.speed * 12. + 300. * y) * s / freq) * d;
        if self.speed.abs() < 0.5 && self.bounce.abs() < 0.05 {
            self.speed = 0.;
            self.bounce = 0.;
        }
        moving
    }
    fn shown(&self) -> f32 {
        self.offset - self.bounce
    }
}

/// WPF starts a reversed animation at the current value and still uses the
/// complete duration of its replacement clock.
#[derive(Clone, Copy, Default)]
struct Motion {
    from: f32,
    to: f32,
    t: f32,
    value: f32,
}
impl Motion {
    fn advance(&mut self, show: bool, dt: f32, seconds: f32, curve: fn(f32) -> f32) -> bool {
        let target = if show { 1. } else { 0. };
        if self.to != target {
            self.to = target;
            self.from = self.value;
            self.t = 0.;
        }
        if self.value == target {
            return false;
        }
        self.t = (self.t + dt / seconds).min(1.);
        self.value = if self.t == 1. {
            target
        } else {
            self.from + curve(self.t) * (target - self.from)
        };
        true
    }
}
fn cubic(t: f32) -> f32 {
    if t < 0.5 {
        4. * t.powi(3)
    } else {
        1. - 4. * (1. - t).powi(3)
    }
}

pub struct Ui {
    pub model: Model,
    pub tx: crate::Actions,
    pub pick_skin: bool,
    pub close: bool,
    pub motion: bool,
    pub accent: Color,
    pub editing: bool,
    pub name: String,
    pub memory: String,
    pub draft: String,
    pub reset_previews: bool,
    maintenance_presented: bool,
    sent: Option<String>,
    selected: [String; 8],
    network: NetworkPanel,
    expanded: [bool; 3],
    reveal_incoming_pack: bool,
    repositioned: bool,
    reveal: [Motion; 5],
    section_fade: [Motion; 5],
    chevrons: [Motion; 13],
    transitions: HashMap<String, f32>,
    hover: Key,
    press: Key,
    focus: Key,
    hit: Vec<Hit>,
    catalog_layout: Vec<accessibility::CatalogItem>,
    cursor: (f32, f32),
    editor: Editor,
    pending_name: bool,
    marquee: bool,
    popup: Option<usize>,
    catalog: bool,
    card: Option<String>,
    offsets: HashMap<String, f32>,
    open: HashSet<String>,
    libraries: bool,
    scroll: [Scroll; 8],
    clip: Rect,
    drag: f32,
    time: f32,
    last: Instant,
    tip_time: f32,
    pub notice: Option<Message>,
    pub toast: Option<Message>,
    toast_start: f32,
    sequence: u64,
    history_width: f32,
    history_shown: usize,
    history_rows: Vec<(f32, f32)>,
}
impl Ui {
    pub fn new(model: Model, tx: impl Into<crate::Actions>) -> Self {
        let mut ui = Self {
            tx: tx.into(),
            close: false,
            pick_skin: false,
            editing: model.name.is_empty(),
            name: model.name.clone(),
            memory: model.memory_gb.to_string(),
            motion: true,
            accent: 0xff60cdff,
            reset_previews: false,
            maintenance_presented: false,
            draft: String::new(),
            sent: None,
            selected: Default::default(),
            network: NetworkPanel::default(),
            expanded: [false; 3],
            reveal_incoming_pack: false,
            repositioned: false,
            reveal: Default::default(),
            section_fade: Default::default(),
            chevrons: Default::default(),
            transitions: HashMap::new(),
            hover: Key::None,
            press: Key::None,
            focus: Key::None,
            hit: Vec::new(),
            catalog_layout: Vec::new(),
            cursor: (-1., -1.),
            editor: Editor::default(),
            pending_name: false,
            marquee: false,
            popup: None,
            catalog: false,
            card: None,
            offsets: Default::default(),
            open: Default::default(),
            libraries: false,
            scroll: Default::default(),
            clip: Rect::default(),
            drag: 0.,
            time: 0.,
            last: Instant::now(),
            tip_time: 0.,
            notice: None,
            toast: None,
            toast_start: 0.,
            sequence: 0,
            model: Model::default(),
            history_width: 0.,
            history_shown: 0,
            history_rows: Vec::new(),
        };
        ui.update(model);
        ui
    }
    fn play_enabled(&self) -> bool {
        self.model.can_play && !(self.editing && !self.name.is_empty())
    }

    // UI Automation must expose the caption currently shown by the window.
    fn play_caption(&self) -> &str {
        if self.model.running {
            "Игра запущена"
        } else if !self.model.preparing
            && !self.play_enabled()
            && !self.model.steam_deferred
            && self.model.steam_name.is_none()
        {
            "Включите Steam"
        } else if self.model.play.caption.is_empty() {
            "Играть"
        } else {
            &self.model.play.caption
        }
    }

    pub(crate) fn presented(&mut self) {
        if !self.catalog && self.model.maintenance == "100%" && !self.maintenance_presented {
            self.maintenance_presented = true;
            self.tx.send(Action::MaintenancePresented);
        }
    }

    pub fn update(&mut self, next: Model) {
        let previous_invite = self
            .model
            .network
            .received
            .as_ref()
            .map(|value| value.sequence);
        if next.maintenance != "100%" {
            self.maintenance_presented = false;
        }
        if next.pack_offers_accepted > self.model.pack_offers_accepted {
            self.deactivate();
            self.close_network();
            self.exit_card();
            self.catalog = false;
            self.expanded[1] = true;
            self.reveal_incoming_pack = true;
        }
        if !self.editing
            || self.pending_name && self.name.trim() == next.name
            || self.name.is_empty() && self.model.name.is_empty() && self.focus != Key::Name
        {
            self.name.clone_from(&next.name);
            self.editing = self.name.is_empty();
            self.pending_name = false;
            if self.focus == Key::Name {
                self.reset_edit();
            }
        }
        if self.focus != Key::Memory {
            self.memory = next.memory_gb.to_string();
        }
        if next.reports_delivered > self.model.reports_delivered
            && self.sent.take().as_ref() == Some(&self.draft)
        {
            self.draft.clear();
            if self.focus == Key::Draft {
                self.reset_edit();
            }
        }
        if let Some(msg) = &next.message {
            if msg.sequence > self.sequence {
                self.sequence = msg.sequence;
                if msg.toast {
                    self.toast = Some(msg.clone());
                    self.toast_start = self.time;
                } else {
                    self.notice = Some(msg.clone());
                    self.popup = None;
                    self.focus = Key::None;
                }
            }
        } else {
            self.notice = None;
        }
        if self
            .card
            .as_ref()
            .is_some_and(|id| !next.library.iter().any(|c| &c.id == id))
        {
            self.card = None;
        }
        self.reset_previews |= !std::sync::Arc::ptr_eq(&self.model.library, &next.library);
        if !std::sync::Arc::ptr_eq(&self.model.changelog, &next.changelog) {
            self.history_rows.clear();
        }
        self.close |= next.close;
        if self.network.visible()
            && (self.model.network.selected != next.network.selected
                || self.model.network.allow_steam != next.network.allow_steam)
        {
            self.press = Key::None;
        }
        self.model = next;
        self.sync_network_panel(previous_invite);
        if self.network.visible() {
            self.refresh_routes();
        }
        self.selected[0].clone_from(&self.model.selected_pack);
        self.selected[1].clone_from(&self.model.selected_world);
        for i in 0..6 {
            if !self.items(i).iter().any(|c| c.id == self.selected[i]) {
                // 558 assigns a fallback to world and report recipients only.
                if i == 4 {
                    self.selected[i].clear();
                    continue;
                }
                self.selected[i] = self
                    .items(i)
                    .first()
                    .map(|c| c.id.clone())
                    .unwrap_or_default();
            }
        }
        if self.popup.is_some_and(|i| self.items(i).is_empty()) {
            self.popup = None;
        }
        if self.stale_send(&self.press) {
            self.press = Key::None;
        }
        if self.stale_send(&self.focus) {
            self.focus = Key::None;
        }
    }
    fn items(&self, i: usize) -> &[Choice] {
        match i {
            0 => &self.model.packs,
            1 => &self.model.worlds,
            2 | 4 => &self.model.peers,
            3 => &self.model.personal,
            ROUTE => &self.network.routes,
            FRIEND => &self.model.network.friends,
            _ => &self.model.diagnostic_peers,
        }
    }
    fn selected_index(&self, i: usize) -> Option<usize> {
        self.items(i).iter().position(|c| c.id == self.selected[i])
    }
    fn send_pair(&self, section: usize) -> (&str, &str) {
        match section {
            0 => (&self.selected[2], &self.selected[1]),
            1 => (&self.selected[4], &self.selected[3]),
            _ => (&self.selected[5], &self.draft),
        }
    }
    fn send_key(&self, section: usize) -> Key {
        let (peer, payload) = self.send_pair(section);
        Key::Send {
            section,
            peer: peer.into(),
            payload: payload.into(),
        }
    }
    fn can_send(&self, section: usize) -> bool {
        let (peer, payload) = self.send_pair(section);
        if peer.is_empty() {
            return false;
        }
        let m = &self.model;
        if section == 2 {
            return m.can_send_report;
        }
        !payload.is_empty()
            && (if section == 0 {
                m.can_send_world
            } else {
                m.can_send_pack
            })
            && !m.unavailable_peers.iter().any(|p| p == peer)
    }
    fn stale_send(&self, key: &Key) -> bool {
        matches!(key, Key::Send { section, peer, payload }
            if !self.can_send(*section) || self.send_pair(*section) != (peer.as_str(), payload.as_str()))
    }
    pub fn tick(&mut self) -> bool {
        self.tick_at(Instant::now())
    }
    fn tick_at(&mut self, now: Instant) -> bool {
        let dt = (now - self.last).as_secs_f32().min(0.25);
        self.last = now;
        let old = self.time;
        self.time += dt;
        let mut paint = std::mem::take(&mut self.repositioned);
        let advance = |value: &mut f32, goal: bool, duration: f32| {
            let previous = *value;
            let step = if self.motion { dt / duration } else { 1. };
            *value = if goal {
                (*value + step).min(1.)
            } else {
                (*value - step).max(0.)
            };
            previous != *value
        };
        let motion_step = if self.motion { dt } else { 1. };
        for (i, amount) in self.chevrons.iter_mut().enumerate() {
            let expanded = if i < 3 {
                self.expanded[i]
            } else if i == 9 {
                self.libraries
            } else if i == 12 {
                self.network.visible()
            } else if i >= 10 {
                self.popup == Some(i - 4)
            } else {
                self.popup == Some(i - 3)
            };
            paint |= amount.advance(expanded, motion_step, 0.12, |t| 1. - (1. - t).powi(3));
        }
        self.transitions.retain(|path, value| {
            let opening = self.open.contains(path);
            paint |= advance(value, opening, 0.12);
            *value > 0. && *value < 1.
        });
        for i in 0..5 {
            let show = if i < 3 {
                self.expanded[i]
            } else if i == 4 {
                self.network.visible()
            } else {
                self.libraries
            };
            paint |= self.section_fade[i].advance(show, motion_step, 0.16, |t| t);
            paint |=
                self.reveal[i].advance(show, motion_step, if show { 0.2 } else { 0.18 }, cubic);
        }
        for (i, s) in self.scroll.iter_mut().enumerate() {
            if self.popup.is_none() || i == 4 {
                paint |= s.advance(dt);
            }
        }
        if self.toast.is_some() {
            let age = self.time - self.toast_start;
            if age > 7.35 {
                self.toast = None;
            }
            paint |= !(0.2..7.).contains(&age);
        }
        if self.motion {
            paint |= self.marquee;
            paint |= (self.catalog && self.model.loading_library && self.model.library.is_empty()
                || !self.catalog
                    && (self.model.play.dots
                        || self.model.update.dots
                        || !self.model.maintenance.is_empty()))
                && (old / 0.45) as i32 != (self.time / 0.45) as i32;
            paint |= !self.catalog
                && [
                    &self.model.play,
                    &self.model.world_transfer,
                    &self.model.pack_transfer,
                ]
                .iter()
                .any(|p| p.fraction.is_some_and(|v| v < 0.));
        }
        paint |= self.editing_text() && (old * 2.) as u32 != (self.time * 2.) as u32;
        paint || (old < self.tip_time && self.time >= self.tip_time)
    }
    fn find(&self, x: f32, y: f32) -> Key {
        self.hit
            .iter()
            .rev()
            .find(|h| h.area.contains(x, y))
            .map(|h| h.id.clone())
            .unwrap_or_default()
    }
    pub fn hover_text(&self) -> bool {
        matches!(self.hover, Key::Name | Key::Draft | Key::Memory)
            && self.hit.iter().any(|h| h.enabled && h.id == self.hover)
    }
    pub fn hover_link(&self) -> bool {
        matches!(self.hover, Key::Link { .. } | Key::Card(_))
            || (self.hover == Key::Steam && self.model.can_connect_steam())
    }
    pub fn awaiting_initial_cards(&self) -> bool {
        self.model.loading_library && self.model.library.is_empty() && self.time < 0.25
    }
    pub fn catalog_visible(&self) -> bool {
        self.catalog
    }
    pub fn list_open(&self) -> bool {
        self.popup.is_some()
    }
    pub fn deactivate(&mut self) {
        self.popup = None;
        self.press = Key::None;
        self.hover = Key::None;
        self.tip_time = f32::INFINITY;
    }
    pub fn step_soon(&mut self) {
        self.last = Instant::now();
    }
    pub fn pointer(&mut self, x: f32, y: f32) -> bool {
        self.cursor = (x, y);
        if self.press == self.focus && self.editing_text() {
            self.click_edit(x, y, true);
            return true;
        }
        if let Key::Bar(i) = self.press {
            let s = &mut self.scroll[i];
            let ratio =
                ((y - s.track.y - self.drag) / (s.track.h - s.thumb.h).max(1.)).clamp(0., 1.);
            s.offset = s.max * ratio;
            s.cancel_motion();
            return true;
        }
        let new = self.find(x, y);
        if new == self.hover {
            return false;
        }
        self.hover = new;
        self.tip_time = self.time + 0.6;
        true
    }
    pub fn mouse(&mut self, x: f32, y: f32, down: bool) {
        self.pointer(x, y);
        let key = self.find(x, y);
        if down {
            if self.popup.is_some() && !matches!(key, Key::Choice(..) | Key::Bar(4)) {
                self.popup = None;
                self.press = Key::None;
                return;
            }
            if self.hit.iter().any(|h| h.id == key && !h.enabled) {
                return;
            }
            if let Key::Bar(i) = key {
                let s = &self.scroll[i];
                self.drag = if y >= s.thumb.y && y <= s.thumb.bottom() {
                    y - s.thumb.y
                } else {
                    s.thumb.h / 2.
                };
            }
            if !matches!(key, Key::Bar(_)) {
                self.set_focus(key.clone());
            }
            self.click_edit(x, y, false);
            self.press = key;
        } else {
            let press = std::mem::take(&mut self.press);
            if key == press && self.hit.iter().any(|h| h.enabled && h.id == key) {
                self.activate(key);
            }
        }
    }
    pub fn wheel(&mut self, x: f32, y: f32, steps: f32) {
        let index = if self.popup.is_some() {
            4
        } else if self.notice.is_some() {
            5
        } else if self.card.is_some() {
            3
        } else if self.catalog {
            2
        } else if self.network.scrollable()
            && self.scroll[NETWORK_SCROLL].max > 0.
            && self.scroll[0].clip.contains(x, y)
            && self.scroll[NETWORK_SCROLL].clip.contains(x, y)
        {
            NETWORK_SCROLL
        } else if self.scroll[6].max > 0. && matches!(self.find(x, y), Key::Draft | Key::Bar(6)) {
            6
        } else if self.scroll[1].clip.contains(x, y) {
            1
        } else {
            0
        };
        self.scroll[index].wheel(steps, self.motion);
    }
    fn send(&self, action: Action) {
        self.tx.send(action);
    }
    fn exit_card(&mut self) {
        if let Some(id) = self.card.take() {
            self.offsets.insert(id, self.scroll[3].offset);
        }
        self.libraries = false;
        self.reveal[3] = Motion::default();
        self.section_fade[3] = Motion::default();
        self.chevrons[9] = Motion::default();
    }
    fn activate(&mut self, key: Key) {
        // The model can change before the next paint updates hit testing.
        if self.stale_send(&key) {
            return;
        }
        match key {
            Key::Play => {
                self.set_focus(Key::Play);
                let editing_name = self.editing;
                self.name.clone_from(&self.model.name);
                self.editing = false;
                self.pending_name = false;
                self.send(Action::Play { editing_name });
            }
            Key::Library => {
                self.catalog = !self.catalog;
                if self.network.watching() {
                    self.send(Action::WatchNetwork(!self.catalog));
                }
                self.focus = Key::None;
            }
            Key::Back => self.exit_card(),
            Key::Save => {
                if self.editing {
                    self.pending_name = true;
                    self.send(Action::SaveName(self.name.clone()));
                } else {
                    self.editing = true;
                    self.set_focus(Key::Name);
                    self.editor.anchor = 0;
                }
            }
            Key::Suggest => {
                if let Some(gb) = self.model.recommended_gb {
                    self.send(Action::SetMemory(gb));
                }
            }
            Key::Skin => self.pick_skin = true,
            Key::Preset => self.send(Action::ApplyPreset),
            Key::Steam if self.model.can_connect_steam() => self.send(Action::ConnectSteam),
            Key::Network(action) => self.network_action(action),
            Key::Update => self.send(Action::Update),
            Key::Combo(i) => {
                if self.popup.take() == Some(i) || self.items(i).is_empty() {
                    return;
                }
                self.popup = Some(i);
                self.scroll[0].cancel_motion();
                self.scroll[NETWORK_SCROLL].cancel_motion();
                let y = (self.selected_index(i).unwrap_or(0) as f32 * 36. - 108.).max(0.);
                self.scroll[4] = Scroll {
                    target: y,
                    offset: y,
                    ..Default::default()
                };
            }
            Key::Choice(i, id) => {
                if self.popup == Some(i) && self.items(i).iter().any(|item| item.id == id) {
                    self.popup = None;
                    let changed = self.selected[i] != id;
                    if changed && i != ROUTE {
                        self.selected[i] = id.clone();
                    }
                    if changed && i == ROUTE {
                        self.select_route(id);
                    } else if changed && i == 0 {
                        self.send(Action::SelectPack(id));
                    } else if changed && i == 1 {
                        self.send(Action::SelectWorld(id));
                    }
                    self.focus = Key::Combo(i);
                }
            }
            Key::Trash(0) => self.send(Action::RemovePack(self.selected[0].clone())),
            Key::Trash(1) => self.send(Action::RemoveWorld(self.selected[1].clone())),
            Key::Trash(_) => self.send(Action::RemovePersonal(self.selected[3].clone())),
            Key::Section(i) => {
                self.expanded[i] = !self.expanded[i];
                if i == 1 {
                    self.reveal_incoming_pack = false;
                }
            }
            Key::Send {
                section,
                peer,
                payload,
            } => match section {
                0 => self.send(Action::SendWorld { id: payload, peer }),
                1 => self.send(Action::SendPack { id: payload, peer }),
                _ => {
                    self.sent = Some(payload.clone());
                    self.send(Action::SendReport {
                        peer,
                        text: payload,
                    });
                }
            },
            Key::Card(i) => {
                if let Some(card) = self.model.library.get(i) {
                    let offset = self.offsets.get(&card.id).copied().unwrap_or(0.);
                    self.scroll[3] = Scroll {
                        target: offset,
                        offset,
                        ..Default::default()
                    };
                    if card.deferred {
                        self.send(Action::CardDetails(card.id.clone()));
                    }
                    self.card = Some(card.id.clone());
                    self.focus = Key::None;
                }
            }
            Key::Membership => {
                if let Some(id) = &self.card {
                    self.send(Action::ToggleMembership(id.clone()));
                }
            }
            Key::Link { url, .. } => self.send(Action::OpenLink(url)),
            Key::Node(path) => {
                let was_expanded = self.open.remove(&path);
                if self.motion {
                    self.transitions
                        .entry(path.clone())
                        .or_insert(if was_expanded { 1. } else { 0. });
                }
                if !was_expanded {
                    self.open.insert(path);
                }
            }
            Key::Libraries => self.libraries = !self.libraries,
            Key::Answer(_) | Key::Dismiss => {
                if let Some(msg) = self.notice.take() {
                    let button = if let Key::Answer(i) = key {
                        Some(i)
                    } else {
                        None
                    };
                    self.send(Action::Answer {
                        sequence: msg.sequence,
                        button,
                    });
                }
            }
            _ => {}
        }
    }
    pub fn request_close(&mut self) {
        if self.notice.is_some() {
            self.activate(Key::Dismiss);
        } else {
            self.send(Action::Close);
            self.close = true;
        }
    }
    pub fn toast_phase(&self) -> (f32, f32) {
        let age = self.time - self.toast_start;
        if !self.motion {
            return (1., 0.);
        }
        let up = (age / 0.2).clamp(0., 1.);
        let fade = ((7.35 - age) / 0.35).clamp(0., 1.);
        (up.min(fade), 16. * (1. - up))
    }
    fn set_focus(&mut self, key: Key) {
        if self.focus == key {
            return;
        }
        if self.focus == Key::Memory && key != Key::Memory {
            let gb = self
                .memory
                .parse::<u32>()
                .ok()
                .filter(|v| *v > 0)
                .unwrap_or(self.model.memory_gb);
            let gb = gb.min(self.model.max_memory_gb.max(self.model.memory_gb));
            self.memory = gb.to_string();
            if gb != self.model.memory_gb {
                self.send(Action::SetMemory(gb));
            }
        }
        self.focus = key;
        self.reset_edit();
    }
    pub fn editing_text(&self) -> bool {
        matches!(self.focus, Key::Memory | Key::Draft) || (self.focus == Key::Name && self.editing)
    }
    pub fn key(&mut self, vk: u32, shift: bool, ctrl: bool, alt: bool) {
        if let Some(i) = self.popup {
            match vk {
                13 | 27 | 115 => self.popup = None,
                38 | 40 if alt => self.popup = None,
                32..=36 | 38 | 40 => {
                    let n = self.items(i).len();
                    if n > 0 {
                        let selected = self.selected_index(i);
                        let current = selected.unwrap_or(0);
                        let page = (self.scroll[4].clip.h / 36.).floor().max(1.) as usize;
                        let next = match vk {
                            32 => current,
                            35 => n - 1,
                            _ if selected.is_none() => 0,
                            33 => current.saturating_sub(page),
                            34 => (current + page).min(n - 1),
                            36 => 0,
                            38 => current.saturating_sub(1),
                            _ => (current + 1).min(n - 1),
                        };
                        if vk == 32 || selected != Some(next) {
                            self.activate(Key::Choice(i, self.items(i)[next].id.clone()));
                        }
                    }
                }
                _ => {}
            }
            if self.popup.is_none() {
                self.focus = Key::Combo(i);
            }
            return;
        }
        if vk == 9 {
            let keys: Vec<_> = self
                .hit
                .iter()
                .filter(|h| h.enabled && !matches!(h.id, Key::Bar(_)))
                .map(|h| h.id.clone())
                .collect();
            if keys.is_empty() {
                return;
            }
            let size = keys.len();
            let index = keys.iter().position(|k| *k == self.focus);
            let next = if shift {
                (index.unwrap_or(0) + size - 1) % size
            } else {
                index.map_or(0, |i| (i + 1) % size)
            };
            self.set_focus(keys[next].clone());
            return;
        }
        if let Some(msg) = &self.notice {
            if vk == 27 {
                self.activate(Key::Dismiss);
            } else if matches!(vk, 13 | 32) && matches!(self.focus, Key::Answer(_) | Key::Dismiss) {
                self.activate(self.focus.clone());
            } else if vk == 13 {
                if msg.buttons.is_empty() {
                    self.activate(Key::Dismiss);
                } else if let Some(i) = msg.default_button.filter(|i| *i < msg.buttons.len()) {
                    self.activate(Key::Answer(i));
                }
            } else if matches!(vk, 33 | 34 | 38 | 40) {
                let step = if matches!(vk, 33 | 34) { 6. } else { 1. };
                self.wheel(0., 0., if matches!(vk, 33 | 38) { step } else { -step });
            }
            return;
        }
        if self.editing_text() {
            self.edit_key(vk, shift, ctrl);
            return;
        }
        match vk {
            27 if !self.catalog && self.network.visible() => self.network_action(NetworkKey::Back),
            38 | 40
                if !self.catalog
                    && self.network.scrollable()
                    && !matches!(self.focus, Key::Combo(_)) =>
            {
                self.scroll[NETWORK_SCROLL].wheel(if vk == 38 { 1. } else { -1. }, self.motion)
            }
            27 if self.card.is_some() => self.exit_card(),
            27 if self.catalog => self.catalog = false,
            33 | 34 => self.wheel(
                self.cursor.0,
                self.cursor.1,
                if vk == 33 { 6. } else { -6. },
            ),
            13 | 32 | 40 | 115 | 38
                if (matches!(self.focus, Key::Combo(_)) || matches!(vk, 13 | 32))
                    && self.hit.iter().any(|h| h.id == self.focus && h.enabled) =>
            {
                self.activate(self.focus.clone());
            }
            _ => {}
        }
    }
}

pub(crate) fn library_columns(window_width: f32) -> usize {
    ((window_width - 48. + 16.) / 256.).floor().max(1.) as usize
}
