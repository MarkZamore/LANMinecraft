//! Input and pagination contracts that are not covered by still images.
use super::*;
use std::{sync::Arc, time::Duration};

impl Ui {
    pub(crate) fn list_motion(&self) -> (f32, f32, f32) {
        let s = &self.scroll[4];
        (s.target, s.bounce, self.scroll[0].target)
    }
    pub(crate) fn visible_selection(&self) -> Option<&str> {
        let combo = self.popup?;
        let selected = Key::Choice(
            combo,
            self.items(combo)[self.selected_index(combo)?].id.clone(),
        );
        self.hit
            .iter()
            .find(|h| h.id == selected && (h.area.h - 36.).abs() < 0.01)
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

fn transfers(section: usize) -> (Ui, std::sync::mpsc::Receiver<Action>) {
    let (tx, rx) = channel();
    let mut ui = Ui::new(
        Model {
            can_send_world: true,
            can_send_pack: true,
            can_send_report: true,
            selected_world: "a".into(),
            ..model()
        },
        tx,
    );
    ui.draft = "текст".into();
    ui.motion = false;
    ui.activate(Key::Section(section));
    ui.tick();
    (ui, rx)
}

#[test]
fn pack_recipient_is_explicit_even_with_one_peer_and_after_reconnect() {
    on_surface(|canvas| {
        let (mut ui, rx) = transfers(1);
        let mut one = ui.model.clone();
        one.peers.truncate(1);
        ui.update(one.clone());
        for _ in 0..2 {
            draw(&mut ui, canvas, 900.);
            assert_eq!(ui.selected_index(4), None);
            let combo = hit(&ui, |k| *k == Key::Combo(4));
            assert!(combo.enabled && combo.tip.is_empty());
            let button = hit(&ui, |k| *k == ui.send_key(1));
            assert!(!button.enabled);
            click(&mut ui, button.area);
            ui.set_focus(button.id);
            ui.key(13, false, false, false);
            assert!(rx.try_recv().is_err());
            ui.set_focus(combo.id);
            ui.key(13, false, false, false);
            ui.key(40, false, false, false);
            assert_eq!(ui.selected[4], "a");
            draw(&mut ui, canvas, 900.);
            let button = hit(&ui, |k| *k == ui.send_key(1));
            assert!(button.enabled);
            ui.set_focus(button.id);
            ui.key(32, false, false, false);
            assert!(
                matches!(rx.try_recv(), Ok(Action::SendPack { id, peer }) if id=="a" && peer=="a")
            );
            ui.update(Model {
                peers: vec![],
                ..one.clone()
            });
            ui.update(one.clone());
        }
    });
}

#[test]
fn pack_recipient_row_cannot_change_owner_mid_click() {
    on_surface(|canvas| {
        let (mut ui, rx) = transfers(1);
        ui.activate(Key::Combo(4));
        let area = rect(20., 40., 260., 82.);
        ui.dropdown(canvas, area);
        canvas.end().unwrap();
        ui.mouse(35., 58., true);
        assert_eq!(ui.press, Key::Choice(4, "a".into()));
        let mut next = ui.model.clone();
        next.peers.reverse();
        ui.update(next);
        ui.dropdown(canvas, area);
        canvas.end().unwrap();
        ui.mouse(35., 58., false);
        assert!(ui.list_open());
        assert!(ui.selected[4].is_empty());
        ui.mouse(35., 58., true);
        ui.mouse(35., 58., false);
        assert!(!ui.list_open());
        assert_eq!(ui.selected[4], "b");
        draw(&mut ui, canvas, 900.);
        let send = hit(&ui, |k| *k == ui.send_key(1));
        assert!(send.enabled);
        let (x, y) = (send.area.x + 4., send.area.y + 4.);
        ui.mouse(x, y, true);
        let available = ui.model.clone();
        ui.update(Model {
            unavailable_peers: vec!["b".into()],
            ..available.clone()
        });
        ui.update(available);
        ui.mouse(x, y, false);
        ui.key(13, false, false, false);
        assert!(rx.try_recv().is_err());
        click(&mut ui, send.area);
        assert!(matches!(rx.try_recv(), Ok(Action::SendPack { id, peer }) if id=="a" && peer=="b"));
    });
}

#[test]
fn transfer_press_cannot_follow_a_changed_target_or_payload_even_before_paint() {
    on_surface(|canvas| {
        for section in 0..3 {
            for recipient in [true, false] {
                for repaint in [true, false] {
                    let (mut ui, rx) = transfers(section);
                    if section == 1 {
                        ui.activate(Key::Combo(4));
                        ui.key(40, false, false, false);
                    }
                    draw(&mut ui, canvas, 900.);
                    let old = ui
                        .accessible_items()
                        .into_iter()
                        .find(|a| {
                            a.name == ["Передать мир", "Передать сборку", "Отправить логи"][section]
                        })
                        .unwrap();
                    let button = hit(&ui, |k| *k == ui.send_key(section));
                    assert!(button.enabled);
                    let (x, y) = (button.area.x + 4., button.area.y + 4.);
                    ui.mouse(x, y, true);
                    let mut next = ui.model.clone();
                    if recipient {
                        next.peers.remove(0);
                        next.diagnostic_peers.remove(0);
                    } else {
                        match section {
                            0 => next.selected_world = "b".into(),
                            1 => {
                                next.personal.remove(0);
                            }
                            _ => {
                                ui.sent = Some(ui.draft.clone());
                                next.reports_delivered += 1;
                            }
                        }
                    }
                    ui.update(next);
                    if recipient {
                        assert_eq!(ui.selected[2], "b");
                        assert_eq!(ui.selected[4], "");
                        assert_eq!(ui.selected[5], "b");
                    }
                    if repaint {
                        draw(&mut ui, canvas, 900.);
                    }
                    ui.mouse(x, y, false);
                    ui.key(13, false, false, false);
                    ui.key(32, false, false, false);
                    ui.accessible_action(&old, true);
                    assert!(rx.try_recv().is_err(), "{section} {recipient} {repaint}");
                }
            }
        }
    });
}

#[test]
fn transfer_press_survives_reordering_and_label_changes_by_id() {
    on_surface(|canvas| {
        for section in 0..3 {
            let (mut ui, rx) = transfers(section);
            let recipient = [2, 4, 5][section];
            ui.activate(Key::Combo(recipient));
            ui.key(35, false, false, false);
            draw(&mut ui, canvas, 900.);
            let button = hit(&ui, |k| *k == ui.send_key(section));
            assert!(button.enabled);
            let (x, y) = (button.area.x + 4., button.area.y + 4.);
            ui.mouse(x, y, true);
            let mut next = ui.model.clone();
            for list in [
                &mut next.peers,
                &mut next.diagnostic_peers,
                &mut next.worlds,
                &mut next.personal,
            ] {
                list.reverse();
                list[0].label = "Новое имя".into();
            }
            ui.update(next);
            draw(&mut ui, canvas, 900.);
            ui.mouse(x, y, false);
            let action = rx.try_recv().unwrap();
            match (section, action) {
                (0, Action::SendWorld { peer, id }) | (1, Action::SendPack { peer, id }) => {
                    assert_eq!((peer.as_str(), id.as_str()), ("b", "a"));
                }
                (2, Action::SendReport { peer, text }) => {
                    assert_eq!((peer.as_str(), text.as_str()), ("b", "текст"));
                }
                (_, other) => panic!("Unexpected action {other:?}"),
            }
            assert!(rx.try_recv().is_err());
        }
    });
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

#[test]
fn cached_tile_requests_details_only_when_opened() {
    let (tx, rx) = channel();
    let mut ui = Ui::new(
        Model {
            library: vec![Card {
                id: "tile".into(),
                deferred: true,
                ..Default::default()
            }]
            .into(),
            ..model()
        },
        tx,
    );
    ui.activate(Key::Library);
    assert!(rx.try_recv().is_err());
    ui.activate(Key::Card(0));
    assert!(matches!(rx.try_recv(),Ok(Action::CardDetails(id)) if id=="tile"));
}

#[test]
fn expanding_a_section_does_not_move_controls_above_it() {
    on_surface(|canvas| {
        let (tx, _rx) = channel();
        let mut ui = Ui::new(model(), tx);
        for i in 0..3 {
            let coordinates = |ui: &Ui| {
                [Key::Combo(0), Key::Suggest, Key::Section(i)]
                    .map(|key| hit(ui, |k| *k == key).area.y)
            };
            draw(&mut ui, canvas, 820.);
            let before = coordinates(&ui);
            for amount in [0.05, 0.5, 1., 0.5, 0.] {
                ui.reveal[i].value = amount;
                draw(&mut ui, canvas, 820.);
                assert_eq!(coordinates(&ui), before);
            }
        }
    });
}
