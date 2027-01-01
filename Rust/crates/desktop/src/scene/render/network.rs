use super::*;
use crate::scene::network::Page;
use NetworkKey::*;

impl Ui {
    pub(super) fn network_height(&self, c: &Canvas, width: f32) -> f32 {
        let lines = |s: &str| c.metrics(s, Caption, width).1.ceil();
        match self.network.page {
            Page::Closed => 0.,
            Page::Settings => 132. + lines(self.network_help()) + 4. + lines(self.network_status()),
            Page::Setup => lines(self.network_help()) + 176. + self.setup_feedback_height(),
            Page::Confirm(_) => lines(self.network_help()) + 52.,
            Page::Diagnostics => 204. + lines(self.probe_message()).max(48.),
            Page::Guides => 260.,
            Page::Share => 164. + lines(&self.model.network.share_status).max(48.),
            Page::ReviewShare | Page::ReviewProbe => 132. + lines(self.network_help()),
            Page::Invite(_) => 164. + lines(self.network_help()),
        }
    }
    fn setup_feedback_height(&self) -> f32 {
        if self.network.name.is_empty() && self.network.feedback.is_empty() {
            0.
        } else {
            40.
        }
    }

    fn network_control(&mut self, c: &Canvas, key: NetworkKey, r: Rect, enabled: bool) {
        self.button(c, Key::Network(key), r, &self.network_caption(key), enabled);
    }

    fn draw_network_rows(&mut self, c: &Canvas, viewport: Rect) {
        let previous = self.clip;
        self.clip = previous.clipped(viewport);
        c.push(viewport);
        let mut height = 0.;
        for row in self.network_rows() {
            let width = viewport.w - 40.;
            let h = c.metrics(row, Paragraph, width).1.ceil();
            let tile = rect(
                viewport.x,
                viewport.y + height - self.scroll[NETWORK_SCROLL].shown(),
                viewport.w - 16.,
                h + 16.,
            );
            if tile.bottom() > viewport.y && tile.y < viewport.bottom() {
                c.framed(tile, SURFACE, BORDER);
                c.text(tile.inset(12., 8.), row, Paragraph, TEXT, Wrap);
            }
            height += h + 24.;
        }
        c.pop();
        self.clip = previous;
        self.track(
            c,
            NETWORK_SCROLL,
            viewport,
            (height - 8.).max(0.),
            rect(viewport.right() - 16., viewport.y, 16., viewport.h),
        );
    }

    pub(super) fn draw_network(&mut self, c: &Canvas, body: Rect) {
        let page = self.network.page;
        let row = |y, h| rect(body.x, body.y + y, body.w, h);
        let half = |y, right| {
            let width = (body.w - 8.) * 0.5;
            rect(
                body.x + if right { width + 8. } else { 0. },
                body.y + y,
                width,
                36.,
            )
        };
        let text = |y, h, s, color| c.text(row(y, h), s, Caption, color, Wrap);
        let back = body.h - 36.;
        let ready = !self.model.network.busy;
        match page {
            Page::Closed => {}
            Page::Settings => {
                c.text(rect(body.x, body.y, 72., 36.), "Сеть", Body, MUTED, Left);
                self.combo(
                    c,
                    ROUTE,
                    rect(body.x + 72., body.y, body.w - 176., 36.),
                    self.route_enabled(),
                );
                self.network_control(
                    c,
                    Refresh,
                    rect(body.right() - 96., body.y, 96., 36.),
                    ready,
                );
                for (key, checked, label, tip) in [
                    (
                        ToggleSteam,
                        self.model.network.allow_steam,
                        "Вход через Steam",
                        "Игроки с разными способами подключения смогут войти в один мир.",
                    ),
                    (
                        AutoFiles,
                        self.model.network.auto_files,
                        "Автовыбор для файлов",
                        "Для миров, сборок и логов. Если прямой канал недоступен, используется Steam.",
                    ),
                ] {
                    if key == ToggleSteam && self.model.network.selected.is_empty() {
                        continue;
                    }
                    let r = if self.model.network.selected.is_empty() {
                        row(44., 36.)
                    } else {
                        half(44., key == AutoFiles)
                    };
                    let id = Key::Network(key);
                    let enabled = key == AutoFiles || self.route_enabled();
                    let fg = if enabled { TEXT } else { DISABLED };
                    let mark = rect(r.x, r.y + 8., 20., 20.);
                    self.surface(c, &id, mark, enabled, false);
                    if checked {
                        c.line((r.x + 5., r.y + 18.), (r.x + 9., r.y + 22.), fg);
                        c.line((r.x + 9., r.y + 22.), (r.x + 16., r.y + 14.), fg);
                    }
                    c.text(rect(r.x + 28., r.y, r.w - 28., r.h), label, Body, fg, Left);
                    self.hit(id, r, enabled, tip);
                }
                let third = (body.w - 16.) / 3.;
                for (i, key) in [Check, Diagnostics, Setup].into_iter().enumerate() {
                    self.network_control(
                        c,
                        key,
                        rect(body.x + i as f32 * (third + 8.), body.y + 88., third, 36.),
                        key != Check || ready,
                    );
                }
                let info = c.metrics(self.network_help(), Caption, body.w).1.ceil();
                text(132., info, self.network_help(), MUTED);
                text(
                    136. + info,
                    body.h - 136. - info,
                    self.network_status(),
                    TEXT,
                );
            }
            Page::Setup => {
                let y = body.h - 168. - self.setup_feedback_height();
                text(0., y - 8., self.network_help(), MUTED);
                self.network_control(
                    c,
                    Installer(Vpn::Radmin),
                    half(y, false),
                    self.route_enabled(),
                );
                self.network_control(
                    c,
                    Installer(Vpn::Hamachi),
                    half(y, true),
                    self.route_enabled(),
                );
                let created = !self.network.name.is_empty();
                self.network_control(
                    c,
                    Generate,
                    half(y + 44., false),
                    !self.model.network.share_busy,
                );
                self.network_control(c, Share, half(y + 44., true), created);
                if created {
                    c.text(
                        rect(body.x, body.y + y + 88., 132., 32.),
                        &self.network.name,
                        Button,
                        TEXT,
                        Left,
                    );
                }
                c.text(
                    rect(body.x + 140., body.y + y + 88., body.w - 140., 32.),
                    self.network.feedback,
                    Caption,
                    MUTED,
                    Wrap,
                );
                self.network_control(c, CopyName, half(back - 44., false), created);
                self.network_control(c, CopyPassword, half(back - 44., true), created);
                self.network_control(c, Guides, half(back, false), true);
                self.network_control(c, Back, half(back, true), true);
            }
            Page::Confirm(vpn) => {
                text(0., back - 16., self.network_help(), TEXT);
                self.network_control(c, Back, half(back, false), true);
                self.network_control(c, Confirm(vpn), half(back, true), self.route_enabled());
            }
            Page::Diagnostics => {
                text(0., 32., self.network_help(), MUTED);
                self.draw_network_rows(c, row(40., 112.));
                self.combo(
                    c,
                    FRIEND,
                    rect(body.x, body.y + 160., body.w - 224., 36.),
                    self.local_route_available() && !self.model.network.probe_busy,
                );
                self.network_control(
                    c,
                    Review,
                    rect(body.right() - 216., body.y + 160., 112., 36.),
                    self.can_request(),
                );
                self.network_control(
                    c,
                    Back,
                    rect(body.right() - 96., body.y + 160., 96., 36.),
                    true,
                );
                text(204., body.h - 204., self.probe_message(), MUTED);
            }
            Page::Guides => {
                text(0., 32., self.network_help(), MUTED);
                self.draw_network_rows(c, row(40., 176.));
                self.network_control(c, Back, row(back, 36.), true);
            }
            Page::Share => {
                text(0., 40., self.network_help(), MUTED);
                c.text(row(48., 20.), &self.network.name, Button, TEXT, Left);
                self.combo(c, FRIEND, row(76., 36.), !self.model.network.share_busy);
                text(120., body.h - 164., &self.model.network.share_status, TEXT);
                self.network_control(c, Review, half(back, false), self.can_request());
                self.network_control(c, Back, half(back, true), true);
            }
            Page::ReviewShare | Page::ReviewProbe => {
                if let Some(friend) = self.selected_friend() {
                    c.text(row(0., 20.), &friend.label, Button, TEXT, Left);
                    c.text(
                        row(24., 20.),
                        &format!("Steam ID {}", friend.id),
                        Body,
                        TEXT,
                        Left,
                    );
                }
                if page == Page::ReviewShare {
                    c.text(
                        row(48., 20.),
                        &format!("Сеть {}", self.network.name),
                        Button,
                        TEXT,
                        Left,
                    );
                } else {
                    c.text(row(48., 20.), self.route_name(), Button, TEXT, Left);
                }
                text(76., back - 88., self.network_help(), TEXT);
                self.network_control(c, Back, half(back, false), true);
                self.network_control(c, Send, half(back, true), self.can_request());
            }
            Page::Invite(_) => {
                if let Some(invite) = &self.model.network.received {
                    c.text(
                        row(0., 20.),
                        &format!("Отправитель {}", invite.sender),
                        Button,
                        TEXT,
                        Left,
                    );
                    c.text(
                        row(24., 20.),
                        &format!("Сеть {}", invite.name),
                        Body,
                        TEXT,
                        Left,
                    );
                }
                text(52., body.h - 164., self.network_help(), MUTED);
                self.network_control(c, CopyName, half(back - 68., false), true);
                self.network_control(c, CopyPassword, half(back - 68., true), true);
                c.text(
                    row(back - 28., 20.),
                    self.network.feedback,
                    Caption,
                    TEXT,
                    Center,
                );
                self.network_control(c, Back, row(back, 36.), true);
            }
        }
    }
}
