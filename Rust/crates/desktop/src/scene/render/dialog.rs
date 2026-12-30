use super::*;

struct Layout {
    height: f32,
    blocks: Vec<(Rect, String, Font, Color)>,
    actions: Vec<Rect>,
}
impl Layout {
    fn new(c: &Canvas, msg: &Message, width: f32, offset: f32) -> Self {
        let width = (width - 48.).max(1.);
        let mut y = 24. - offset;
        let mut blocks = Vec::new();
        let mut text = |s: &str, font: Font, color: Color| {
            if s.trim().is_empty() {
                return;
            }
            if !blocks.is_empty() {
                y += 8.;
            }
            let h = c.metrics(s, font, width).1;
            let baseline = match font {
                Caption => 1. / c.scale,
                Paragraph => -1.,
                _ => 0.,
            };
            blocks.push((rect(24., y + baseline, width, h), s.to_owned(), font, color));
            y += h;
        };
        text(&msg.title, Heading, TEXT);
        let kind = msg.dialog();
        let prompt = matches!(
            kind,
            Dialog::ReceivePack | Dialog::ReceiveWorld | Dialog::Preset
        );
        if prompt {
            text(&msg.detail, Paragraph, TEXT);
        } else {
            text(&msg.detail, Caption, MUTED);
        }
        if kind == Dialog::ReceiveWorld {
            text(
                r"Мир будет скопирован в Minecraft\Worlds. Ваши миры не изменятся. Если вы не ждёте передачу — откажитесь.",
                Caption,
                MUTED,
            );
        }
        let mut actions = Vec::new();
        if !msg.buttons.is_empty() {
            y += 16.;
            if prompt {
                // DialogScale.ReflowButtons uses a right-aligned row when it
                // fits and an entirely vertical stack on a narrow work area.
                let widths: Vec<_> = msg
                    .buttons
                    .iter()
                    .map(|s| c.metrics(s, Button, 4096.).0.ceil() + 34.)
                    .collect();
                let total = widths.iter().sum::<f32>() + 8. * (widths.len() - 1) as f32;
                if total <= width {
                    let mut x = 24. + width - total;
                    for w in widths {
                        actions.push(rect(x, y, w, 36.));
                        x += w + 8.;
                    }
                    y += 36.;
                } else {
                    for caption in &msg.buttons {
                        let height = (c.metrics(caption, Button, width - 34.).1 + 10.).max(36.);
                        actions.push(rect(24., y, width, height));
                        y += height + 8.;
                    }
                    y -= 8.;
                }
            } else {
                for pair in msg.buttons.chunks(2) {
                    let w = if pair.len() == 2 {
                        (width - 8.) / 2.
                    } else {
                        width
                    };
                    let height = pair
                        .iter()
                        .map(|s| c.metrics(s, Button, w - 34.).1 + 10.)
                        .fold(36., f32::max);
                    for col in 0..pair.len() {
                        actions.push(rect(24. + col as f32 * (w + 8.), y, w, height));
                    }
                    y += height + 8.;
                }
                y -= 8.;
            }
        }
        Self {
            height: y + 24. + offset,
            blocks,
            actions,
        }
    }
}
impl Ui {
    pub fn dialog_height(&self, c: &Canvas, w: f32) -> f32 {
        self.notice
            .as_ref()
            .map_or(88., |msg| Layout::new(c, msg, w, 0.).height)
    }
    pub fn draw_secondary(&mut self, c: &Canvas, w: f32, h: f32) {
        let screen = rect(0., 0., w, h);
        c.begin(screen);
        if let Some(msg) = &self.toast {
            c.fill(screen, 8., POPUP);
            c.outline(screen, 8., BORDER);
            c.text(rect(16., 16., w - 32., 20.), &msg.title, Button, TEXT, Left);
            c.text(
                rect(16., 40., w - 32., h - 48.),
                &msg.detail,
                Paragraph,
                MUTED,
                Wrap,
            );
            return;
        }
        let Some(msg) = self.notice.clone() else {
            return;
        };
        self.hit.clear();
        self.clip = screen;
        let layout = Layout::new(c, &msg, w, self.scroll[5].shown());
        for (area, text, font, fg) in layout.blocks {
            c.text(area, &text, font, fg, Wrap);
        }
        for (i, area) in layout.actions.into_iter().enumerate() {
            let key = Key::Answer(i);
            let caption = &msg.buttons[i];
            if area.h <= 36. {
                self.surface(c, &key, area, true, false);
                let shift = if matches!(msg.dialog(), Dialog::RemovePack | Dialog::RemoveWorld) {
                    -0.5
                } else {
                    0.
                };
                c.text(
                    rect(area.x + shift, area.y - 1.5, area.w, area.h),
                    caption,
                    Button,
                    TEXT,
                    Center,
                );
                self.hit(key, area, true, "");
            } else {
                self.surface(c, &key, area, true, false);
                c.text(
                    area.inset(16., 5.),
                    caption,
                    Button,
                    TEXT,
                    Align::WrapCenter,
                );
                self.hit(key, area, true, "");
            }
        }
        self.track(c, 5, screen, layout.height, rect(w - 20., 0., 16., h));
    }
}
