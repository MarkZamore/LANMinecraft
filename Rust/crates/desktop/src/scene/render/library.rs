use super::*;

pub(in crate::scene) fn colors(level: Requirements) -> (&'static str, Color, Color, Color) {
    match level {
        Requirements::Low => ("Низкие требования", 0xff8ce2aa, 0xdc24332a, 0x8065ba85),
        Requirements::Medium => ("Средние требования", 0xffffc48a, 0xdc34281f, 0x80d89e68),
        Requirements::High => ("Высокие требования", 0xffff9e98, 0xdc362323, 0x80de7d77),
    }
}
fn badge(c: &Canvas, x: f32, y: f32, level: Requirements, dot: bool) -> f32 {
    let (text, fg, bg, border) = colors(level);
    let pad = if dot { 16. } else { 0. };
    let width = c.metrics(text, Tag, 4096.).0.ceil() + 26. + pad;
    let r = rect(if dot { x } else { x - width }, y, width, 26.);
    c.fill(r, 13., bg);
    c.outline(r, 13., border);
    if dot {
        c.fill(rect(r.x + 13., r.y + 9., 8., 8.), 4., fg);
    }
    c.text(rect(r.x + pad, r.y, r.w - pad, 26.), text, Tag, fg, Center);
    width
}
fn card_size(c: &Canvas, card: &Card) -> [f32; 3] {
    [
        c.metrics(&card.name, Heading, 206.).1,
        c.metrics(&card.version, Caption, 206.).1,
        c.metrics(&card.summary, Paragraph, 206.).1,
    ]
}
struct TreeRow<'a> {
    r: Rect,
    node: &'a ModNode,
    path: String,
    children_height: f32,
    limit: f32,
    angle: f32,
}
impl Ui {
    pub(super) fn library(&mut self, c: &Canvas, w: f32, h: f32) {
        let cards = self.model.library.clone();
        if let Some(id) = &self.card
            && let Some(card) = cards.iter().find(|card| card.id == *id)
        {
            self.detail(c, w, h, card);
            return;
        }
        let width = w - 48.;
        let main = ((w - 72.) * 2. / 3. * c.scale).round() / c.scale;
        let left = ((main - 8.) * 0.6 * c.scale).round() / c.scale;
        self.button(
            c,
            Key::Library,
            rect(24., 24., left, 44.),
            "Вернуться в лаунчер",
            true,
        );
        if !self.model.total_playtime.is_empty() {
            c.text(
                rect(32. + left, 24., width - left - 8., 44.),
                &format!("Общее время игры: {}", self.model.total_playtime),
                Body,
                MUTED,
                Left,
            );
        }
        let view = rect(24., 84., width, h - 108.);
        self.clip = view;
        c.push(view);
        let top = view.y - self.scroll[2].shown();
        let mut x = 24.;
        if cards.is_empty() && self.model.loading_library {
            c.text(
                rect(x, top, width, 36.),
                &format!("Подготавливаем библиотеку{}", self.dots()),
                Paragraph,
                MUTED,
                Left,
            );
        } else {
            for level in [Requirements::Low, Requirements::Medium, Requirements::High] {
                x += badge(c, x, top, level, true) + 8.;
            }
        }
        let mut y = top + 42.;
        let sizes: Vec<_> = cards.iter().map(|card| card_size(c, card)).collect();
        let row = sizes
            .iter()
            .map(|s| 158. + s.iter().sum::<f32>())
            .fold(0f32, f32::max);
        let mut previous = "";
        let columns = crate::scene::library_columns(w);
        let mut col = 0;
        for (index, card) in cards.iter().enumerate() {
            if previous != card.group {
                if col > 0 {
                    y += row + 16.;
                    col = 0;
                }
                previous = &card.group;
                if !previous.is_empty() {
                    let area = rect(24., y, width, 28.);
                    self.catalog_item(index, area, true);
                    c.text(area, previous, Heading, TEXT, Left);
                    y += 44.;
                }
            }
            let r = rect(24. + col as f32 * 256., y, 240., row);
            self.catalog_item(index, r, false);
            if r.bottom() >= view.y && r.y < view.bottom() {
                let key = Key::Card(index);
                c.fill(r.inset(1., 1.), 7.5, SURFACE);
                c.preview(
                    &card.id,
                    &card.preview,
                    rect(r.x + 1., y + 1., 238., 134.),
                    true,
                );
                let (level, fg, _, _) = colors(card.requirements);
                c.fill(rect(r.right() - 25., y + 9., 8., 8.), 4., fg);
                c.outline(rect(r.right() - 25., y + 9., 8., 8.), 4., 0xff202020);
                c.outline(
                    r,
                    8.,
                    if self.hover == key || self.focus == key {
                        0x26ffffff
                    } else {
                        BORDER
                    },
                );
                let [name, version, summary] = sizes[index];
                c.text(
                    rect(r.x + 17., y + 143., 206., name),
                    &card.name,
                    Heading,
                    TEXT,
                    Wrap,
                );
                c.text(
                    rect(r.x + 17., y + 146. + name, 206., version),
                    &card.version,
                    Caption,
                    MUTED,
                    Wrap,
                );
                c.text(
                    rect(r.x + 17., y + 147. + name + version, 206., summary),
                    &card.summary,
                    Paragraph,
                    MUTED,
                    Wrap,
                );
                self.hit(key, r, true, level);
            } else if r.bottom() >= view.y - row && r.y < view.bottom() + 2. * (row + 16.) {
                // Prioritise visible images. Speculative jobs go to the back.
                c.anticipate(card);
            }
            col += 1;
            if col >= columns {
                y += row + 16.;
                col = 0;
            }
        }
        if col > 0 {
            y += row + 16.;
        }
        c.pop();
        self.clip = rect(0., 0., w, h);
        self.track(
            c,
            2,
            view,
            y - top - 16.,
            rect(w - 20., view.y, 16., view.h),
        );
    }
    fn detail(&mut self, c: &Canvas, w: f32, h: f32, card: &Card) {
        let view = rect(24., 24., w - 48., h - 48.);
        let start = view.y - self.scroll[3].shown();
        let width = view.w - 34.;
        let hero = rect(view.x, start, view.w, 240.);
        self.clip = view;
        c.push(view);
        if hero.bottom() > view.y {
            c.preview(&card.id, &card.preview, hero.inset(1., 1.), false);
            c.hero_shade(hero.inset(1., 1.));
            c.outline(hero, 8., BORDER);
            let back = rect(41., start + 17., 91., 36.);
            self.surface(c, &Key::Back, back, true, false);
            c.line((55., start + 35.), (70., start + 35.), TEXT);
            c.line((55., start + 35.), (61., start + 29.), TEXT);
            c.line((55., start + 35.), (61., start + 41.), TEXT);
            c.text(
                rect(78., start + 17., 54., 36.),
                "Назад",
                Button,
                TEXT,
                Left,
            );
            self.hit(Key::Back, back, true, "");
            badge(c, view.right() - 17., start + 17., card.requirements, false);
            let time = if card.playtime.is_empty() {
                String::new()
            } else {
                format!("Сыграно на сборке: {}", card.playtime)
            };
            let time_width = c.metrics(&time, Body, 4096.).0 + 12.;
            let text_width = width - 108. - time_width;
            c.text(
                rect(41., start + 171., text_width, 28.),
                &card.name,
                Heading,
                TEXT,
                Left,
            );
            c.text(
                rect(41., start + 202., text_width, 22.),
                &card.version,
                Body,
                MUTED,
                Left,
            );
            c.text(
                rect(
                    41. + width - 96. - time_width,
                    start + 179.,
                    time_width,
                    44.,
                ),
                &time,
                Body,
                MUTED,
                Left,
            );
            let r = rect(view.right() - 113., start + 179., 96., 44.);
            let enabled = self.model.can_change_library;
            self.surface(c, &Key::Membership, r, enabled, !card.added);
            c.text(
                r,
                if card.added {
                    "Убрать"
                } else {
                    "Добавить"
                },
                Button,
                if !enabled {
                    DISABLED
                } else if card.added {
                    TEXT
                } else {
                    DARK
                },
                Center,
            );
            self.hit(
                Key::Membership,
                r,
                enabled,
                if enabled {
                    ""
                } else {
                    "Дождитесь загрузки настроек, завершения игры, подготовки или передачи мира."
                },
            );
        }
        let mut top = start + 256.;
        let desc = c.metrics(&card.description, Paragraph, width).1;
        let intro = rect(24., top, view.w, 70. + desc);
        if intro.bottom() > view.y {
            c.framed(intro, SURFACE, BORDER);
            c.text(
                rect(41., top + 17., width, 24.),
                "О сборке",
                Heading,
                TEXT,
                Left,
            );
            c.text(
                rect(41., top + 52., width, desc),
                &card.description,
                Paragraph,
                TEXT,
                Wrap,
            );
        }
        top = intro.bottom() + 16.;
        let mut y = top + 53.;
        let mut rows = Vec::new();
        let mut headings = Vec::new();
        for (i, (name, group)) in card.groups.iter().enumerate() {
            if !name.is_empty() {
                y += 16.;
                headings.push((y, name));
                y += 20.;
            }
            y = self.tree(
                c,
                group,
                &mut rows,
                &format!("{}-{i}", card.id),
                rect(41., y, width, 0.),
            );
        }
        let aux = y + 16.;
        let node_count = rows.len();
        let shown = self.reveal[3].value;
        if !card.libraries.is_empty() {
            y = aux + 44.;
            if shown > 0. {
                let full = self.tree(
                    c,
                    &card.libraries,
                    &mut rows,
                    &format!("{}-lib", card.id),
                    rect(57., y + 9., width - 32., 0.),
                ) + 16.;
                y += (full - y) * shown;
            }
        }
        let section = rect(24., top, view.w, y + 17. - top);
        c.framed(section, SURFACE, BORDER);
        if !card.libraries.is_empty() {
            let panel = rect(41., aux, width, y - aux);
            c.fill(panel, 8., SURFACE);
            c.outline(panel, 8., BORDER);
            if shown > 0. {
                c.fill(rect(41., aux + 44., width, 1.), 0., 0x1c000000);
            }
        }
        c.text(
            rect(41., top + 17., width, 24.),
            &label(&card.mods_title, "Моды"),
            Heading,
            TEXT,
            Left,
        );
        for (cy, name) in headings {
            c.text(rect(41., cy, width, 20.), name, Button, TEXT, Left);
        }
        let library_rows = rows.split_off(node_count);
        self.tree_rows(c, rows, view);
        if !library_rows.is_empty() {
            let viewport = view.clipped(rect(41., aux + 44., width, y - aux - 44.));
            if viewport.h > 0. {
                self.clip = viewport;
                c.push(viewport);
                c.fade(viewport, self.section_fade[3].value, || {
                    self.tree_rows(c, library_rows, viewport)
                });
                c.pop();
                self.clip = view;
            }
        }
        if !card.libraries.is_empty() {
            let area = rect(41., aux, width, 44.);
            self.chevron(
                c,
                rect(area.right() - 38., aux, 34., 44.),
                self.chevrons[9].value,
                TEXT,
            );
            c.text(
                area.inset(16., 0.),
                "Вспомогательные библиотеки",
                Button,
                TEXT,
                Left,
            );
            self.hit(Key::Libraries, area, true, "");
        }
        c.pop();
        self.clip = rect(0., 0., w, h);
        self.track(
            c,
            3,
            view,
            section.bottom() + 16. - start,
            rect(w - 20., view.y, 16., view.h),
        );
    }
    fn tree_rows(&mut self, c: &Canvas, rows: Vec<TreeRow<'_>>, view: Rect) {
        for TreeRow {
            r,
            node,
            path,
            children_height,
            limit,
            angle,
        } in rows
        {
            if r.bottom() + children_height < view.y || r.y > view.bottom().min(limit) {
                continue;
            }
            if children_height > 0. {
                c.fill(
                    rect(
                        r.x + 7.5,
                        r.bottom(),
                        1.,
                        children_height.min((limit - r.bottom()).max(0.)),
                    ),
                    0.,
                    0x26ffffff,
                );
            }
            if r.bottom() < view.y {
                continue;
            }
            if limit < r.bottom() {
                self.clip = view.clipped(rect(r.x, r.y, r.w, limit - r.y));
                c.push(self.clip);
            }
            if !node.children.is_empty() {
                let area = rect(r.x, r.y, 16., 20.);
                // The tree template stretches the same chevron into a 14×14
                // box. The header and combo templates retain its 2:1 aspect.
                let (sin, cos) = (angle * std::f32::consts::FRAC_PI_2).sin_cos();
                let point =
                    |x: f32, y: f32| (r.x + 8. + cos * x - sin * y, r.y + 10. + sin * x + cos * y);
                c.line(point(-6.375, -6.375), point(6.375, 0.), MUTED);
                c.line(point(6.375, 0.), point(-6.375, 6.375), MUTED);
                self.hit(Key::Node(path.clone()), area, true, "");
            }
            let content = rect(
                r.x + 24.,
                r.y + 2. + (c.scale.floor() - 1.) / c.scale,
                r.w - 32.,
                r.h,
            );
            let mut fg = TEXT;
            let width = c.metrics(&node.name, Body, content.w).0.min(content.w);
            let bounds = rect(content.x, content.y, width, r.h);
            if let Some(url) = &node.url {
                // A project can publish multiple modules under the same URL.
                // Focus and release must identify the actual row, not its URL.
                let key = Key::Link {
                    path,
                    name: node.name.clone(),
                    url: url.clone(),
                };
                if self.hover == key || self.focus == key {
                    fg = self.accent;
                    let end = content.x + width;
                    c.line(
                        (content.x, content.bottom() - 2.),
                        (end, content.bottom() - 2.),
                        fg,
                    );
                }
                self.hit(key, bounds, true, url);
            } else {
                self.hit(
                    Key::ModText {
                        path,
                        name: node.name.clone(),
                    },
                    bounds,
                    false,
                    &node.version,
                );
            }
            c.text(content, &node.name, Body, fg, Wrap);
            if limit < r.bottom() {
                c.pop();
                self.clip = view;
            }
        }
    }
    fn tree<'a>(
        &self,
        c: &Canvas,
        group: &'a [ModNode],
        dest: &mut Vec<TreeRow<'a>>,
        prefix: &str,
        area: Rect,
    ) -> f32 {
        let (width, y) = (area.w, area.y);
        let columns = (((width + 16.) / 256.).floor() as usize)
            .max(1)
            .min(group.len().max(1));
        let cell = (width + 16.) / columns as f32 - 16.;
        let mut heights = vec![y; columns];
        for (i, node) in group.iter().enumerate() {
            let (column, top) = heights
                .iter_mut()
                .enumerate()
                .min_by(|a, b| a.1.total_cmp(b.1))
                .unwrap();
            let x = area.x + column as f32 * (cell + 16.);
            *top = self.branch(
                c,
                node,
                dest,
                format!("{prefix}-{i}"),
                rect(x, *top, cell, 0.),
                0,
            ) + 4.;
        }
        (heights.into_iter().fold(y, f32::max) - 4.).max(y)
    }
    fn branch<'a>(
        &self,
        c: &Canvas,
        node: &'a ModNode,
        dest: &mut Vec<TreeRow<'a>>,
        path: String,
        mut area: Rect,
        depth: u8,
    ) -> f32 {
        area.h = c.metrics(&node.name, Body, area.w - 32.).1.max(20.);
        let index = dest.len();
        let angle = self
            .transitions
            .get(&path)
            .copied()
            .unwrap_or(if self.open.contains(&path) { 1. } else { 0. });
        dest.push(TreeRow {
            r: area,
            node,
            path,
            limit: f32::INFINITY,
            angle,
            children_height: 0.,
        });
        let start = area.bottom();
        if angle == 0. || node.children.is_empty() || depth >= 16 {
            return start;
        }
        let mut end = start;
        for (i, child) in node.children.iter().enumerate() {
            let key = format!("{}-{i}", dest[index].path);
            end = self.branch(
                c,
                child,
                dest,
                key,
                rect(area.x + 16., end, area.w - 16., 0.),
                depth + 1,
            );
        }
        if angle < 1. {
            let t = if angle < 0.5 {
                4. * angle.powi(3)
            } else {
                1. - 4. * (1. - angle).powi(3)
            };
            end = start + (end - start) * t;
            for row in &mut dest[index + 1..] {
                row.limit = row.limit.min(end);
            }
        }
        dest[index].children_height = end - start;
        end
    }
}
