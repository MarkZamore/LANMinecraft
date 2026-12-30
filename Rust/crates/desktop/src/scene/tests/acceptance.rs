//! Input and pagination contracts that are not covered by still images.
use super::*;
use std::{sync::Arc, time::Duration};

impl Ui {
    pub(crate) fn visible_selection(&self) -> Option<&str> {
        let combo = self.popup?;
        let selected = self.selected_index(combo);
        self.hit
            .iter()
            .find(|h| h.id == Key::Choice(selected) && (h.area.h - 36.).abs() < 0.01)
            .map(|_| self.selected[combo].as_str())
    }
    pub(crate) fn history_viewport(&self) -> (Rect, f32, usize) {
        (
            self.scroll[1].clip,
            self.scroll[1].offset,
            self.history_shown,
        )
    }
    pub(crate) fn focus_report(&mut self) {
        self.expanded[2] = true;
        self.tick();
        self.set_focus(Key::Draft);
    }
}

fn on_surface(work: impl FnOnce(&Canvas)) {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    let _apartment = Apartment;
    let (canvas, _bitmap) = Canvas::offscreen(1100, 880, 1., std::path::Path::new("")).unwrap();
    work(&canvas);
}

fn draw(ui: &mut Ui, canvas: &Canvas, width: f32) {
    ui.draw(canvas, width, 880.);
    canvas.end().unwrap();
}
fn history(last: u32) -> Arc<[(String, String)]> {
    (1..=last)
        .rev()
        .map(|n| (format!("Версия {n}"), format!("Запись {n}.")))
        .collect()
}
fn scroll_to(ui: &mut Ui, y: f32) {
    ui.scroll[1].offset = y;
    ui.scroll[1].cancel_motion();
}

#[test]
fn history_keeps_deep_offset_after_remote_refresh_reflow_and_shortening() {
    on_surface(|c| {
        let mut ui = Ui::new(
            Model {
                changelog: history(558),
                ..model()
            },
            channel().0,
        );
        draw(&mut ui, c, 900.);
        assert_eq!(ui.history_shown, 50);
        for page in 2..=6 {
            let threshold = ui.scroll[1].max - ui.scroll[1].clip.h / 2.;
            scroll_to(&mut ui, threshold - 1.);
            draw(&mut ui, c, 900.);
            assert_eq!(ui.history_shown, 50 * (page - 1));
            scroll_to(&mut ui, threshold);
            draw(&mut ui, c, 900.);
            assert_eq!(ui.history_shown, 50 * page);
        }
        let deep = ui.scroll[1].offset;
        assert!(deep > 10000.);
        ui.update(Model {
            changelog: history(560),
            ..model()
        });
        draw(&mut ui, c, 900.);
        assert_eq!(ui.history_rows.len(), 300);
        assert_eq!(ui.scroll[1].offset, deep);
        draw(&mut ui, c, 820.);
        assert_eq!(ui.history_rows.len(), 300);
        assert_eq!(ui.scroll[1].target, deep);
        ui.update(Model {
            changelog: history(3),
            ..model()
        });
        draw(&mut ui, c, 820.);
        assert_eq!(ui.history_rows.len(), 3);
        assert_eq!(ui.scroll[1].shown(), 0.);
        ui.update(model());
        draw(&mut ui, c, 820.);
        assert!(ui.history_rows.is_empty());
        assert_eq!(ui.scroll[1].max, 0.);
    });
}

fn hit(ui: &Ui, condition: impl Fn(&Key) -> bool) -> Hit {
    ui.hit.iter().find(|h| condition(&h.id)).unwrap().clone()
}
fn click(ui: &mut Ui, area: Rect) {
    let (x, y) = (area.x + area.w / 2., area.y + area.h / 2.);
    ui.mouse(x, y, true);
    ui.mouse(x, y, false);
}

#[test]
fn play_status_and_accessibility_follow_steam_download_and_game_exit() {
    on_surface(|canvas| {
        let (tx, rx) = channel();
        let mut ui = Ui::new(model(), tx);
        for (steam, preparing, running, caption, expected, fraction) in [
            (false, false, false, "Играть", "Включите Steam", None),
            (
                true,
                false,
                false,
                "Проверка сборки",
                "Проверка сборки",
                None,
            ),
            (
                true,
                false,
                false,
                "Сборка недоступна",
                "Сборка недоступна",
                None,
            ),
            (true, false, false, "", "Играть", None),
            (
                true,
                true,
                false,
                "Проверка сборки",
                "Проверка сборки",
                Some(-1.),
            ),
            (
                true,
                true,
                false,
                "Загрузка 13 МБ / 26 МБ · 1 МБ/с",
                "Загрузка 13 МБ / 26 МБ · 1 МБ/с",
                Some(0.5),
            ),
            (
                false,
                true,
                false,
                "Готовится к запуску",
                "Готовится к запуску",
                Some(1.),
            ),
            (false, false, true, "Играть", "Игра запущена", None),
            (false, false, false, "", "Включите Steam", None),
            (true, false, false, "", "Играть", None),
        ] {
            let can_play = expected == "Играть";
            let mut next = model();
            next.steam_name = steam.then(String::new);
            next.can_play = can_play;
            next.preparing = preparing;
            next.running = running;
            next.play.caption = caption.into();
            next.play.fraction = fraction;
            if caption == "Сборка недоступна" {
                next.play_hint = "Не удалось проверить сборку.".into();
            }
            ui.update(next);
            draw(&mut ui, canvas, 806.);
            let play = hit(&ui, |key| *key == Key::Play);
            assert_eq!(play.enabled, can_play);
            assert_eq!(play.tip, ui.model.play_hint);
            assert_eq!(ui.play_caption(), expected);
            assert!(
                ui.accessible_items()
                    .iter()
                    .any(|item| item.name == expected
                        && item.enabled == can_play
                        && item.hint == play.tip)
            );
            assert_eq!(hit(&ui, |k| *k == Key::Memory).enabled, !running);
            assert_eq!(
                hit(&ui, |k| *k == Key::Combo(0)).enabled,
                !running && !preparing
            );
            ui.set_focus(Key::Play);
            ui.key(13, false, false, false);
            if can_play {
                assert!(matches!(
                    rx.try_recv(),
                    Ok(Action::Play {
                        editing_name: false
                    })
                ));
            } else {
                click(&mut ui, play.area);
            }
            assert!(rx.try_recv().is_err());
        }
    });
}

#[test]
fn delayed_memory_recommendation_changes_only_on_click_and_keeps_user_input() {
    on_surface(|canvas| {
        let (tx, rx) = channel();
        let mut ui = Ui::new(model(), tx);
        for (pack, amount, hint) in [
            ("a", None, ""),
            ("a", Some(13), "Резерв 4 ГБ"),
            ("b", None, ""),
            ("b", Some(9), "VRAM 2 ГБ"),
        ] {
            ui.update(Model {
                selected_pack: pack.into(),
                recommended_gb: amount,
                memory_hint: hint.into(),
                ..model()
            });
            draw(&mut ui, canvas, 806.);
            let suggestion = hit(&ui, |key| *key == Key::Suggest);
            assert_eq!(suggestion.enabled, amount.is_some());
            assert_eq!(hit(&ui, |key| *key == Key::Memory).tip, hint);
            assert_eq!(ui.memory, "8");
            if let Some(n) = amount {
                assert!(
                    ui.accessible_items()
                        .iter()
                        .any(|item| item.name == format!("Рекомендуется от {n} ГБ"))
                );
            }
            assert!(rx.try_recv().is_err());
            if amount != Some(13) {
                click(&mut ui, suggestion.area);
            }
        }
        assert!(matches!(rx.try_recv(), Ok(Action::SetMemory(9))));
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn catalog_grid_keeps_identity_on_reorder_and_returns_to_empty_overview() {
    on_surface(|canvas| {
        let (tx, rx) = channel();
        let mut cards: Vec<_> = (0..6)
            .map(|i| Card {
                id: format!("pack{i}"),
                name: format!("Сборка {i}"),
                group: if i < 3 {
                    "Основные"
                } else {
                    "Остальные"
                }
                .into(),
                requirements: [Requirements::Low, Requirements::Medium, Requirements::High][i % 3],
                ..Card::default()
            })
            .collect();
        let mut ui = Ui::new(
            Model {
                library: cards.clone().into(),
                ..model()
            },
            tx,
        );
        ui.activate(Key::Library);
        draw(&mut ui, canvas, 806.);
        let row: Vec<_> = (0..6).map(|i| hit(&ui, |k| *k == Key::Card(i))).collect();
        for (i, item) in row.iter().enumerate() {
            assert_eq!(item.area.w, 240.);
            assert_eq!(item.area.x, 24. + (i % 3) as f32 * 256.);
            assert_eq!(item.area.y, row[i / 3 * 3].area.y);
            assert_eq!(
                item.tip,
                [
                    "Низкие требования",
                    "Средние требования",
                    "Высокие требования"
                ][i % 3]
            );
        }
        assert!(row[3].area.y >= row[0].area.bottom() + 16.);
        click(&mut ui, row[5].area);
        assert_eq!(ui.card.as_deref(), Some("pack5"));
        cards.swap(0, 5);
        cards[0].name = "Новое имя".into();
        ui.update(Model {
            library: cards.into(),
            ..model()
        });
        draw(&mut ui, canvas, 806.);
        assert!(
            ui.accessible_items()
                .iter()
                .any(|i| i.name.starts_with("Новое имя"))
        );
        ui.update(model());
        draw(&mut ui, canvas, 806.);
        assert!(ui.catalog && ui.card.is_none());
        assert!(ui.hit.iter().all(|item| !matches!(item.id, Key::Card(_))));
        ui.key(27, false, false, false);
        assert!(!ui.catalog);
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn mod_links_are_distinct_from_arrows_and_from_other_rows_with_the_same_url() {
    on_surface(|c| {
        let link = "https://www.curseforge.com/minecraft/mc-mods/applied-energistics-2";
        let addon = "https://www.curseforge.com/minecraft/mc-mods/advancedae";
        let node = |name: &str, url: Option<&str>| ModNode {
            name: name.into(),
            version: "1.2.3".into(),
            url: url.map(String::from),
            children: vec![],
        };
        let parent = ModNode {
            children: vec![node("Advanced AE", Some(addon))],
            ..node("Applied Energistics 2", Some(link))
        };
        let pack = Card {
            id: "pack".into(),
            name: "Сборка".into(),
            description: "Описание".into(),
            groups: vec![(String::new(), vec![parent, node("Недоступно", None)])],
            libraries: std::iter::once(node("API", Some(link)))
                .chain((1..=72).map(|i| node(&format!("Library {i}"), None)))
                .collect(),
            ..Default::default()
        };
        let (tx, rx) = channel();
        let mut ui = Ui::new(
            Model {
                library: vec![pack].into(),
                selected_pack: "a".into(),
                ..model()
            },
            tx,
        );
        ui.motion = false;
        ui.activate(Key::Library);
        ui.activate(Key::Card(0));
        draw(&mut ui, c, 900.);
        let title = hit(
            &ui,
            |key| matches!(key,Key::Link {name,..} if name=="Applied Energistics 2"),
        );
        let missing = hit(&ui, |key| matches!(key, Key::ModText { .. }));
        assert!(!missing.enabled);
        assert_eq!(missing.tip, "1.2.3");
        click(&mut ui, missing.area);
        assert!(!ui.hover_link());
        assert!(rx.try_recv().is_err());
        click(&mut ui, title.area);
        assert!(matches!(rx.try_recv(),Ok(Action::OpenLink(url)) if url==link));
        assert!(ui.open.is_empty());
        let toggle = hit(&ui, |key| matches!(key, Key::Node(_)));
        click(&mut ui, toggle.area);
        assert_eq!(ui.open.len(), 1);
        assert!(rx.try_recv().is_err());
        draw(&mut ui, c, 900.);
        let child = hit(
            &ui,
            |key| matches!(key, Key::Link {name,..} if name=="Advanced AE"),
        );
        click(&mut ui, child.area);
        assert!(matches!(rx.try_recv(),Ok(Action::OpenLink(url)) if url==addon));
        ui.activate(Key::Libraries);
        ui.tick();
        draw(&mut ui, c, 900.);
        ui.wheel(120., 550., -1.);
        draw(&mut ui, c, 900.);
        let title = hit(&ui, |key| *key == title.id);
        let library = hit(&ui, |key| matches!(key,Key::Link {name,..} if name=="API"));
        assert_ne!(library.id, title.id);
        ui.mouse(title.area.x + 1., title.area.y + 1., true);
        ui.mouse(library.area.x + 1., library.area.y + 1., false);
        assert!(rx.try_recv().is_err());
        click(&mut ui, library.area);
        assert!(matches!(rx.try_recv(), Ok(Action::OpenLink(url)) if url==link));
        // The receiving end represents the system browser. Return focus and
        // replace the catalog snapshot while preserving the current pack ID.
        let open = ui.open.clone();
        let offset = ui.scroll[3].offset;
        assert_eq!(offset, 36.);
        ui.deactivate();
        ui.update(Model {
            library: ui.model.library.to_vec().into(),
            ..ui.model.clone()
        });
        draw(&mut ui, c, 900.);
        assert_eq!(ui.open, open);
        assert!(ui.libraries && ui.catalog);
        assert_eq!(ui.scroll[3].offset, offset);
        assert!(ui.hit.iter().any(|h| h.id == child.id));
        assert!(ui.hit.iter().any(|h| h.id == library.id));
        assert!(rx.try_recv().is_err());
        assert_eq!(ui.open.len(), 1);
        assert_eq!(ui.selected[0], "a");
        assert_eq!(ui.card.as_deref(), Some("pack"));
        assert!(!ui.model.library[0].added);
        let items = ui.accessible_items();
        assert!(
            items
                .iter()
                .any(|item| item.name == "API" && item.hint == link)
        );
    });
}

#[test]
fn transitions_match_wpf_clock_and_controlled_wheel_frames() {
    let mut ui = Ui::new(model(), channel().0);
    let start = ui.last;
    ui.activate(Key::Section(1));
    ui.activate(Key::Libraries);
    ui.tick_at(start + Duration::from_millis(60));
    assert!((ui.chevrons[1].value - 0.875).abs() < 0.0001);
    assert!((ui.section_fade[1].value - 0.375).abs() < 0.0001);
    assert!((ui.reveal[1].value - 0.108).abs() < 0.0001);
    ui.tick_at(start + Duration::from_millis(120));
    assert_eq!(ui.chevrons[9].value, 1.);
    ui.tick_at(start + Duration::from_millis(160));
    assert_eq!(ui.section_fade[3].value, 1.);
    assert!(ui.reveal[3].value < 1.);
    ui.tick_at(start + Duration::from_millis(200));
    assert_eq!(ui.reveal[1].value, 1.);
    assert_eq!(ui.reveal[3].value, 1.);
    ui.activate(Key::Section(1));
    ui.tick_at(start + Duration::from_millis(290));
    assert!((ui.reveal[1].value - 0.5).abs() < 0.0001);
    ui.tick_at(start + Duration::from_millis(380));
    assert_eq!(ui.reveal[1].value, 0.);
    ui.scroll[0].max = 400.;
    ui.wheel(42., 100., -1.);
    ui.tick_at(start + Duration::from_millis(455));
    let offset = ui.scroll[0].offset;
    assert!((offset - 36. * (1. - (-1f32).exp())).abs() < 0.001);
    ui.activate(Key::Combo(0));
    ui.scroll[4].max = 400.;
    ui.wheel(42., 100., -1.);
    ui.tick_at(start + Duration::from_millis(530));
    assert_eq!(ui.scroll[0].shown(), offset);
    assert!((ui.scroll[4].offset - offset).abs() < 0.001);
}
