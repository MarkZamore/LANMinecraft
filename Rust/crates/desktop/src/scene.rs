use crate::{model::*, paint::*};
use std::{
    collections::{HashMap, HashSet},
    sync::mpsc::Sender,
    time::Instant,
};
pub(crate) mod accessibility;
mod edit;
mod render;
use edit::Editor;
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
    Combo(usize),
    Choice(usize),
    Trash(usize),
    Section(usize),
    Send(usize),
    Draft,
    Card(usize),
    Membership,
    Link(String),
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
    offset: f32,
    target: f32,
    max: f32,
    bounce: f32,
    speed: f32,
    thumb: Rect,
}
impl Scroll {
    fn wheel(&mut self, steps: f32, animated: bool) {
        let next = self.target - steps * 36.;
        self.target = next.clamp(0., self.max);
        if !animated {
            self.offset = self.target;
            return;
        }
        if next != self.target && self.max > 0. {
            self.speed = (self.speed + 8. * (self.target - next)).clamp(-480., 480.);
        }
    }
    fn advance(&mut self, dt: f32) -> bool {
        let moving = self.offset != self.target || self.speed != 0. || self.bounce != 0.;
        self.offset += (self.target - self.offset) * (1. - (-dt / 0.075).exp());
        if (self.offset - self.target).abs() < 0.25 {
            self.offset = self.target;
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

pub struct Ui {
    pub model: Model,
    pub tx: Sender<Action>,
    pub pick_skin: bool,
    pub close: bool,
    pub motion: bool,
    pub accent: Color,
    pub editing: bool,
    pub name: String,
    pub memory: String,
    pub draft: String,
    pub reset_previews: bool,
    sent: Option<String>,
    selected: [String; 6],
    expanded: [bool; 3],
    reveal: [f32; 3],
    section_fade: [f32; 3],
    chevrons: [f32; 9],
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
    highlighted: usize,
    catalog: bool,
    card: Option<String>,
    offsets: HashMap<String, f32>,
    open: HashSet<String>,
    libraries: bool,
    scroll: [Scroll; 7],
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
    history_rows: Vec<(f32, f32)>,
}
impl Ui {
    pub fn new(model: Model, tx: Sender<Action>) -> Self {
        let mut ui = Self {
            tx,
            close: false,
            pick_skin: false,
            editing: model.name.is_empty(),
            name: model.name.clone(),
            memory: model.memory_gb.to_string(),
            motion: true,
            accent: 0xff60cdff,
            reset_previews: false,
            draft: String::new(),
            sent: None,
            selected: Default::default(),
            expanded: [false; 3],
            reveal: [0.; 3],
            section_fade: [0.; 3],
            chevrons: [0.; 9],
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
            highlighted: 0,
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
            history_rows: Vec::new(),
        };
        ui.update(model);
        ui
    }
    pub fn update(&mut self, next: Model) {
        if !self.editing
            || self.pending_name && self.name == next.name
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
        self.model = next;
        self.selected[0].clone_from(&self.model.selected_pack);
        self.selected[1].clone_from(&self.model.selected_world);
        for i in 0..6 {
            if !self.items(i).iter().any(|c| c.id == self.selected[i]) {
                self.selected[i] = self
                    .items(i)
                    .first()
                    .map(|c| c.id.clone())
                    .unwrap_or_default();
            }
        }
        if let Some(i) = self.popup {
            if self.items(i).is_empty() {
                self.popup = None;
            } else {
                self.highlighted = self.highlighted.min(self.items(i).len() - 1);
            }
        }
    }
    fn items(&self, i: usize) -> &[Choice] {
        match i {
            0 => &self.model.packs,
            1 => &self.model.worlds,
            2 | 4 => &self.model.peers,
            3 => &self.model.personal,
            _ => &self.model.diagnostic_peers,
        }
    }
    fn selected_index(&self, i: usize) -> usize {
        self.items(i)
            .iter()
            .position(|c| c.id == self.selected[i])
            .unwrap_or(0)
    }
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().min(0.25);
        self.last = now;
        let old = self.time;
        self.time += dt;
        let mut paint = false;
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
        for (i, amount) in self.chevrons.iter_mut().enumerate() {
            let expanded = if i < 3 {
                self.expanded[i]
            } else {
                self.popup == Some(i - 3)
            };
            paint |= advance(amount, expanded, 0.12);
        }
        self.transitions.retain(|path, value| {
            let opening = self.open.contains(path);
            paint |= advance(value, opening, 0.12);
            *value > 0. && *value < 1.
        });
        for i in 0..3 {
            paint |= advance(&mut self.section_fade[i], self.expanded[i], 0.16);
            let target = if self.expanded[i] { 1. } else { 0. };
            let v = &mut self.reveal[i];
            if *v != target {
                *v = if !self.motion {
                    target
                } else if target > *v {
                    (*v + dt / 0.2).min(1.)
                } else {
                    (*v - dt / 0.18).max(0.)
                };
                paint = true;
            }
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
            paint |= (self.catalog && self.model.loading_library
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
        matches!(self.hover, Key::Link(_) | Key::Card(_))
    }
    pub fn catalog_visible(&self) -> bool {
        self.catalog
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
            let ratio = ((y - s.clip.y - self.drag) / (s.clip.h - s.thumb.h).max(1.)).clamp(0., 1.);
            s.offset = s.max * ratio;
            s.target = s.offset;
            return true;
        }
        let new = self.find(x, y);
        if new == self.hover {
            return false;
        }
        if let Key::Choice(i) = new {
            self.highlighted = i;
        }
        self.hover = new;
        self.tip_time = self.time + 0.6;
        true
    }
    pub fn mouse(&mut self, x: f32, y: f32, down: bool) {
        self.pointer(x, y);
        let key = self.find(x, y);
        if down {
            if self.popup.is_some() && !matches!(key, Key::Choice(_) | Key::Bar(4)) {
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
        let _ = self.tx.send(action);
    }
    fn exit_card(&mut self) {
        if let Some(id) = self.card.take() {
            self.offsets.insert(id, self.scroll[3].offset);
        }
        self.libraries = false;
    }
    fn activate(&mut self, key: Key) {
        match key {
            Key::Play => self.send(Action::Play),
            Key::Library => {
                self.catalog = !self.catalog;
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
            Key::Update => self.send(Action::Update),
            Key::Combo(i) => {
                self.popup = Some(i);
                let parent = &mut self.scroll[0];
                parent.target = parent.offset;
                parent.speed = 0.;
                parent.bounce = 0.;
                self.highlighted = self.selected_index(i);
                let y = (self.highlighted as f32 * 36. - 108.).max(0.);
                self.scroll[4] = Scroll {
                    target: y,
                    offset: y,
                    ..Default::default()
                };
            }
            Key::Choice(j) => {
                if let Some(i) = self.popup.take() {
                    if let Some(item) = self.items(i).get(j) {
                        let id = item.id.clone();
                        self.selected[i] = id.clone();
                        if i == 0 {
                            self.send(Action::SelectPack(id));
                        } else if i == 1 {
                            self.send(Action::SelectWorld(id));
                        }
                    }
                    self.focus = Key::Combo(i);
                }
            }
            Key::Trash(0) => self.send(Action::RemovePack(self.selected[0].clone())),
            Key::Trash(1) => self.send(Action::RemoveWorld(self.selected[1].clone())),
            Key::Trash(_) => self.send(Action::RemovePersonal(self.selected[3].clone())),
            Key::Section(i) => self.expanded[i] = !self.expanded[i],
            Key::Send(0) => self.send(Action::SendWorld {
                id: self.selected[1].clone(),
                peer: self.selected[2].clone(),
            }),
            Key::Send(1) => self.send(Action::SendPack {
                id: self.selected[3].clone(),
                peer: self.selected[4].clone(),
            }),
            Key::Send(_) => {
                self.sent = Some(self.draft.clone());
                self.send(Action::SendReport {
                    peer: self.selected[5].clone(),
                    text: self.draft.clone(),
                });
            }
            Key::Card(i) => {
                if let Some(card) = self.model.library.get(i) {
                    let offset = self.offsets.get(&card.id).copied().unwrap_or(0.);
                    self.scroll[3] = Scroll {
                        target: offset,
                        offset,
                        ..Default::default()
                    };
                    self.card = Some(card.id.clone());
                    self.focus = Key::None;
                }
            }
            Key::Membership => {
                if let Some(id) = &self.card {
                    self.send(Action::ToggleMembership(id.clone()));
                }
            }
            Key::Link(url) => self.send(Action::OpenLink(url)),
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
                27 | 115 => self.popup = None,
                38 | 40 if alt => self.popup = None,
                38 | 40 => {
                    let n = self.items(i).len();
                    if n > 0 {
                        self.highlighted = self
                            .highlighted
                            .saturating_add_signed(if vk == 38 { -1 } else { 1 })
                            .min(n - 1);
                        let s = &mut self.scroll[4];
                        let y = self.highlighted as f32 * 36.;
                        s.target = y.min(s.target).max(y + 36. - s.clip.h).max(0.);
                        s.offset = s.target;
                    }
                }
                13 | 32 => self.activate(Key::Choice(self.highlighted)),
                _ => {}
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
