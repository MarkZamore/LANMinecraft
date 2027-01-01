use super::*;
use Align::{Center, Left, Wrap};
use Font::{Body, Button, Caption, Heading, Paragraph, Tag};
mod dialog;
pub(super) mod library;
mod network;

/// Presentation flags which WPF initially reads from MainWindow.xaml and
/// refreshes separately in RefreshUi after the application's handlers run.
#[derive(Clone, Copy)]
pub(super) struct ControlState {
    pub editing_name: bool,
    pub recommendation_enabled: bool,
    pub send_enabled: [bool; 2],
    pub progress_enabled: [bool; 2],
}
impl ControlState {
    fn current(ui: &Ui) -> Self {
        let m = &ui.model;
        let send_enabled = [ui.can_send(0), ui.can_send(1)];
        Self {
            editing_name: ui.editing,
            recommendation_enabled: !m.busy && !m.running && m.recommended_gb.is_some(),
            send_enabled,
            progress_enabled: [
                send_enabled[0] || m.world_transfer.fraction.is_some(),
                send_enabled[1] || m.pack_transfer.fraction.is_some(),
            ],
        }
    }
}

fn label(value: &str, fallback: &str) -> String {
    if value.is_empty() {
        fallback.into()
    } else {
        value.into()
    }
}

impl Ui {
    fn hit(&mut self, id: Key, area: Rect, enabled: bool, tip: &str) {
        let area = area.clipped(self.clip);
        if area.w > 0. && area.h > 0. {
            self.hit.push(Hit {
                id,
                area,
                enabled,
                tip: tip.into(),
            });
        }
    }
    fn surface(&self, c: &Canvas, id: &Key, r: Rect, enabled: bool, primary: bool) {
        let pressed = self.press == *id && self.hover == *id;
        let hover = self.hover == *id || self.focus == *id && self.press == Key::None;
        let color = if !enabled {
            SURFACE
        } else if primary {
            if pressed {
                0xd63aa272
            } else if hover {
                0xd658c48f
            } else {
                PRIMARY
            }
        } else if pressed {
            PRESSED
        } else if hover {
            HOVER
        } else {
            SURFACE
        };
        if !primary || !enabled {
            c.framed(r, color, if enabled { BORDER } else { 0x0affffff });
        } else {
            c.fill(r, 8., color);
        }
    }
    fn button(&mut self, c: &Canvas, id: Key, r: Rect, text: &str, enabled: bool) {
        let heading = matches!(id, Key::Library | Key::Play);
        let primary = id == Key::Play;
        self.surface(c, &id, r, enabled, primary);
        let color = if !enabled {
            DISABLED
        } else if primary {
            DARK
        } else if self.press == id {
            0xb3ffffff
        } else {
            TEXT
        };
        c.text(
            r.inset(4., 0.),
            text,
            if heading { Heading } else { Button },
            color,
            Center,
        );
        let hint = match id {
            Key::Preset => self.model.preset_hint.clone(),
            Key::Skin => self.model.skin_hint.clone(),
            _ => String::new(),
        };
        self.hit(id, r, enabled, &hint);
    }
    fn progress(
        &self,
        c: &Canvas,
        r: Rect,
        p: &Progress,
        default: &str,
        enabled: bool,
        play: bool,
    ) {
        if !play {
            c.framed(r, SURFACE, if enabled { BORDER } else { 0x0affffff });
        }
        if let Some(f) = p.fraction {
            let (track, radius) = if play && enabled {
                (r, 8.)
            } else {
                (r.inset(1., 1.), 7.5)
            };
            let amount = if f < 0. { 120. } else { track.w * f.min(1.) };
            let x = if f < 0. {
                if self.motion {
                    (self.time * 145.) % (track.w + amount) - amount
                } else {
                    (track.w - amount) / 2.
                }
            } else {
                0.
            };
            let fill = rect(track.x + x, track.y, amount, track.h);
            c.progress_clip(track, radius, fill, || {
                if !play && f < 0. {
                    c.glow(fill);
                } else {
                    c.fill(fill, 8., if play { 0xd63aa272 } else { 0x4d97afc3 });
                }
            });
        }
        let mut text = label(&p.caption, default);
        if p.dots {
            text += self.dots();
        }
        let color = if !enabled {
            DISABLED
        } else if play {
            DARK
        } else {
            TEXT
        };
        let font = if play { Heading } else { Body };
        if c.metrics(&text, font, 4096.).0 > r.w - 8. {
            c.text(r.inset(3., 0.), &text, font, color, Align::WrapCenter);
        } else {
            let mut box_ = r.inset(4., 0.);
            if !play {
                box_.y -= 2.;
            }
            c.text(box_, &text, font, color, Center);
        }
    }
    fn dots(&self) -> &'static str {
        if self.motion {
            [".", "..", "..."][(self.time / 0.45) as usize % 3]
        } else {
            "..."
        }
    }
    fn chevron(&self, c: &Canvas, r: Rect, progress: f32, color: Color) {
        let (s, co) = (progress * std::f32::consts::FRAC_PI_2).sin_cos();
        let point = |a: f32, b: f32| {
            (
                r.x + r.w / 2. + co * a - s * b,
                r.y + r.h / 2. + s * a + co * b,
            )
        };
        c.line(point(-2.5, -5.), point(2.5, 0.), color);
        c.line(point(2.5, 0.), point(-2.5, 5.), color);
    }
    fn combo(&mut self, c: &Canvas, i: usize, r: Rect, enabled: bool) {
        let items = self.items(i);
        let fallback = match i {
            0 => "Сборки в библиотеке",
            1 => "Нет миров для передачи",
            3 => "Нет личных сборок для передачи",
            ROUTE => "Сеть недоступна",
            FRIEND if items.is_empty() => "Нет доступных друзей",
            FRIEND => "Выберите друга в Steam",
            4 if !items.is_empty() => "",
            _ => "Нет игроков в сети",
        };
        let text = self
            .selected_index(i)
            .map_or(fallback, |j| items[j].label.as_str())
            .to_owned();
        let active = enabled && items.len() > usize::from(matches!(i, 0 | 1 | 3));
        let color = if active { TEXT } else { DISABLED };
        self.surface(c, &Key::Combo(i), r, active, false);
        let y = if i == 0 || c.scale == 1. {
            r.y - 1. / c.scale
        } else {
            r.y
        };
        c.text(rect(r.x + 13., y, r.w - 42., r.h), &text, Body, color, Left);
        self.chevron(
            c,
            rect(r.right() - 34., r.y, 32., r.h),
            self.chevrons[if i >= ROUTE { 4 + i } else { 3 + i }].value,
            color,
        );
        self.hit(Key::Combo(i), r, active, &text);
    }
    fn trash(&mut self, c: &Canvas, i: usize, r: Rect, enabled: bool) {
        let center = (r.x + r.w / 2., r.y + r.h / 2.);
        // Stretch=Uniform on the 12×12 path in the 16×16 trash SVG.
        let factor = (16. - 1.25) / 12.;
        let point =
            |(x, y): (f32, f32)| (center.0 + (x - 8.) * factor, center.1 + (y - 8.) * factor);
        let id = Key::Trash(i);
        let color = if !enabled {
            DISABLED
        } else if self.hover == id {
            TEXT
        } else {
            MUTED
        };
        for path in [
            &[(2., 4.), (14., 4.)][..],
            &[(6., 4.), (6., 2.), (10., 2.), (10., 4.)],
            &[(4., 4.), (5., 14.), (11., 14.), (12., 4.)],
            &[(7., 7.), (7., 11.)],
            &[(9., 7.), (9., 11.)],
        ] {
            for pair in path.windows(2) {
                c.line(point(pair[0]), point(pair[1]), color);
            }
        }
        self.hit(
            id,
            r,
            enabled,
            if i == 0 && !self.model.selected_pack_installed {
                "Эта сборка ещё не скачана"
            } else if i == 1 && self.selected[1].is_empty() {
                "Мир не выбран"
            } else if self.model.running {
                "Сначала закройте игру."
            } else if i == 1 {
                "Удалить выбранный мир с компьютера"
            } else {
                "Удалить сборку с компьютера"
            },
        );
    }
    fn field(&mut self, c: &Canvas, id: Key, r: Rect, enabled: bool) {
        let focused = self.focus == id;
        let editing = focused && self.editing_text();
        let centered = id == Key::Memory;
        let multi = id == Key::Draft;
        let value = match id {
            Key::Name => &self.name,
            Key::Memory => &self.memory,
            _ => &self.draft,
        };
        let hint = if multi {
            "Что случилось (необязательно)"
        } else {
            "Придумайте никнейм"
        };
        let placeholder = value.is_empty() && !focused && !centered;
        let text = if placeholder { hint } else { value };
        self.surface(c, &id, r, enabled, false);
        let mut inner = r.inset(if centered { 4. } else { 15. }, if multi { 9. } else { 0. });
        let (width, mut height) = c.metrics(text, Body, if multi { inner.w } else { 65536. });
        if multi && height > inner.h {
            inner.w -= 16.;
            height = c.metrics(text, Body, inner.w).1;
        }
        c.push(inner);
        let mut layout = inner;
        if !multi && !centered && width > inner.w {
            let excess = width - inner.w;
            let duration = (excess / 24.).max(1.5);
            let phase = self.time % (1.8 + duration * 2.);
            self.marquee = !self.editing;
            let offset = if self.motion && !self.editing {
                ((phase - 0.9).min(1.8 + 2. * duration - phase) / duration).clamp(0., 1.) * excess
            } else {
                0.
            };
            layout.x -= offset;
            layout.w += excess + 1.;
        }
        let fg = if placeholder {
            MUTED
        } else if enabled {
            TEXT
        } else {
            DISABLED
        };
        let align = if multi {
            Wrap
        } else if centered {
            Center
        } else {
            Left
        };
        let mut field = Textbox::new(c, layout, value, align).ok();
        if multi && let Some(field) = &mut field {
            let scroll = &mut self.scroll[6];
            let max = (height - inner.h).max(0.);
            let focus = editing && std::mem::take(&mut self.editor.bring_into_view);
            let y = field.scroll(
                inner,
                focus.then_some(self.editor.caret),
                scroll.shown(),
                max,
            );
            if focus {
                scroll.offset = y;
                scroll.target = y;
            }
            layout.y -= y;
            layout.h += y.max(0.);
        }
        if editing && let Some(field) = &mut field {
            field.paint(
                c,
                inner,
                self.editor.range(),
                self.editor.caret,
                ((self.time * 2.) as usize).is_multiple_of(2),
                fg,
            );
        } else {
            c.text(layout, text, Body, fg, align);
        }
        self.editor.fields[Editor::index(&id)] = field;
        c.pop();
        let tip = if centered {
            self.model.memory_hint.clone()
        } else {
            String::new()
        };
        self.hit(id, r, enabled, &tip);
        if multi {
            self.track(
                c,
                6,
                inner,
                height,
                rect(r.right() - 20., inner.y, 16., inner.h),
            );
        }
    }
    fn track(&mut self, c: &Canvas, index: usize, clip: Rect, content: f32, bar: Rect) {
        let s = &mut self.scroll[index];
        s.max = (content - clip.h).max(0.);
        self.repositioned |= s.offset > s.max;
        s.offset = s.offset.min(s.max);
        s.target = s.target.min(s.max);
        s.clip = clip;
        s.track = bar;
        if s.max <= 0. {
            return;
        }
        let key = Key::Bar(index);
        let thickness = if self.hover == key || self.press == key {
            6.
        } else {
            2.
        };
        let h = (bar.h * clip.h / content).max(16.).min(bar.h);
        let y = bar.y + (bar.h - h) * s.offset / s.max;
        s.thumb = rect(bar.x + (bar.w - thickness) / 2., y, thickness, h);
        c.fill(
            s.thumb,
            thickness / 2.,
            if thickness == 6. { MUTED } else { 0x8bffffff },
        );
        self.hit(key, bar, true, "");
    }
    pub fn draw(&mut self, c: &Canvas, w: f32, h: f32) {
        self.draw_state(c, w, h, ControlState::current(self));
    }
    pub(super) fn draw_state(&mut self, c: &Canvas, w: f32, h: f32, state: ControlState) {
        self.hit.clear();
        self.catalog_layout.clear();
        self.marquee = false;
        let screen = rect(0., 0., w, h);
        self.clip = screen;
        c.begin(screen);
        if self.catalog {
            self.library(c, w, h);
        } else {
            self.launcher(c, w, h, state);
        }
        if self.popup.is_none()
            && self.time >= self.tip_time
            && self.press == Key::None
            && let Some(hit) = self
                .hit
                .iter()
                .find(|h| h.id == self.hover && !h.tip.is_empty())
        {
            let (tw, th) = c.metrics(&hit.tip, Caption, 360.);
            let r = rect(
                self.cursor.0.min(w - tw - 30.),
                (self.cursor.1 + 20.).min(h - th - 16.),
                tw + 26.,
                th + 10.,
            );
            c.fill(r, 8., POPUP);
            c.outline(r, 8., BORDER);
            c.text(r.inset(12., 4.), &hit.tip, Caption, TEXT, Wrap);
        }
    }
    fn section(
        &mut self,
        c: &Canvas,
        id: Key,
        panel: Rect,
        head: Rect,
        title: &str,
        rotation: f32,
    ) {
        c.fill(panel, 8., SURFACE);
        c.outline(panel, 8., BORDER);
        if self.hover == id || self.focus == id {
            c.fill(
                head,
                8.,
                if self.press == id {
                    0x18000000
                } else {
                    0x0cffffff
                },
            );
        }
        c.text(head.inset(16., 0.), title, Button, TEXT, Left);
        if id == Key::Network(NetworkKey::Open) && !self.network.visible() {
            let route = self.route_name();
            let width = c.metrics(route, Body, 4096.).0.ceil().min(head.w - 180.);
            c.text(
                rect(head.right() - 40. - width, head.y, width, head.h),
                route,
                Body,
                MUTED,
                Left,
            );
        }
        if let Key::Section(i) = id
            && let Some(stats) = self.model.file_stats.get(i)
            && !stats.route.is_empty()
        {
            let start = head.x + 24. + c.metrics(title, Button, 4096.).0.ceil();
            let space = head.right() - 40. - start;
            let suffix = if stats.speed.is_empty() {
                String::new()
            } else {
                format!(" · {}", stats.speed)
            };
            let prefix = if stats.finished {
                "✓ "
            } else if stats.sending {
                "↑ "
            } else {
                "↓ "
            };
            let mut text = format!("{prefix}{}{suffix}", stats.route);
            if c.metrics(&text, Caption, 4096.).0 > space {
                let ends = stats
                    .route
                    .char_indices()
                    .take(40)
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>();
                let shorten = |i: usize| format!("{prefix}{}…{suffix}", &stats.route[..i]);
                let count =
                    ends.partition_point(|&i| c.metrics(&shorten(i), Caption, 4096.).0 <= space);
                text = shorten(ends[count.saturating_sub(1)]);
            }
            let width = c.metrics(&text, Caption, 4096.).0.ceil().min(space);
            c.text(
                rect(head.right() - 40. - width, head.y, width, head.h),
                &text,
                Caption,
                TEXT,
                Left,
            );
        }
        self.chevron(
            c,
            rect(head.right() - 38., head.y, 34., head.h),
            rotation,
            TEXT,
        );
        let tip = if let Key::Section(i) = id
            && let Some(stats) = self.model.file_stats.get(i)
            && !stats.route.is_empty()
        {
            format!(
                "{} · {} · {}",
                if stats.sending {
                    "Отправка"
                } else {
                    "Приём"
                },
                stats.route,
                stats.speed
            )
        } else {
            String::new()
        };
        self.hit(id, head, true, &tip);
    }
    fn launcher(&mut self, c: &Canvas, w: f32, h: f32, state: ControlState) {
        let main = ((w - 72.) * 2. / 3. * c.scale).round() / c.scale;
        let left = ((main - 8.) * 0.6 * c.scale).round() / c.scale;
        let right = main - left - 8.;
        let rx = 32. + left;
        let side = rect(48. + main, 24., w - main - 72., h - 76.);
        let enabled = self.play_enabled();
        let running = self.model.running;
        let preparing = self.model.preparing;
        let editable = !running && !self.model.busy;
        let can_select = editable && !preparing;
        let play = rect(24., 24., left, 44.);
        let status = Progress {
            caption: self.play_caption().into(),
            ..self.model.play
        };
        self.surface(c, &Key::Play, play, enabled || preparing, true);
        self.progress(c, play, &status, "Играть", enabled || preparing, true);
        let play_hint = self.model.play_hint.clone();
        self.hit(
            Key::Play,
            play,
            enabled && !preparing,
            if self.editing && !self.name.is_empty() {
                "Сначала сохраните никнейм"
            } else {
                &play_hint
            },
        );
        self.button(
            c,
            Key::Library,
            rect(rx, 24., right, 44.),
            "Библиотека",
            true,
        );
        let body = rect(24., 84., main, h - 188.);
        let label_width = if w < 960. { 56. } else { 72. };
        self.clip = body;
        c.push(body);
        let gap = 1.;
        let spacing = 8. + gap;
        // Keep the four collapsed rows visible at minimum height.
        let reserved = 148. + 3. * spacing + 2.;
        let margin = if body.h >= reserved + 16. + 4. * 36. {
            16.
        } else {
            8.
        };
        let header = (((body.h - reserved - margin) / 16.).floor() * 4.).clamp(36., 44.);
        if self.network.visible() {
            self.network.extent =
                self.network_height(c, main - 32.) + 24. + c.scale.round() / c.scale;
            // Like an accepted pack, an invitation or a page requested by the
            // user is brought into view once. Opening the header stays anchored.
            if self.network.reveal_page && self.reveal[4].value >= 1. {
                let head_at = 149. + margin;
                let delta = head_at + header + self.network.extent - body.h;
                let min = delta.clamp(0., head_at);
                let max = (delta + 3. * (header + spacing) + gap).clamp(min, head_at);
                let scroll = &mut self.scroll[0];
                if scroll.offset < min || scroll.offset > max {
                    // Prefer landing on a whole settings row when a short
                    // viewport needs to scroll to show the requested page.
                    scroll.offset = [0., 53., 105., head_at]
                        .into_iter()
                        .filter(|v| (min..=max).contains(v))
                        .min_by(|x, y| {
                            (x - scroll.offset)
                                .abs()
                                .total_cmp(&(y - scroll.offset).abs())
                        })
                        .unwrap_or(min);
                }
                scroll.cancel_motion();
                self.network.reveal_page = false;
            }
        }
        let y = body.y - self.scroll[0].shown();
        c.text(
            rect(24., y + 12., label_width, 20.),
            "Имя",
            Body,
            MUTED,
            Left,
        );
        self.field(
            c,
            Key::Name,
            rect(24. + label_width, y, left - label_width, 44.),
            editable,
        );
        self.button(
            c,
            Key::Save,
            rect(rx, y, right, 44.),
            if state.editing_name {
                "Сохранить никнейм"
            } else {
                "Поменять никнейм"
            },
            editable,
        );
        // Preserve the collapsed layout throughout section animations.
        let y = y + gap;
        c.text(
            rect(24., y + 64., label_width, 20.),
            "Сборка",
            Body,
            MUTED,
            Left,
        );
        self.combo(
            c,
            0,
            rect(24. + label_width, y + 52., left - label_width, 44.),
            can_select,
        );
        self.trash(
            c,
            0,
            rect(rx, y + 52., 32., 44.),
            self.model.can_remove_pack,
        );
        let suggestion = rect(rx + 32., y + 52., right - 32., 44.);
        let text = self
            .model
            .recommended_gb
            .map(|v| format!("Рекомендуется от {v} ГБ"))
            .unwrap_or_else(|| format!("от {}", self.dots()));
        let ready = state.recommendation_enabled;
        c.text(
            suggestion.inset(0., 12.),
            &text,
            Body,
            if !ready {
                DISABLED
            } else if self.hover == Key::Suggest {
                TEXT
            } else {
                MUTED
            },
            Left,
        );
        self.hit(
            Key::Suggest,
            suggestion,
            ready,
            "Нажмите, чтобы установить это значение для всех сборок.",
        );
        let skin = ((left - 8.) * 3. / 7. * c.scale).round() / c.scale;
        self.button(
            c,
            Key::Skin,
            rect(24., y + 104., skin, 44.),
            "Выбрать скин",
            !running,
        );
        self.button(
            c,
            Key::Preset,
            rect(32. + skin, y + 104., left - skin - 8., 44.),
            "Пресет управления",
            self.model.can_preset,
        );
        let mem = rect(24. + main - 89., y + 104., 64., 44.);
        let label = rect(rx, y + 104., mem.x - rx - 8., 44.);
        if c.metrics("Выделить RAM", Body, 4096.).0 > label.w {
            c.text(
                rect(rx, y + 105., label.w, 42.),
                "Выделить\nRAM",
                Paragraph,
                MUTED,
                Wrap,
            );
        } else {
            c.text(label, "Выделить RAM", Body, MUTED, Left);
        }
        self.field(c, Key::Memory, mem, editable);
        c.text(
            rect(mem.right() + 8., mem.y + 12., 20., 20.),
            "ГБ",
            Body,
            MUTED,
            Left,
        );
        let mut top = y + 148. + margin;
        let border = c.scale.round() / c.scale;
        let head = rect(24., top, main, header);
        let amount = self.reveal[4].value;
        let network = rect(head.x, head.y, main, header + amount * self.network.extent);
        self.section(
            c,
            Key::Network(NetworkKey::Open),
            network,
            head,
            self.network_title(),
            self.chevrons[12].value,
        );
        if amount > 0. && self.network.visible() {
            c.push(network);
            self.clip = body.clipped(network);
            c.fade(self.clip, self.section_fade[4].value, || {
                self.draw_network(
                    c,
                    rect(
                        40.,
                        head.bottom() + 8. + border,
                        main - 32.,
                        self.network.extent - 24. - border,
                    ),
                );
            });
            c.pop();
            self.clip = body;
        }
        top += network.h + spacing;
        for (i, title) in ["Передача мира", "Передача сборки", "Передача логов"]
            .iter()
            .enumerate()
        {
            let amount = self.reveal[i].value;
            let height = header + amount * (if i == 2 { 188. } else { 148. } + border);
            let panel = rect(24., top, main, height);
            let head = rect(24., top, main, header);
            self.section(
                c,
                Key::Section(i),
                panel,
                head,
                title,
                self.chevrons[i].value,
            );
            if i == 1 && self.reveal_incoming_pack && amount >= 1. {
                let progress_y = head.bottom() + 8. + border + 88.;
                let scroll = &mut self.scroll[0];
                let delta = if progress_y < body.y {
                    progress_y - body.y
                } else {
                    (progress_y + 36. - body.bottom()).max(0.)
                };
                scroll.offset = (scroll.shown() + delta).max(0.);
                scroll.cancel_motion();
                self.repositioned = true;
                self.reveal_incoming_pack = false;
            }
            if amount > 0. {
                c.push(panel);
                self.clip = body.clipped(panel);
                c.fade(self.clip, self.section_fade[i].value, || {
                    self.transfer(
                        c,
                        i,
                        rect(
                            40.,
                            head.bottom() + 8. + border,
                            main - 32.,
                            height - header - 24. - border,
                        ),
                        state,
                    )
                });
                c.pop();
                self.clip = body;
            }
            top += height + spacing;
        }
        c.pop();
        self.clip = rect(0., 0., w, h);
        self.track(
            c,
            0,
            body,
            top - y - 8.,
            rect(body.right() + 4., 24., 16., body.h + 60.),
        );
        self.history(c, side);
        let progress = rect(24., h - 88., main - 104., 36.);
        self.progress(
            c,
            progress,
            &self.model.update,
            "Проверка обновлений",
            true,
            false,
        );
        self.button(
            c,
            Key::Update,
            rect(progress.right() + 8., progress.y, 96., 36.),
            "Обновить",
            self.model.can_update,
        );
        let motto = "Лучше TLauncher";
        c.text(rect(24., h - 44., main, 20.), motto, Body, TEXT, Left);
        if !self.model.maintenance.is_empty() {
            let label = "(Уборка";
            let x = 28. + c.metrics(motto, Body, main).0.ceil();
            let dots = x + c.metrics(label, Body, main).0.ceil();
            let progress = dots + c.metrics("...", Body, main).0.ceil() + 8.;
            c.text(rect(x, h - 44., dots - x, 20.), label, Body, TEXT, Left);
            c.text(
                rect(dots, h - 44., progress - dots, 20.),
                self.dots(),
                Body,
                TEXT,
                Left,
            );
            c.text(
                rect(progress, h - 44., main - progress, 20.),
                &format!("{})", self.model.maintenance),
                Body,
                TEXT,
                Left,
            );
        }
        let steam = self.model.steam_status();
        let steam_rect = rect(side.x, h - 44., side.w, 20.);
        c.text(steam_rect, &steam, Body, TEXT, Left);
        self.hit(
            Key::Steam,
            steam_rect,
            false,
            &self.model.steam_hint.clone(),
        );
    }
    fn transfer(&mut self, c: &Canvas, i: usize, r: Rect, state: ControlState) {
        let wid = r.w - 72.;
        let x = r.x + 72.;
        let y = r.y;
        if i == 2 {
            c.text(rect(r.x, y - 1.5, 72., 36.), "Кому", Body, MUTED, Left);
            self.combo(c, 5, rect(x, y, wid - 104., 36.), true);
            self.button(
                c,
                self.send_key(i),
                rect(r.right() - 96., y, 96., 36.),
                "Отправить",
                self.can_send(i),
            );
            c.text(rect(r.x, y + 51., 72., 22.), "Описание", Body, MUTED, Left);
            let stats = &self.model.file_stats[2];
            let bar = (!stats.route.is_empty() && !stats.finished).then(|| Progress {
                caption: if stats.fraction < 0. {
                    "Выбор сети…".into()
                } else {
                    format!(
                        "{} · {}%",
                        if stats.sending {
                            "Отправка логов"
                        } else {
                            "Получение логов"
                        },
                        (stats.fraction * 100.).floor() as u32
                    )
                },
                fraction: Some(stats.fraction),
                dots: false,
            });
            self.field(
                c,
                Key::Draft,
                rect(x, y + 44., wid, if bar.is_some() { 76. } else { 120. }),
                true,
            );
            if let Some(p) = bar {
                self.progress(c, rect(r.x, y + 128., r.w, 36.), &p, "", true, false)
            }
            return;
        }
        let world = i == 0;
        let mut progress = if world {
            self.model.world_transfer.clone()
        } else {
            self.model.pack_transfer.clone()
        };
        let file = &self.model.file_stats[i];
        if !file.route.is_empty() && !file.finished && file.fraction < 1. {
            progress.fraction = Some(file.fraction);
            if file.fraction < 0. {
                progress.caption = "Выбор сети…".into();
            } else if !world {
                progress.caption = format!(
                    "Передача сборки · {}%",
                    (file.fraction * 100.).floor() as u32
                );
            }
        }
        let active = progress.fraction.is_some();
        c.text(
            rect(r.x, y - 1.5, 72., 36.),
            if world { "Мир" } else { "Сборка" },
            Body,
            MUTED,
            Left,
        );
        self.combo(
            c,
            i * 2 + 1,
            rect(x, y, wid - 40., 36.),
            !active && !self.model.busy,
        );
        self.trash(
            c,
            i + 1,
            rect(r.right() - 32., y + 2., 32., 32.),
            !self.selected[i * 2 + 1].is_empty() && self.model.can_change_library,
        );
        c.text(rect(r.x, y + 42.5, 72., 36.), "Игрок", Body, MUTED, Left);
        self.combo(
            c,
            i * 2 + 2,
            rect(x, y + 44., wid, 36.),
            !active && !self.model.busy,
        );
        self.progress(
            c,
            rect(r.x, y + 88., r.w - 104., 36.),
            &progress,
            if world {
                "В ожидании мира"
            } else {
                "В ожидании сборки"
            },
            state.progress_enabled[i],
            false,
        );
        self.button(
            c,
            self.send_key(i),
            rect(r.right() - 96., y + 88., 96., 36.),
            "Передать",
            state.send_enabled[i],
        );
    }
    fn history(&mut self, c: &Canvas, r: Rect) {
        c.framed(r, SURFACE, BORDER);
        let inner = r.inset(17., 17.);
        let title = "Что нового";
        c.text(
            rect(inner.x, inner.y, inner.w, 32.),
            title,
            Heading,
            TEXT,
            Left,
        );
        let x = inner.x + c.metrics(title, Heading, 4096.).0.ceil() + 8.;
        c.text(
            rect(x, inner.y + 6., inner.right() - x, 20.),
            &format!("(Вы на {})", self.model.release),
            Body,
            MUTED,
            Left,
        );
        let clip = rect(inner.x, inner.y + 48., inner.w - 32., inner.h - 48.);
        c.push(clip);
        if self.history_width != clip.w {
            self.history_rows.clear();
            self.history_width = clip.w;
        }
        let mut extent = self.history_rows.last().map_or(0., |(y, h)| y + 36. + h);
        // MainWindow.ApplyChangelog restores every previously shown page
        // before ScrollViewer can clamp an existing offset to the first page.
        let shown = self.history_rows.len();
        let count = if shown == 0 {
            self.history_shown.max(50).next_multiple_of(50)
        } else if extent - self.scroll[1].offset - clip.h <= clip.h * 0.5 {
            50
        } else {
            0
        };
        for (_, text) in self.model.changelog.iter().skip(shown).take(count) {
            let h = c.metrics(text, Caption, clip.w).1;
            self.history_rows.push((extent, h));
            extent += 36. + h;
        }
        self.history_shown = self.history_rows.len();
        let max = (extent - clip.h).max(0.);
        if self.scroll[1].offset > max {
            self.scroll[1].offset = max;
            self.scroll[1].cancel_motion();
        }
        let start = clip.y - self.scroll[1].shown();
        let first = self
            .history_rows
            .partition_point(|(y, h)| start + y + 24. + h < clip.y);
        for (&(y, h), (title, text)) in self
            .history_rows
            .iter()
            .zip(self.model.changelog.iter())
            .skip(first)
        {
            let top = y + start;
            if top > clip.bottom() {
                break;
            }
            c.text(rect(clip.x, top, clip.w, 20.), title, Button, TEXT, Left);
            c.text(
                rect(clip.x, top + 24.5, clip.w, h),
                text,
                Caption,
                MUTED,
                Wrap,
            );
        }
        if self.model.changelog.is_empty() {
            c.text(clip, "История изменений недоступна", Paragraph, MUTED, Wrap);
        }
        c.pop();
        self.track(
            c,
            1,
            rect(r.x, clip.y, r.w, clip.h),
            extent,
            rect(inner.right() - 16., clip.y, 16., clip.h),
        );
    }
    pub fn dropdown_anchor(&mut self) -> Option<(Rect, f32)> {
        let i = self.popup?;
        let Some(owner) = self
            .hit
            .iter()
            .find(|hit| hit.enabled && hit.id == Key::Combo(i))
            .map(|v| v.area)
        else {
            self.popup = None;
            return None;
        };
        let total = self.items(i).len() as f32 * 36.;
        Some((owner, (total + 10.).min(280.)))
    }
    pub fn dropdown(&mut self, c: &Canvas, origin: Rect) {
        let i = self.popup.expect("popup anchor");
        let total = self.items(i).len() as f32 * 36.;
        let r = rect(0., 0., origin.w, origin.h);
        c.begin(r);
        c.fill(r, 8., POPUP);
        c.outline(r, 8., BORDER);
        let clip = r.inset(5., 5.);
        c.push(clip);
        self.clip = clip;
        self.hit.clear();
        let scroll = &mut self.scroll[4];
        scroll.max = (total - clip.h).max(0.);
        scroll.offset = scroll.offset.min(scroll.max);
        scroll.target = scroll.target.min(scroll.max);
        let selected = self.selected_index(i);
        for j in 0..self.items(i).len() {
            let row = rect(
                clip.x,
                clip.y + j as f32 * 36. - self.scroll[4].shown(),
                clip.w - if total > clip.h { 16. } else { 0. },
                36.,
            );
            if row.y >= clip.bottom() || row.bottom() <= clip.y {
                continue;
            }
            let id = Key::Choice(i, self.items(i)[j].id.clone());
            if self.hover == id || selected == Some(j) {
                c.fill(row, 8., HOVER);
            }
            if selected == Some(j) {
                c.fill(rect(row.x, row.y + 10., 3., 16.), 1.5, self.accent);
            }
            let label = self.items(i)[j].label.clone();
            c.text(row.inset(12., 0.), &label, Body, TEXT, Left);
            self.hit(id, row, true, &label);
        }
        c.pop();
        self.clip = r;
        self.track(
            c,
            4,
            clip,
            total,
            rect(clip.right() - 16., clip.y, 16., clip.h),
        );
        // Captured mouse messages use parent-client coordinates, even for
        // the portion of the owned popup extending past the bottom edge.
        let shift = |r: &mut Rect| {
            r.x += origin.x;
            r.y += origin.y;
        };
        for hit in &mut self.hit {
            shift(&mut hit.area);
        }
        let scroll = &mut self.scroll[4];
        shift(&mut scroll.clip);
        shift(&mut scroll.thumb);
        shift(&mut scroll.track);
    }
}
