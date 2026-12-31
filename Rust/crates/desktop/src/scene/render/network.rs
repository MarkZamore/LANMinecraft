use super::*;
use crate::scene::network::Page;
use NetworkKey::*;

impl Ui {
    pub(super) fn network_button(&mut self, c: &Canvas, r: Rect) {
        let id = Key::Network(Open);
        self.surface(c, &id, r, true, false);
        c.text(r.inset(16., 0.), "Сетевая игра", Button, TEXT, Left);
        let name = self.route_name();
        let width = c.metrics(name, Body, 4096.).0.ceil().min(r.w - 180.);
        c.text(
            rect(r.right() - 40. - width, r.y, width, r.h),
            name,
            Body,
            MUTED,
            Left,
        );
        self.chevron(c, rect(r.right() - 38., r.y, 34., r.h), 0., TEXT);
        self.hit(id, r, true, "Выберите Steam, локальную сеть или VPN");
    }

    fn network_control(&mut self, c: &Canvas, key: NetworkKey, r: Rect, enabled: bool) {
        self.button(c, Key::Network(key), r, &self.network_caption(key), enabled);
    }

    pub(super) fn draw_network(&mut self, c: &Canvas, screen: Rect) {
        self.hit.clear();
        let page = self.network.page;
        let height = if matches!(page, Page::Confirm(_)) {
            228.
        } else {
            456.
        };
        let panel = rect(
            ((screen.w - 600.) / 2.).round(),
            ((screen.h - height) / 2.).round(),
            600.,
            height,
        );
        c.fill(screen, 0., 0x99000000);
        c.framed(panel, POPUP, BORDER);
        let body = panel.inset(24., 24.);
        let row = |y, height| rect(body.x, body.y + y, body.w, height);
        let half = |y, right| {
            rect(
                body.x + if right { 280. } else { 0. },
                body.y + y,
                272.,
                36.,
            )
        };
        let text = |y, h, s, color| c.text(row(y, h), s, Paragraph, color, Wrap);
        let ready = !self.model.network.busy;
        c.text(row(0., 28.), self.network_title(), Heading, TEXT, Left);
        match page {
            Page::Closed => {}
            Page::Settings => {
                text(40., 40., self.network_help(), MUTED);
                self.combo(c, ROUTE, row(88., 44.), self.route_enabled());
                if self.model.network.selected.is_empty() {
                    text(
                        148.,
                        40.,
                        "Чтобы играть через VPN, подключитесь к одной сети с друзьями и выберите её в списке.",
                        MUTED,
                    );
                } else {
                    let r = row(140., 36.);
                    let id = Key::Network(ToggleSteam);
                    let enabled = self.route_enabled();
                    let fg = if enabled { TEXT } else { DISABLED };
                    let mark = rect(r.x, r.y + 8., 20., 20.);
                    self.surface(c, &id, mark, enabled, false);
                    if self.model.network.allow_steam {
                        c.line((r.x + 5., r.y + 18.), (r.x + 9., r.y + 22.), fg);
                        c.line((r.x + 9., r.y + 22.), (r.x + 16., r.y + 14.), fg);
                    }
                    c.text(
                        rect(r.x + 28., r.y, r.w - 28., r.h),
                        "Разрешить друзьям вход в мой мир через Steam",
                        Body,
                        fg,
                        Left,
                    );
                    self.hit(
                        id,
                        r,
                        enabled,
                        "Игроки с разными способами подключения смогут войти в один мир.",
                    );
                }
                text(196., 80., self.network_status(), TEXT);
                self.network_control(c, Refresh, half(284., false), ready);
                self.network_control(c, Check, half(284., true), ready);
                self.network_control(c, Setup, row(328., 36.), true);
                self.network_control(c, Back, row(372., 36.), true);
            }
            Page::Setup => {
                text(40., 120., self.network_help(), MUTED);
                self.network_control(
                    c,
                    Installer(Vpn::Radmin),
                    half(168., false),
                    self.route_enabled(),
                );
                self.network_control(
                    c,
                    Installer(Vpn::Hamachi),
                    half(168., true),
                    self.route_enabled(),
                );
                self.network_control(c, Generate, row(220., 36.), true);
                let created = !self.network.name.is_empty();
                if created {
                    c.text(row(264., 20.), &self.network.name, Button, TEXT, Center);
                }
                self.network_control(c, CopyName, half(292., false), created);
                self.network_control(c, CopyPassword, half(292., true), created);
                c.text(
                    row(336., 28.),
                    self.network.feedback,
                    Caption,
                    MUTED,
                    Center,
                );
                self.network_control(c, Back, row(372., 36.), true);
            }
            Page::Confirm(vpn) => {
                text(40., 88., self.network_help(), MUTED);
                self.network_control(c, Back, half(144., false), true);
                self.network_control(c, Confirm(vpn), half(144., true), self.route_enabled());
            }
        }
    }
}
